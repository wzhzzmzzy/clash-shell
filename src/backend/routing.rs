use super::{body, client, connections, get, http_failure, CloseResult, Failure};
use crate::config::{Backend, RoutingPreferences};
use futures_util::{stream, StreamExt};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Duration};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Proxy {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub all: Option<Vec<String>>,
    pub now: Option<String>,
    pub fixed: Option<String>,
    #[serde(default)]
    pub history: Vec<Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl Proxy {
    pub fn automatic(&self) -> bool {
        matches!(self.kind.as_str(), "URLTest" | "Fallback")
    }
    pub fn selectable(&self) -> bool {
        self.kind == "Selector" || self.automatic()
    }
    pub fn delay(&self) -> Option<u64> {
        self.history.last()?.get("delay")?.as_u64()
    }
    pub fn satisfied(&self, member: Option<&str>) -> bool {
        if self.kind == "Selector" {
            self.now.as_deref() == member
        } else {
            self.fixed.as_deref() == Some(member.unwrap_or(""))
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Provider {
    pub name: String,
    #[serde(rename = "vehicleType")]
    pub vehicle: String,
    #[serde(default)]
    pub proxies: Vec<Proxy>,
    #[serde(rename = "ruleCount")]
    pub rule_count: Option<u64>,
    #[serde(rename = "updatedAt")]
    pub updated_at: Option<String>,
    #[serde(rename = "subscriptionInfo")]
    pub subscription: Option<Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl Provider {
    pub fn refreshable(&self) -> bool {
        matches!(self.vehicle.as_str(), "HTTP" | "File")
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Rule {
    pub index: usize,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: String,
    pub proxy: String,
    pub extra: Option<Value>,
    #[serde(flatten)]
    pub other: BTreeMap<String, Value>,
}
impl Rule {
    pub fn disabled(&self) -> Option<bool> {
        self.extra.as_ref()?.get("disabled")?.as_bool()
    }
    pub fn identity(&self) -> (usize, &str, &str, &str) {
        (self.index, &self.kind, &self.payload, &self.proxy)
    }
}
pub type Proxies = BTreeMap<String, Proxy>;
pub type Providers = BTreeMap<String, Provider>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MemberSource {
    pub provider: Option<String>,
    pub name: String,
}
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub proxies: Proxies,
    pub providers: Providers,
}
impl Catalog {
    pub fn groups(&self) -> Vec<&Proxy> {
        let mut ordered = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let names: Vec<_> = if let Some(p) = self
            .providers
            .get("default")
            .filter(|p| p.vehicle == "Compatible")
        {
            p.proxies.iter().map(|p| p.name.as_str()).collect()
        } else {
            self.proxies
                .get("GLOBAL")
                .and_then(|g| g.all.as_ref())
                .map(|a| a.iter().map(String::as_str).collect())
                .unwrap_or_default()
        };
        for name in names {
            if let Some(group) = self.proxies.get(name).filter(|p| p.all.is_some()) {
                if seen.insert(name) {
                    ordered.push(group);
                }
            }
        }
        // Compatible cores without an order list retain a deterministic fallback for omitted groups.
        for (name, group) in &self.proxies {
            if group.all.is_some() && seen.insert(name.as_str()) {
                ordered.push(group);
            }
        }
        ordered
    }
    pub fn resolve(&self, name: &str) -> Result<MemberSource, String> {
        let mut found = Vec::new();
        if self.proxies.contains_key(name) {
            found.push(MemberSource {
                provider: None,
                name: name.into(),
            });
        }
        for (provider, p) in &self.providers {
            if p.vehicle == "Compatible" {
                continue;
            }
            for node in &p.proxies {
                if node.name == name {
                    found.push(MemberSource {
                        provider: Some(provider.clone()),
                        name: name.into(),
                    });
                }
            }
        }
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => Err("Source unavailable".into()),
            _ => Err("Ambiguous source".into()),
        }
    }
    pub fn node(&self, source: &MemberSource) -> Option<&Proxy> {
        match &source.provider {
            None => self.proxies.get(&source.name),
            Some(p) => self
                .providers
                .get(p)?
                .proxies
                .iter()
                .find(|v| v.name == source.name),
        }
    }
    pub fn structure(&self) -> Value {
        json!({"proxies":self.proxies.iter().map(|(n,p)| (n,&p.kind,&p.all)).collect::<Vec<_>>(),
            "providers":self.providers.iter().map(|(n,p)| (n,&p.vehicle,&p.updated_at,p.proxies.iter().map(|v| (&v.name,&v.kind)).collect::<Vec<_>>())).collect::<Vec<_>>()})
    }
}

#[derive(Debug)]
pub struct Snapshot {
    pub proxies: Result<Proxies, Failure>,
    pub proxy_providers: Result<Providers, Failure>,
    pub rules: Result<Vec<Rule>, Failure>,
    pub rule_providers: Result<Providers, Failure>,
}
fn decode<T: serde::de::DeserializeOwned>(value: Value, key: &str) -> Result<T, Failure> {
    serde_json::from_value(value.get(key).cloned().ok_or(Failure::InvalidData)?)
        .map_err(|_| Failure::InvalidData)
}
async fn proxies(c: &Client, b: &Backend) -> Result<Proxies, Failure> {
    decode(get(c, b, "/proxies").await?, "proxies")
}
async fn providers(c: &Client, b: &Backend, proxy: bool) -> Result<Providers, Failure> {
    decode(
        get(
            c,
            b,
            if proxy {
                "/providers/proxies"
            } else {
                "/providers/rules"
            },
        )
        .await?,
        "providers",
    )
}
async fn rules(c: &Client, b: &Backend) -> Result<Vec<Rule>, Failure> {
    let rows: Vec<Rule> = decode(get(c, b, "/rules").await?, "rules")?;
    if rows.iter().enumerate().any(|(i, r)| i != r.index) {
        return Err(Failure::InvalidData);
    }
    Ok(rows)
}
pub async fn snapshot(b: &Backend) -> Snapshot {
    match client(b) {
        Ok(c) => {
            let (proxies, proxy_providers, rules, rule_providers) = tokio::join!(
                proxies(&c, b),
                providers(&c, b, true),
                rules(&c, b),
                providers(&c, b, false)
            );
            Snapshot {
                proxies,
                proxy_providers,
                rules,
                rule_providers,
            }
        }
        Err(e) => Snapshot {
            proxies: Err(e.clone()),
            proxy_providers: Err(e.clone()),
            rules: Err(e.clone()),
            rule_providers: Err(e),
        },
    }
}
async fn catalog(c: &Client, b: &Backend) -> Result<Catalog, Failure> {
    let (proxies, providers) = tokio::try_join!(proxies(c, b), providers(c, b, true))?;
    Ok(Catalog { proxies, providers })
}
fn path(b: &Backend, segments: &[&str]) -> Result<Url, Failure> {
    if segments
        .iter()
        .any(|s| s.is_empty() || matches!(*s, "." | "..") || s.chars().any(char::is_control))
    {
        return Err(Failure::InvalidData);
    }
    let mut url = b.url("/", false).map_err(|_| Failure::InvalidData)?;
    url.path_segments_mut()
        .map_err(|_| Failure::InvalidData)?
        .clear()
        .extend(segments);
    Ok(url)
}
async fn request(
    c: &Client,
    method: Method,
    url: Url,
    data: Option<Value>,
    seconds: u64,
) -> Result<Vec<u8>, Failure> {
    let mut req = c.request(method, url).timeout(Duration::from_secs(seconds));
    if let Some(data) = data {
        req = req.json(&data);
    }
    body(req.send().await.map_err(http_failure)?).await
}
fn write_error(error: Failure) -> String {
    if matches!(
        error,
        Failure::Transport | Failure::Timeout | Failure::InvalidData
    ) {
        format!("Outcome unknown: {error}; no retry; related closure skipped")
    } else {
        format!("Action failed: {error}")
    }
}

pub async fn select(b: &Backend, group: &str, member: Option<&str>, close_related: bool) -> String {
    let Ok(c) = client(b) else {
        return "Cannot create backend client".into();
    };
    let before = match proxies(&c, b).await {
        Ok(v) => v,
        Err(e) => return format!("Selection not sent: {e}"),
    };
    let Some(g) = before.get(group) else {
        return "Group changed; select again".into();
    };
    if !g.selectable() || member.is_none() && !g.automatic() {
        return "This group does not support that selection".into();
    }
    if let Some(m) = member {
        if !g.all.as_ref().is_some_and(|v| v.iter().any(|n| n == m)) {
            return "Member changed; select again".into();
        }
    }
    if g.satisfied(member) {
        return "Already selected; no change or related closure".into();
    }
    let planned = if close_related {
        get(&c, b, "/connections")
            .await
            .and_then(connections)
            .ok()
            .map(|rows| {
                rows.into_iter()
                    .filter(|v| {
                        v.extra
                            .get("chains")
                            .and_then(Value::as_array)
                            .is_some_and(|chain| chain.iter().any(|n| n.as_str() == Some(group)))
                    })
                    .map(|v| v.id)
                    .collect::<Vec<_>>()
            })
    } else {
        None
    };
    let url = match path(b, &["proxies", group]) {
        Ok(u) => u,
        Err(e) => return format!("Selection not sent: {e}"),
    };
    if let Err(e) = request(
        &c,
        if member.is_some() {
            Method::PUT
        } else {
            Method::DELETE
        },
        url,
        member.map(|name| json!({"name":name})),
        15,
    )
    .await
    {
        return write_error(e);
    }
    match proxies(&c, b).await {
        Ok(after) if after.get(group).is_some_and(|g| g.satisfied(member)) => {}
        Ok(_) => {
            return "Selection acknowledged; target state not confirmed; related closure skipped"
                .into()
        }
        Err(e) => {
            return format!(
                "Selection acknowledged; state sync failed: {e}; related closure skipped"
            )
        }
    }
    let mut result = "Proxy switched".to_string();
    if !close_related {
        return result;
    }
    let Some(planned) = planned else {
        return format!("{result}; related closure skipped: connection snapshot unavailable");
    };
    let active = match get(&c, b, "/connections").await.and_then(connections) {
        Ok(v) => v,
        Err(e) => return format!("{result}; related closure skipped: {e}"),
    };
    let ids: Vec<_> = planned
        .into_iter()
        .filter(|id| active.iter().any(|v| &v.id == id))
        .collect();
    let results: Vec<_> = stream::iter(ids.into_iter().map(|id| {
        let b = b.clone();
        async move { super::close_connection(&b, &id).await }
    }))
    .buffer_unordered(5)
    .collect()
    .await;
    let failed = results
        .iter()
        .filter(|r| !matches!(r, CloseResult::Closed | CloseResult::AlreadyClosed))
        .count();
    result.push_str(&format!("; {} related closed", results.len() - failed));
    if failed > 0 {
        result.push_str(&format!("; {failed} closure failed/unknown (partial)"));
    }
    result
}
pub async fn set_rule(b: &Backend, expected: &[Rule], index: usize, disabled: bool) -> String {
    let Ok(c) = client(b) else {
        return "Cannot create backend client".into();
    };
    let current = match rules(&c, b).await {
        Ok(v) => v,
        Err(e) => return format!("Rule not sent: {e}"),
    };
    if !current
        .iter()
        .map(Rule::identity)
        .eq(expected.iter().map(Rule::identity))
    {
        return "Rule changed; select again".into();
    }
    let Some(r) = current.get(index) else {
        return "Rule changed; select again".into();
    };
    let Some(now) = r.disabled() else {
        return "Rule enable/disable unsupported".into();
    };
    if now == disabled {
        return "Rule already at target state; no write".into();
    }
    let url = match path(b, &["rules", "disable"]) {
        Ok(v) => v,
        Err(e) => return e.to_string(),
    };
    if let Err(e) = request(
        &c,
        Method::PATCH,
        url,
        Some(json!({index.to_string():disabled})),
        15,
    )
    .await
    {
        return write_error(e);
    }
    match rules(&c, b).await {
        Ok(rows)
            if rows
                .iter()
                .map(Rule::identity)
                .eq(expected.iter().map(Rule::identity))
                && rows.get(index).and_then(Rule::disabled) == Some(disabled) =>
        {
            if disabled {
                "Rule disabled · Runtime only; related closure skipped: no unique association; close connections manually".into()
            } else {
                "Rule enabled · Runtime only".into()
            }
        }
        Ok(_) => "Rule acknowledged; target state not confirmed; no related closure".into(),
        Err(e) => format!("Rule acknowledged; state sync failed: {e}; no related closure"),
    }
}
pub async fn provider_action(b: &Backend, name: &str, proxy: bool, health: bool) -> String {
    let Ok(c) = client(b) else {
        return "Cannot create backend client".into();
    };
    let current = match providers(&c, b, proxy).await {
        Ok(v) => v,
        Err(e) => return format!("Provider action not sent: {e}"),
    };
    let Some(p) = current.get(name) else {
        return "Provider changed; select again".into();
    };
    if !health && !p.refreshable() {
        return format!("{} Provider has no refresh action", p.vehicle);
    }
    if health && (!proxy || p.vehicle == "Compatible") {
        return "Health check unsupported".into();
    }
    let mut segments = vec!["providers", if proxy { "proxies" } else { "rules" }, name];
    if health {
        segments.push("healthcheck");
    }
    let url = match path(b, &segments) {
        Ok(v) => v,
        Err(e) => return e.to_string(),
    };
    if let Err(e) = request(
        &c,
        if health { Method::GET } else { Method::PUT },
        url,
        None,
        120,
    )
    .await
    {
        return write_error(e);
    }
    match providers(&c, b, proxy).await {
        Ok(_) => {
            if health {
                "Provider health check complete".into()
            } else {
                "Provider updated".into()
            }
        }
        Err(e) => format!("Provider action acknowledged; state sync failed: {e}"),
    }
}
pub async fn prepare_test(b: &Backend, expected: &Catalog) -> Result<Client, String> {
    let c = client(b).map_err(|e| e.to_string())?;
    let latest = catalog(&c, b).await.map_err(|e| e.to_string())?;
    if latest.structure() != expected.structure() {
        return Err("Source changed; test cancelled".into());
    }
    Ok(c)
}
pub async fn test_member(
    c: &Client,
    b: &Backend,
    source: &MemberSource,
    prefs: &RoutingPreferences,
) -> Result<u64, String> {
    let segments = match &source.provider {
        Some(p) => vec![
            "providers",
            "proxies",
            p.as_str(),
            source.name.as_str(),
            "healthcheck",
        ],
        None => vec!["proxies", source.name.as_str(), "delay"],
    };
    let mut url = path(b, &segments).map_err(|e| e.to_string())?;
    let timeout = prefs.timeout_ms.min(2000);
    url.query_pairs_mut()
        .append_pair("url", &prefs.test_url)
        .append_pair("timeout", &timeout.to_string());
    let response = c
        .get(url)
        .timeout(Duration::from_millis(u64::from(timeout) + 2000))
        .send()
        .await
        .map_err(|e| http_failure(e).to_string())?;
    let data = body(response).await.map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_slice(&data).map_err(|_| "Invalid delay response")?;
    value["delay"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| "Test failed".into())
}
