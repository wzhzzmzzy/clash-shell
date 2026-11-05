use super::{Application, Job, Metric, Overlay, SourceState, Tab};
use crate::{
    backend::{
        self,
        routing::{self as api, Catalog, MemberSource, Providers, Rule, Snapshot},
    },
    config::{Change, RoutingPreferences},
};
use crossterm::event::{KeyCode as K, KeyEvent};
use futures_util::{stream, StreamExt};
use serde_json::json;
use std::collections::BTreeMap;
use tokio::{
    task::JoinHandle,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResultKey {
    Group(String),
    ProxyProvider(String),
    RuleProvider(String),
    Rule(usize, String, String, String),
}
impl ResultKey {
    fn provider(name: String, proxy: bool) -> Self {
        if proxy {
            Self::ProxyProvider(name)
        } else {
            Self::RuleProvider(name)
        }
    }
    pub(crate) fn rule(rule: &Rule) -> Self {
        Self::Rule(
            rule.index,
            rule.kind.clone(),
            rule.payload.clone(),
            rule.proxy.clone(),
        )
    }
}

pub struct RuleSelection {
    pub column: usize,
    anchor: usize,
    items: Vec<ResultKey>,
}

#[derive(Default)]
pub struct Routing {
    pub catalog: Catalog,
    pub proxies: Metric<()>,
    pub proxy_providers: Metric<()>,
    pub rules_source: Metric<()>,
    pub rule_providers_source: Metric<()>,
    pub rules: Vec<Rule>,
    pub rule_providers: Providers,
    pub group: Option<String>,
    pub member: Option<String>,
    pub expanded: bool,
    pub stack: Vec<(String, Option<String>)>,
    pub rules_column: usize,
    pub rule: usize,
    pub rule_provider: Option<String>,
    pub selection: Option<RuleSelection>,
    pub proxy_provider: Option<String>,
    pub delays: BTreeMap<MemberSource, Result<u64, String>>,
    pub results: BTreeMap<ResultKey, String>,
    pub busy: Option<String>,
    pub testing: BTreeMap<String, u64>,
    refresh: Option<JoinHandle<()>>,
    action: Option<JoinHandle<()>>,
    tests: BTreeMap<String, JoinHandle<()>>,
    next_refresh: Option<Instant>,
    serial: u64,
}
impl Drop for Routing {
    fn drop(&mut self) {
        self.cancel();
    }
}
impl Routing {
    fn cancel(&mut self) {
        for task in [&mut self.refresh, &mut self.action] {
            if let Some(t) = task.take() {
                t.abort();
            }
        }
        self.cancel_tests();
        self.busy = None;
        self.serial += 1;
    }
    pub(super) fn cancel_tests(&mut self) {
        for (_, t) in std::mem::take(&mut self.tests) {
            t.abort();
        }
        self.testing.clear();
    }
    pub fn group(&self) -> Option<&api::Proxy> {
        self.catalog.proxies.get(self.group.as_ref()?)
    }
    pub fn group_index(&self) -> usize {
        self.catalog
            .groups()
            .iter()
            .position(|p| Some(&p.name) == self.group.as_ref())
            .unwrap_or(0)
    }
    pub fn member_index(&self) -> usize {
        self.group()
            .and_then(|g| g.all.as_ref())
            .and_then(|a| a.iter().position(|n| Some(n) == self.member.as_ref()))
            .unwrap_or(0)
    }
    pub fn proxy_provider_names(&self) -> Vec<&String> {
        self.catalog
            .providers
            .iter()
            .filter(|(_, p)| p.vehicle != "Compatible")
            .map(|(n, _)| n)
            .collect()
    }
    pub fn choose_group(&mut self, name: String) {
        if self
            .catalog
            .proxies
            .get(&name)
            .is_some_and(|p| p.all.is_some())
        {
            self.group = Some(name);
            self.member = self
                .group()
                .and_then(|g| g.all.as_ref())
                .and_then(|a| a.first())
                .cloned();
            self.stack.clear();
        }
    }
    fn apply(&mut self, snapshot: Snapshot) -> bool {
        fn accept<T>(target: &mut T, source: &mut Metric<()>, value: Result<T, backend::Failure>) {
            match value {
                Ok(v) => {
                    *target = v;
                    source.set(0, (), Instant::now());
                }
                Err(e) => source.failed(0, e),
            }
        }
        let old = self.catalog.structure();
        accept(
            &mut self.catalog.proxies,
            &mut self.proxies,
            snapshot.proxies,
        );
        accept(
            &mut self.catalog.providers,
            &mut self.proxy_providers,
            snapshot.proxy_providers,
        );
        accept(&mut self.rules, &mut self.rules_source, snapshot.rules);
        accept(
            &mut self.rule_providers,
            &mut self.rule_providers_source,
            snapshot.rule_providers,
        );
        self.catalog.reindex();
        let changed = self.catalog.structure() != old;
        let cancelled = !self.testing.is_empty()
            && (changed
                || self.proxies.state != SourceState::Live
                || self.proxy_providers.state != SourceState::Live);
        if cancelled {
            self.cancel_tests();
        }
        if changed {
            self.delays.clear();
            if self.stack.iter().any(|(group, member)| {
                self.catalog
                    .proxies
                    .get(group)
                    .and_then(|g| g.all.as_ref())
                    .is_none_or(|all| member.as_ref().is_none_or(|m| !all.contains(m)))
            }) {
                self.stack.clear();
            }
        }
        if self.group().is_none_or(|g| g.all.is_none()) {
            self.group = self.catalog.groups().first().map(|p| p.name.clone());
            self.member = None;
            self.expanded = false;
            self.stack.clear();
        }
        if !self
            .group()
            .and_then(|g| g.all.as_ref())
            .is_some_and(|a| self.member.as_ref().is_some_and(|m| a.contains(m)))
        {
            self.member = self
                .group()
                .and_then(|g| g.all.as_ref())
                .and_then(|a| a.first())
                .cloned();
        }
        self.rule = self.rule.min(self.rules.len().saturating_sub(1));
        if !self
            .rule_provider
            .as_ref()
            .is_some_and(|n| self.rule_providers.contains_key(n))
        {
            self.rule_provider = self.rule_providers.keys().next().cloned();
        }
        if !self
            .proxy_provider
            .as_ref()
            .is_some_and(|n| self.proxy_provider_names().contains(&n))
        {
            self.proxy_provider = self.proxy_provider_names().first().map(|n| (*n).clone());
        }
        cancelled
    }
}

pub struct RoutingSettings {
    pub fields: [String; 2],
    pub original: RoutingPreferences,
    pub field: usize,
    pub editing: bool,
    pub cursor: usize,
    pub before: String,
    pub close_related: bool,
    pub busy: bool,
    pub error: Option<String>,
}
pub struct RoutingDetail {
    pub title: String,
    pub text: String,
    pub scroll: u16,
    pub providers_back: bool,
}
pub enum RoutingJob {
    Refreshed {
        serial: u64,
        snapshot: Box<Snapshot>,
    },
    Acted {
        serial: u64,
        results: Vec<(ResultKey, String)>,
        snapshot: Box<Snapshot>,
    },
    Tested {
        group: String,
        run: u64,
        source: MemberSource,
        result: Result<u64, String>,
    },
    TestFinished {
        group: String,
        run: u64,
    },
}
impl Application {
    fn rule_select_items(&self) -> Vec<ResultKey> {
        if self.routing.rules_column == 0 {
            self.provider_names(false)
                .into_iter()
                .map(ResultKey::RuleProvider)
                .collect()
        } else {
            self.rule_indices()
                .iter()
                .map(|&i| ResultKey::rule(&self.routing.rules[i]))
                .collect()
        }
    }
    fn rule_cursor(&self) -> Option<ResultKey> {
        if self.routing.rules_column == 0 {
            self.routing
                .rule_provider
                .clone()
                .map(ResultKey::RuleProvider)
        } else {
            self.routing
                .rules
                .get(self.routing.rule)
                .map(ResultKey::rule)
        }
    }
    pub fn selected_rules(&self) -> &[ResultKey] {
        let Some(selection) = &self.routing.selection else {
            return &[];
        };
        let Some(cursor) = self.rule_cursor() else {
            return &[];
        };
        let Some(end) = selection.items.iter().position(|key| key == &cursor) else {
            return &[];
        };
        &selection.items[selection.anchor.min(end)..=selection.anchor.max(end)]
    }
    pub(super) fn sync_rule_selection(&mut self) {
        if self.routing.selection.as_ref().is_some_and(|s| {
            self.focus != 3
                || self.right_tab != Tab::Rules
                || self.overlay.is_some()
                || s.column != self.routing.rules_column
                || s.items != self.rule_select_items()
        }) {
            self.routing.selection = None;
        }
    }
    fn select_rules(&mut self) {
        if self.routing.selection.take().is_some() {
            return;
        }
        let items = self.rule_select_items();
        let Some(cursor) = self.rule_cursor() else {
            return;
        };
        if let Some(anchor) = items.iter().position(|key| key == &cursor) {
            self.routing.selection = Some(RuleSelection {
                column: self.routing.rules_column,
                anchor,
                items,
            });
        }
    }
    fn disable_selected_rules(&mut self) {
        if self.routing.rules_source.state != SourceState::Live {
            self.notice = "Rules unavailable; refresh before changing".into();
            return;
        }
        let indices: Vec<_> = self
            .selected_rules()
            .iter()
            .filter_map(|key| match key {
                ResultKey::Rule(i, ..) => Some(*i),
                _ => None,
            })
            .collect();
        if indices.is_empty() {
            return;
        }
        let expected = self.routing.rules.clone();
        let Some(b) = self.target.clone() else {
            return;
        };
        self.start_routing_action("Disabling rules".into(), async move {
            api::set_rules(&b, &expected, &indices, true)
                .await
                .into_iter()
                .map(|(i, result)| (ResultKey::rule(&expected[i]), result))
                .collect()
        });
    }
    pub(super) fn routing_disconnected(&mut self) {
        self.routing.selection = None;
        let pending = self.routing.busy.is_some();
        self.routing.cancel();
        self.routing.next_refresh = None;
        for source in [
            &mut self.routing.proxies,
            &mut self.routing.proxy_providers,
            &mut self.routing.rules_source,
            &mut self.routing.rule_providers_source,
        ] {
            source.state = SourceState::Stale("Backend disconnected".into());
        }
        if pending {
            self.notice =
                "Routing action interrupted; outcome unknown; related closure cancelled; no retry"
                    .into();
        }
    }
    pub(super) fn refresh_routing(&mut self, force: bool) {
        if self.runtime.writing || (self.managed.target && self.managed.busy) {
            return;
        }
        if !self.connected
            || self.routing.refresh.is_some()
            || self.routing.busy.is_some()
            || (!force
                && self
                    .routing
                    .next_refresh
                    .is_some_and(|t| Instant::now() < t))
        {
            return;
        }
        let Some(b) = self.target.clone() else { return };
        let (session, epoch, serial) = (self.session, self.epoch, self.routing.serial);
        let tx = self.job_tx.clone();
        self.routing.refresh = Some(tokio::spawn(async move {
            let snapshot = Box::new(api::snapshot(&b).await);
            let _ = tx
                .send(Job::Routing {
                    session,
                    epoch,
                    job: RoutingJob::Refreshed { serial, snapshot },
                })
                .await;
        }));
    }
    pub(super) fn routing_job(&mut self, job: RoutingJob) {
        match job {
            RoutingJob::Refreshed { serial, snapshot } if serial == self.routing.serial => {
                self.routing.refresh = None;
                self.routing.next_refresh = Some(Instant::now() + Duration::from_secs(5));
                if self.routing.apply(*snapshot) {
                    self.notice =
                        "Proxy sources changed or became unavailable; pending tests cancelled"
                            .into();
                }
            }
            RoutingJob::Acted {
                serial,
                results,
                snapshot,
            } if serial == self.routing.serial => {
                self.routing.action = None;
                self.routing.busy = None;
                self.routing.apply(*snapshot);
                self.routing.next_refresh = Some(Instant::now() + Duration::from_secs(5));
                self.notice = if results.len() == 1 {
                    results[0].1.clone()
                } else {
                    let mut counts = [0; 4];
                    for (_, result) in &results {
                        let category = if result == "Provider updated"
                            || result == "Provider health check complete"
                            || result.starts_with("Rule disabled")
                            || result.starts_with("Rule enabled")
                            || result.starts_with("Rule already at target")
                        {
                            0
                        } else if result.starts_with("Outcome unknown")
                            || result.contains("acknowledged")
                        {
                            2
                        } else if result.starts_with("Action failed")
                            || result.contains("not sent")
                            || result.starts_with("Cannot")
                        {
                            1
                        } else {
                            3
                        };
                        counts[category] += 1;
                    }
                    let mut summary = format!("Actions: {}/{} completed", counts[0], results.len());
                    for (count, label) in counts[1..].iter().zip(["failed", "unknown", "skipped"]) {
                        if *count > 0 {
                            summary.push_str(&format!("; {count} {label}"));
                        }
                    }
                    summary.push_str("; i shows each result");
                    summary
                };
                let secret = self.target.as_ref().map_or("", |b| b.secret.as_str());
                self.notice =
                    backend::display_text(&self.notice, secret).replace(['\n', '\t'], " ");
                self.routing.results.extend(results);
            }
            RoutingJob::Tested {
                group,
                run,
                source,
                result,
            } if self.routing.testing.get(&group) == Some(&run) => {
                self.routing.delays.insert(source, result);
            }
            RoutingJob::TestFinished { group, run }
                if self.routing.testing.get(&group) == Some(&run) =>
            {
                self.routing.tests.remove(&group);
                self.routing.testing.remove(&group);
                self.notice="Delay test complete; reading actual now/fixed; core may change automatic routing or pin".into();
                self.refresh_routing(true);
            }
            _ => {}
        }
    }
    fn start_routing_action(
        &mut self,
        label: String,
        action: impl std::future::Future<Output = Vec<(ResultKey, String)>> + Send + 'static,
    ) {
        if self.routing.busy.is_some()
            || self.runtime.writing
            || (self.managed.target && self.managed.busy)
        {
            self.notice = "A backend action is still running".into();
            return;
        }
        if !self.connected {
            self.notice = "Backend disconnected; action not sent".into();
            return;
        }
        let Some(b) = self.target.clone() else { return };
        if let Some(t) = self.routing.refresh.take() {
            t.abort();
        }
        self.routing.cancel_tests();
        self.routing.serial += 1;
        let (session, epoch, serial) = (self.session, self.epoch, self.routing.serial);
        self.routing.busy = Some(label.clone());
        self.notice = format!("{label}…");
        let tx = self.job_tx.clone();
        self.routing.action = Some(tokio::spawn(async move {
            let results = action.await;
            let snapshot = Box::new(api::snapshot(&b).await);
            let _ = tx
                .send(Job::Routing {
                    session,
                    epoch,
                    job: RoutingJob::Acted {
                        serial,
                        results,
                        snapshot,
                    },
                })
                .await;
        }));
    }
    fn choose_proxy(&mut self, auto: bool) {
        if self.routing.proxies.state != SourceState::Live {
            self.notice = "Proxy data unavailable; refresh before selecting".into();
            return;
        }
        let Some(g) = self.routing.group() else {
            return;
        };
        if !g.selectable() || auto && !g.automatic() {
            self.notice = "This group does not support that selection".into();
            return;
        }
        let group = g.name.clone();
        let member = if auto {
            None
        } else {
            self.routing.member.clone()
        };
        if !auto && member.is_none() {
            return;
        }
        let Some(b) = self.target.clone() else { return };
        let close = self.config.routing.close_related;
        self.start_routing_action("Changing proxy".into(), async move {
            let result = api::select(&b, &group, member.as_deref(), close).await;
            vec![(ResultKey::Group(group), result)]
        });
    }
    fn test_group(&mut self) {
        if self.runtime.writing || (self.managed.target && self.managed.busy) {
            self.notice = "A backend action is still running".into();
            return;
        }
        if !self.connected
            || self.routing.proxies.state != SourceState::Live
            || self.routing.proxy_providers.state != SourceState::Live
        {
            self.notice = "Proxy sources unavailable; cannot reliably test".into();
            return;
        }
        let Some(g) = self.routing.group() else {
            return;
        };
        if self.routing.testing.contains_key(&g.name) || self.routing.busy.is_some() {
            self.notice = "This test or a routing action is already running".into();
            return;
        }
        let group = g.name.clone();
        let members = g.all.clone().unwrap_or_default();
        let catalog = self.routing.catalog.clone();
        let prefs = self.config.routing.clone();
        let Some(b) = self.target.clone() else { return };
        self.routing.serial += 1;
        // Cancel a read carrying the previous serial before starting this test generation.
        if let Some(t) = self.routing.refresh.take() {
            t.abort();
        }
        let run = self.routing.serial;
        self.routing.testing.insert(group.clone(), run);
        let (session, epoch) = (self.session, self.epoch);
        let tx = self.job_tx.clone();
        let group_key = group.clone();
        self.notice = "Testing direct members; automatic routing/pin may change in the core".into();
        self.routing.tests.insert(
            group_key,
            tokio::spawn(async move {
                // Validate the batch once and share its connection pool across all probes.
                let prepared = api::prepare_test(&b, &catalog).await;
                let jobs = members.into_iter().map(|name| {
                    let (tx, b, catalog, prefs, group, prepared) =
                        (&tx, &b, &catalog, &prefs, &group, &prepared);
                    async move {
                        let (source, result) = match catalog.resolve(&name) {
                            Ok(source) => {
                                let result = match prepared {
                                    Ok(c) => api::test_member(c, b, &source, prefs).await,
                                    Err(e) => Err(e.clone()),
                                };
                                (source, result)
                            }
                            Err(e) => (
                                MemberSource {
                                    provider: None,
                                    name,
                                },
                                Err(e),
                            ),
                        };
                        let _ = tx
                            .send(Job::Routing {
                                session,
                                epoch,
                                job: RoutingJob::Tested {
                                    group: group.clone(),
                                    run,
                                    source,
                                    result,
                                },
                            })
                            .await;
                    }
                });
                stream::iter(jobs)
                    .buffer_unordered(5)
                    .collect::<Vec<_>>()
                    .await;
                let _ = tx
                    .send(Job::Routing {
                        session,
                        epoch,
                        job: RoutingJob::TestFinished { group, run },
                    })
                    .await;
            }),
        );
    }
    fn toggle_rule(&mut self) {
        if !self.rule_indices().contains(&self.routing.rule) {
            return;
        }
        if self.routing.rules_source.state != SourceState::Live {
            self.notice = "Rules unavailable; refresh before changing".into();
            return;
        }
        let Some(rule) = self.routing.rules.get(self.routing.rule) else {
            return;
        };
        let Some(disabled) = rule.disabled() else {
            self.notice = "Rule enable/disable unsupported".into();
            return;
        };
        let index = rule.index;
        let key = ResultKey::rule(rule);
        let expected = self.routing.rules.clone();
        let Some(b) = self.target.clone() else { return };
        self.start_routing_action("Changing rule".into(), async move {
            let result = api::set_rule(&b, &expected, index, !disabled).await;
            vec![(key, result)]
        });
    }
    pub(super) fn provider_action(&mut self, proxy: bool, health: bool, all: bool) {
        let source = if proxy {
            &self.routing.proxy_providers
        } else {
            &self.routing.rule_providers_source
        };
        if source.state != SourceState::Live {
            self.notice = "Provider data unavailable; refresh before acting".into();
            return;
        }
        let providers = if proxy {
            &self.routing.catalog.providers
        } else {
            &self.routing.rule_providers
        };
        let selected = if proxy {
            &self.routing.proxy_provider
        } else {
            &self.routing.rule_provider
        };
        let names: Vec<_> = providers
            .iter()
            .filter(|(n, p)| {
                p.vehicle != "Compatible"
                    && self.filter_matches(n)
                    && (if !proxy && self.routing.selection.is_some() {
                        self.selected_rules()
                            .contains(&ResultKey::RuleProvider((*n).clone()))
                    } else {
                        all || Some(*n) == selected.as_ref()
                    })
            })
            .map(|(n, _)| n.clone())
            .collect();
        if names.is_empty() {
            return;
        }
        if !all
            && self.routing.selection.is_none()
            && !health
            && names
                .first()
                .and_then(|n| providers.get(n))
                .is_some_and(|p| !p.refreshable())
        {
            self.notice = "Inline Provider has no refresh action".into();
            return;
        }
        let Some(b) = self.target.clone() else { return };
        self.start_routing_action(
            if health {
                "Checking providers"
            } else {
                "Updating providers"
            }
            .into(),
            async move {
                stream::iter(names.into_iter().map(|name| {
                    let b = b.clone();
                    async move {
                        let result = api::provider_action(&b, &name, proxy, health).await;
                        (ResultKey::provider(name, proxy), result)
                    }
                }))
                .buffer_unordered(5)
                .collect()
                .await
            },
        );
    }
    pub fn routing_columns(&self, expanded: bool) -> usize {
        let width = crate::ui::routing_width(self).saturating_sub(2);
        if expanded {
            (width / 27).max(1) as usize
        } else {
            (width / 24).clamp(1, 3) as usize
        }
    }
    fn routing_g(&mut self, key: K) -> Option<K> {
        if key != K::Char('g') {
            return Some(key);
        }
        if self
            .g_prefix
            .take()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            Some(K::Home)
        } else {
            self.g_prefix = Some(Instant::now());
            None
        }
    }
    pub(super) fn routing_back(&mut self) {
        if let Some((group, member)) = self.routing.stack.pop() {
            self.routing.group = Some(group);
            self.routing.member = member;
        } else {
            self.routing.expanded = false;
        }
    }
    pub(super) fn routing_key(&mut self, key: K) {
        if self.focus != 3 {
            return;
        }
        let Some(key) = self.routing_g(key) else {
            return;
        };
        if key == K::Char('i') {
            self.routing_detail(false);
            return;
        }
        if self.right_tab == Tab::Rules {
            match key {
                K::Char('v') => self.select_rules(),
                K::Char('h') | K::Left => {
                    self.routing.rules_column = 0;
                    self.sync_rule_selection();
                }
                K::Char('l') | K::Right => {
                    self.routing.rules_column = 1;
                    self.sync_rule_selection();
                }
                K::Char(' ') => {
                    if self.routing.rules_column == 0 {
                        self.provider_action(false, false, false)
                    } else if self.routing.selection.is_some() {
                        self.disable_selected_rules()
                    } else {
                        self.toggle_rule()
                    }
                }
                K::Down
                | K::Char('j')
                | K::Up
                | K::Char('k')
                | K::Home
                | K::End
                | K::Char('G')
                | K::PageUp
                | K::PageDown => {
                    if self.routing.rules_column == 0 {
                        let names = self.provider_names(false);
                        move_name(&mut self.routing.rule_provider, names, key);
                    } else {
                        let indices = self.rule_indices();
                        let current = indices
                            .iter()
                            .position(|i| *i == self.routing.rule)
                            .unwrap_or(0);
                        if let Some(i) = indices.get(move_index(current, indices.len(), 1, key)) {
                            self.routing.rule = *i;
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        match key {
            K::Char('e') => self.test_group(),
            K::Char('a') => self.choose_proxy(true),
            K::Char('s') if self.routing.expanded => {
                if self
                    .routing
                    .member
                    .as_ref()
                    .and_then(|n| self.routing.catalog.proxies.get(n))
                    .is_some_and(|p| p.all.is_some())
                {
                    self.choose_proxy(false)
                }
            }
            K::Esc => self.routing_back(),
            K::Char(' ') => {
                if !self.routing.expanded {
                    self.routing.expanded = self.routing.group().is_some();
                    return;
                }
                let Some(member) = self.routing.member.clone() else {
                    return;
                };
                if self
                    .routing
                    .catalog
                    .proxies
                    .get(&member)
                    .is_some_and(|p| p.all.is_some())
                {
                    if self.routing.group.as_ref() == Some(&member)
                        || self.routing.stack.iter().any(|(g, _)| g == &member)
                    {
                        self.notice = "Circular group reference; cannot enter again".into();
                        return;
                    }
                    if let Some(group) = self.routing.group.clone() {
                        self.routing.stack.push((group, Some(member.clone())));
                    }
                    self.routing.group = Some(member);
                    self.routing.member = self
                        .routing
                        .group()
                        .and_then(|g| g.all.as_ref())
                        .and_then(|a| a.first())
                        .cloned();
                } else {
                    self.choose_proxy(false)
                }
            }
            K::Down
            | K::Char('j')
            | K::Up
            | K::Char('k')
            | K::Left
            | K::Char('h')
            | K::Right
            | K::Char('l')
            | K::Home
            | K::End
            | K::Char('G')
            | K::PageUp
            | K::PageDown => {
                let cols = self.routing_columns(self.routing.expanded);
                if self.routing.expanded {
                    let names = self
                        .routing
                        .group()
                        .and_then(|g| g.all.clone())
                        .unwrap_or_default();
                    let i = move_index(self.routing.member_index(), names.len(), cols, key);
                    self.routing.member = names.get(i).cloned();
                } else {
                    let names: Vec<_> =
                        self.proxy_groups().iter().map(|g| g.name.clone()).collect();
                    let current = names
                        .iter()
                        .position(|n| Some(n) == self.routing.group.as_ref())
                        .unwrap_or(0);
                    let i = move_index(current, names.len(), cols, key);
                    if let Some(n) = names.get(i) {
                        self.routing.choose_group(n.clone());
                    }
                }
            }
            _ => {}
        }
    }
    pub(super) fn routing_detail(&mut self, proxy_provider: bool) {
        if !proxy_provider
            && self.right_tab == Tab::Rules
            && self.routing.rules_column == 1
            && !self.rule_indices().contains(&self.routing.rule)
        {
            return;
        }
        let (title, value, note) = if proxy_provider {
            let Some(n) = &self.routing.proxy_provider else {
                return;
            };
            let Some(p) = self.routing.catalog.providers.get(n) else {
                return;
            };
            (
                format!("Proxy Provider · {n}"),
                json!(p),
                self.routing
                    .results
                    .get(&ResultKey::ProxyProvider(n.clone()))
                    .cloned()
                    .unwrap_or_default(),
            )
        } else if self.right_tab == Tab::Rules {
            if self.routing.rules_column == 0 {
                let Some(n) = &self.routing.rule_provider else {
                    return;
                };
                let Some(p) = self.routing.rule_providers.get(n) else {
                    return;
                };
                (
                    format!("Rule Provider · {n}"),
                    json!(p),
                    self.routing
                        .results
                        .get(&ResultKey::RuleProvider(n.clone()))
                        .cloned()
                        .unwrap_or_default(),
                )
            } else {
                let Some(r) = self.routing.rules.get(self.routing.rule) else {
                    return;
                };
                (format!("Rule {} · Runtime only",r.index),json!(r),format!("{}\nhitCount/missCount are match evaluations, not active connections. No unique connection association.", self.routing.results.get(&ResultKey::rule(r)).cloned().unwrap_or_default()))
            }
        } else {
            let Some(g) = self.routing.group() else {
                return;
            };
            if self.routing.expanded {
                let Some(n) = &self.routing.member else {
                    return;
                };
                let candidates: Vec<_> = self
                    .routing
                    .catalog
                    .providers
                    .values()
                    .filter(|p| p.vehicle != "Compatible")
                    .flat_map(|p| {
                        p.proxies
                            .iter()
                            .filter(|node| &node.name == n)
                            .map(|node| json!({"provider":p.name,"node":node}))
                    })
                    .collect();
                (
                    format!("Member · {n}"),
                    json!({"global":self.routing.catalog.proxies.get(n),"providers":candidates,"lastTest":self.routing.catalog.resolve(n).ok().and_then(|source|self.routing.delays.get(&source))}),
                    self.routing
                        .catalog
                        .resolve(n)
                        .map(|s| format!("Source: {}", s.provider.as_deref().unwrap_or("global")))
                        .unwrap_or_else(|e| e),
                )
            } else {
                (
                    format!("Group · {}", g.name),
                    json!(g),
                    self.routing
                        .results
                        .get(&ResultKey::Group(g.name.clone()))
                        .cloned()
                        .unwrap_or_default(),
                )
            }
        };
        let raw = format!(
            "{note}\n\n{}",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
        let secret = self.target.as_ref().map_or("", |b| b.secret.as_str());
        let escaped = serde_json::to_string(secret).unwrap();
        let escaped = &escaped[1..escaped.len() - 1];
        self.overlay = Some(Overlay::RoutingDetail(RoutingDetail {
            title: backend::display_text(&title, secret),
            text: backend::display_text(&backend::display_text(&raw, escaped), secret),
            scroll: 0,
            providers_back: proxy_provider,
        }));
    }
    pub(super) fn open_routing_settings(&mut self) {
        let p = self.config.routing.clone();
        self.overlay = Some(Overlay::RoutingSettings(RoutingSettings {
            fields: [p.test_url.clone(), p.timeout_ms.to_string()],
            close_related: p.close_related,
            original: p,
            field: 0,
            editing: false,
            cursor: 0,
            before: String::new(),
            busy: false,
            error: None,
        }));
    }
    pub(super) fn routing_settings_key(&mut self, key: KeyEvent) {
        let Some(Overlay::RoutingSettings(f)) = &mut self.overlay else {
            return;
        };
        if f.busy {
            return;
        }
        if f.editing {
            match key.code {
                K::Enter => {
                    f.editing = false;
                    self.save_routing_settings();
                }
                K::Esc => {
                    f.fields[f.field] = f.before.clone();
                    f.editing = false;
                }
                _ => super::edit_text(&mut f.fields[f.field], &mut f.cursor, key),
            }
            return;
        }
        match key.code {
            K::Esc => self.overlay = None,
            K::Enter | K::Char(' ') if f.field < 2 => {
                f.before = f.fields[f.field].clone();
                f.cursor = f.fields[f.field].len();
                f.editing = true;
            }
            K::Enter | K::Char(' ') => {
                f.close_related = !f.close_related;
                self.save_routing_settings();
            }
            _ => {}
        }
    }
    fn save_routing_settings(&mut self) {
        let Some(Overlay::RoutingSettings(f)) = &mut self.overlay else {
            return;
        };
        if f.busy {
            return;
        }
        {
            let updated = RoutingPreferences {
                test_url: f.fields[0].clone(),
                timeout_ms: f.fields[1].parse().unwrap_or(0),
                close_related: f.close_related,
            };
            if let Err(e) = updated.validate() {
                f.error = Some(e);
                return;
            }
            let change = Change::Routing {
                original: f.original.clone(),
                updated,
            };
            f.busy = true;
            let store = self.store.clone();
            let tx = self.job_tx.clone();
            self.routing_setting_task = Some(tokio::spawn(async move {
                let result = tokio::task::spawn_blocking(move || store.save(change))
                    .await
                    .unwrap_or_else(|_| Err("Configuration save failed; draft preserved".into()));
                let _ = tx.send(Job::RoutingSaved { result }).await;
            }));
        }
    }
    pub(super) fn proxy_providers_key(&mut self, key: K) {
        let key = match key {
            K::Tab => K::Down,
            K::BackTab => K::Up,
            key => key,
        };
        let Some(key) = self.routing_g(key) else {
            return;
        };
        match key {
            K::Esc => self.overlay = None,
            K::Char('i') => self.routing_detail(true),
            K::Char(' ') | K::Char('u') => self.provider_action(true, false, false),
            K::Char('e') => self.provider_action(true, true, false),
            K::Char('U') => self.provider_action(true, false, true),
            K::Char('E') => self.provider_action(true, true, true),
            _ => {
                let names = self.provider_names(true);
                move_name(&mut self.routing.proxy_provider, names, key);
            }
        }
    }
}
fn move_name(selected: &mut Option<String>, names: Vec<String>, key: K) {
    let index = names
        .iter()
        .position(|n| Some(n) == selected.as_ref())
        .unwrap_or(0);
    *selected = names.get(move_index(index, names.len(), 1, key)).cloned();
}
fn move_index(i: usize, len: usize, cols: usize, key: K) -> usize {
    let next = match key {
        K::PageDown => i.saturating_add(cols * 10),
        K::PageUp => i.saturating_sub(cols * 10),
        K::Home => 0,
        K::End | K::Char('G') => len.saturating_sub(1),
        K::Char('j') | K::Down => i.checked_add(cols).filter(|n| *n < len).unwrap_or(i),
        K::Char('k') | K::Up => i.checked_sub(cols).unwrap_or(i),
        K::Char('l') | K::Right if i % cols + 1 < cols => (i + 1).min(len.saturating_sub(1)),
        K::Char('h') | K::Left if !i.is_multiple_of(cols) => i - 1,
        _ => i,
    };
    next.min(len.saturating_sub(1))
}
