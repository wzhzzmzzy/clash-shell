use super::activity::{ConnectionRow, LogEntry};
use super::*;
use crate::backend::{
    routing::Proxy,
    settings::{value_text, ACTIONS, CORE, TUN},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Main(Tab),
    Settings(usize),
}
#[derive(Default)]
pub struct Query {
    pub filter: String,
    pub editing: bool,
    pub cursor: usize,
}
pub fn contains(text: &str, query: &str) -> bool {
    text.to_lowercase().contains(&query.to_lowercase())
}
impl Application {
    pub fn query_scope(&self) -> Option<Scope> {
        match &self.overlay {
            None if self.focus == 2 || self.focus == 3 => Some(Scope::Main(self.tab())),
            Some(o) => o.settings_tab().map(Scope::Settings),
            _ => None,
        }
    }
    pub fn filter_matches(&self, text: &str) -> bool {
        self.query.filter.is_empty() || contains(text, &self.query.filter)
    }
    pub fn connection_rows(&self) -> Vec<&ConnectionRow> {
        self.connections
            .rows()
            .iter()
            .filter(|r| self.query.filter.is_empty() || self.filter_matches(&connection_text(r)))
            .collect()
    }
    pub fn log_rows(&self) -> Vec<&LogEntry> {
        self.logs
            .entries
            .iter()
            .filter(|r| self.query.filter.is_empty() || self.filter_matches(&log_text(r)))
            .collect()
    }
    pub fn proxy_groups(&self) -> Vec<&Proxy> {
        self.routing
            .catalog
            .groups()
            .into_iter()
            .filter(|g| self.filter_matches(&g.name))
            .collect()
    }
    pub fn rule_indices(&self) -> Vec<usize> {
        self.routing
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| self.query.filter.is_empty() || self.filter_matches(&rule_text(r)))
            .map(|(i, _)| i)
            .collect()
    }
    pub fn provider_names(&self, proxy: bool) -> Vec<String> {
        let providers = if proxy {
            &self.routing.catalog.providers
        } else {
            &self.routing.rule_providers
        };
        providers
            .iter()
            .filter(|(n, p)| p.vehicle != "Compatible" && self.filter_matches(n))
            .map(|(n, _)| n.clone())
            .collect()
    }
    pub fn setting_text(&self, tab: usize, index: usize) -> String {
        match tab {
            0 | 1 => {
                let fields = if tab == 0 { CORE } else { TUN };
                fields
                    .get(index)
                    .map(|f| {
                        format!(
                            "{} {}",
                            f.label,
                            self.runtime
                                .data
                                .as_ref()
                                .and_then(|d| d.pointer(f.path))
                                .map(value_text)
                                .unwrap_or_default()
                        )
                    })
                    .unwrap_or_default()
            }
            2 => [
                format!("Test URL {}", self.config.routing.test_url),
                format!("Timeout {}", self.config.routing.timeout_ms),
                "Close pre-existing related connections".into(),
            ]
            .get(index)
            .cloned()
            .unwrap_or_default(),
            3 => crate::config::LogLevel::ALL
                .get(index)
                .map(|l| l.as_str().into())
                .unwrap_or_default(),
            5 => self
                .config
                .profiles
                .get(index)
                .map(|p| format!("{} {}", p.label, p.backend.address()))
                .unwrap_or_default(),
            6 => ACTIONS
                .get(index)
                .map(|a| a.label.into())
                .unwrap_or_default(),
            7 => crate::config::ColorScheme::ALL
                .get(index)
                .map(|s| s.label().into())
                .unwrap_or_default(),
            8 => self.managed_rows().get(index).cloned().unwrap_or_default(),
            _ => String::new(),
        }
    }
    pub fn setting_indices(&self, tab: usize) -> Vec<usize> {
        let count = match tab {
            0 => CORE.len(),
            1 => TUN.len(),
            2 => 3,
            3 => 5,
            5 => self.config.profiles.len(),
            6 => ACTIONS.len(),
            7 => crate::config::ColorScheme::ALL.len(),
            8 => self.managed_rows().len(),
            _ => 0,
        };
        (0..count)
            .filter(|i| self.filter_matches(&self.setting_text(tab, *i)))
            .collect()
    }
    pub(super) fn query_sync(&mut self) {
        let ids: Vec<_> = self
            .connection_rows()
            .iter()
            .map(|r| r.data.id.clone())
            .collect();
        if !self
            .connections
            .selected
            .as_ref()
            .is_some_and(|id| ids.contains(id))
        {
            self.connections.selected = ids.first().cloned();
        }
        let ids: Vec<_> = self.log_rows().iter().map(|r| r.id).collect();
        if self.logs.follow {
            self.logs.selected = ids.last().copied();
        } else if !self.logs.selected.is_some_and(|id| ids.contains(&id)) {
            self.logs.selected = ids.first().copied();
        }
        let groups: Vec<_> = self.proxy_groups().iter().map(|g| g.name.clone()).collect();
        let root = self
            .routing
            .stack
            .first()
            .map(|(g, _)| g)
            .or(self.routing.group.as_ref());
        if !root.is_some_and(|g| groups.contains(g)) {
            if let Some(first) = groups.first() {
                self.routing.choose_group(first.clone());
            } else {
                self.routing.group = None;
                self.routing.member = None;
                self.routing.stack.clear();
            }
            self.routing.expanded = false;
        }
        let rules = self.rule_indices();
        if !rules.contains(&self.routing.rule) {
            self.routing.rule = rules.first().copied().unwrap_or(0);
        }
        for proxy in [false, true] {
            let names = self.provider_names(proxy);
            let selected = if proxy {
                &mut self.routing.proxy_provider
            } else {
                &mut self.routing.rule_provider
            };
            if !selected.as_ref().is_some_and(|n| names.contains(n)) {
                *selected = names.first().cloned();
            }
        }
        if let Some(tab) = self.overlay.as_ref().and_then(Overlay::settings_tab) {
            let indices = self.setting_indices(tab);
            let selected = match &mut self.overlay {
                Some(Overlay::Runtime(f)) => Some(&mut f.field),
                Some(Overlay::RoutingSettings(f)) => Some(&mut f.field),
                Some(Overlay::LogSettings(f)) => Some(&mut f.index),
                Some(Overlay::Palette(f)) => Some(&mut f.index),
                Some(Overlay::Profiles(i)) => Some(i),
                Some(Overlay::Managed(f)) => Some(&mut f.index),
                _ => None,
            };
            if let Some(selected) = selected {
                if !indices.contains(selected) {
                    *selected = indices.first().copied().unwrap_or(0);
                }
            }
        }
    }
    fn select_setting(&mut self, index: usize) {
        match &mut self.overlay {
            Some(Overlay::Runtime(f)) => f.field = index,
            Some(Overlay::RoutingSettings(f)) => f.field = index,
            Some(Overlay::LogSettings(f)) => f.index = index,
            Some(Overlay::Palette(f)) => f.index = index,
            Some(Overlay::Profiles(i)) => *i = index,
            Some(Overlay::Managed(f)) => f.index = index,
            _ => {}
        }
    }
    fn filter_first(&mut self) {
        match self.query_scope() {
            Some(Scope::Main(Tab::Connections)) => {
                self.connections.selected =
                    self.connection_rows().first().map(|r| r.data.id.clone())
            }
            Some(Scope::Main(Tab::Logs)) => {
                self.logs.selected = self.log_rows().first().map(|r| r.id);
                self.logs.follow = false;
            }
            Some(Scope::Main(Tab::Proxy)) => {
                let first = self.proxy_groups().first().map(|g| g.name.clone());
                self.routing.expanded = false;
                if let Some(n) = first {
                    self.routing.choose_group(n);
                }
            }
            Some(Scope::Main(Tab::Rules)) => {
                self.routing.rule = self.rule_indices().first().copied().unwrap_or(0);
                self.routing.rule_provider = self.provider_names(false).first().cloned();
                self.routing.rules_column = usize::from(self.routing.rule_provider.is_none());
            }
            Some(Scope::Settings(4)) => {
                self.routing.proxy_provider = self.provider_names(true).first().cloned()
            }
            Some(Scope::Settings(tab)) => {
                if let Some(i) = self.setting_indices(tab).first() {
                    self.select_setting(*i);
                }
            }
            _ => {}
        }
    }
    pub(super) fn query_key(&mut self, key: KeyEvent) -> bool {
        if self.query.editing {
            match key.code {
                K::Esc => {
                    self.query.editing = false;
                    self.query.filter.clear();
                    self.query_sync();
                }
                K::Enter => {
                    self.query.editing = false;
                    self.filter_first();
                }
                _ => {
                    super::edit_text(&mut self.query.filter, &mut self.query.cursor, key);
                    self.query_sync();
                }
            }
            return true;
        }
        let Some(scope) = self.query_scope() else {
            return false;
        };
        match key.code {
            K::Char('/') => {
                self.query.editing = true;
                self.query.cursor = self.query.filter.len();
            }
            K::Esc if self.overlay.is_none() && !self.query.filter.is_empty() => {
                self.query.filter.clear();
                self.query_sync();
            }
            _ => {
                if let Scope::Settings(tab) = scope {
                    if tab != 4
                        && (!self.query.filter.is_empty()
                            || tab == 8
                            || matches!(key.code, K::PageDown | K::PageUp))
                        && !self.settings_busy()
                    {
                        let indices = self.setting_indices(tab);
                        if indices.is_empty() && matches!(key.code, K::Enter | K::Char(' ' | 'e')) {
                            return true;
                        }
                        let selected = match &mut self.overlay {
                            Some(Overlay::Runtime(f)) => Some(&mut f.field),
                            Some(Overlay::RoutingSettings(f)) => Some(&mut f.field),
                            Some(Overlay::LogSettings(f)) => Some(&mut f.index),
                            Some(Overlay::Palette(f)) => Some(&mut f.index),
                            Some(Overlay::Profiles(i)) => Some(i),
                            Some(Overlay::Managed(f)) => Some(&mut f.index),
                            _ => None,
                        };
                        if let Some(selected) = selected {
                            let position = indices.iter().position(|i| i == selected).unwrap_or(0);
                            let next = match key.code {
                                K::Down | K::Char('j') | K::Tab => {
                                    Some((position + 1) % indices.len().max(1))
                                }
                                K::Up | K::Char('k') | K::BackTab => Some(
                                    (position + indices.len().saturating_sub(1))
                                        % indices.len().max(1),
                                ),
                                K::PageDown => {
                                    Some((position + 10).min(indices.len().saturating_sub(1)))
                                }
                                K::PageUp => Some(position.saturating_sub(10)),
                                _ => None,
                            };
                            if let Some(next) = next {
                                if let Some(i) = indices.get(next) {
                                    *selected = *i;
                                }
                                return true;
                            }
                        }
                    }
                }
                return false;
            }
        }
        true
    }
}
pub fn connection_text(row: &ConnectionRow) -> String {
    format!(
        "{} {} {}",
        row.data.host(),
        serde_json::to_string(&row.data.metadata).unwrap_or_default(),
        serde_json::to_string(&row.data.extra).unwrap_or_default()
    )
}
pub fn log_text(row: &LogEntry) -> String {
    format!("{} {}", row.record.level.as_str(), row.record.message)
}
pub fn rule_text(row: &crate::backend::routing::Rule) -> String {
    format!("{} {} {}", row.kind, row.payload, row.proxy)
}
