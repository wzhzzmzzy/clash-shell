use super::*;
use axum::http::Method;
use serde_json::{json, Value};
use std::collections::HashMap;

pub struct RoutingData {
    pub proxies: Value,
    pub proxy_providers: Value,
    pub rules: Value,
    pub rule_providers: Value,
    pub reads: HashMap<String, u16>,
    pub writes: Vec<(String, String, Value)>,
    pub delays: Vec<(String, HashMap<String, String>)>,
    pub action_status: u16,
    pub stall_action: bool,
    pub fail_sync: bool,
    pub new_connection: Option<Value>,
}
impl Default for RoutingData {
    fn default() -> Self {
        Self {
            proxies: json!({}),
            proxy_providers: json!({}),
            rules: json!([]),
            rule_providers: json!({}),
            reads: HashMap::new(),
            writes: vec![],
            delays: vec![],
            action_status: 204,
            stall_action: false,
            fail_sync: false,
            new_connection: None,
        }
    }
}
pub async fn handle(
    State(data): State<Arc<Data>>,
    headers: HeaderMap,
    method: Method,
    OriginalUri(uri): OriginalUri,
    RequestPath(params): RequestPath<HashMap<String, String>>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if let Err(e) = guard(&data, &headers, &format!("{method} {path}")) {
        return e.into_response();
    }
    let (response, stall) = {
        let mut r = data.routing.lock().unwrap();
        let code = r.reads.get(path).copied().unwrap_or(200);
        if method == Method::GET && code != 200 {
            return StatusCode::from_u16(code).unwrap().into_response();
        }
        let name = params.get("name");
        let provider = params.get("provider");
        if method == Method::GET && path.ends_with("/delay")
            || method == Method::GET
                && provider.is_some()
                && name.is_some()
                && path.ends_with("/healthcheck")
        {
            r.delays.push((path.into(), query));
            return if name.is_some_and(|n| n == "bad") {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else {
                Json(json!({"delay":37})).into_response()
            };
        }
        if method == Method::GET && !path.ends_with("/healthcheck") {
            let value = match path {
                "/proxies" => json!({"proxies":r.proxies}),
                "/providers/proxies" => json!({"providers":r.proxy_providers}),
                "/rules" => json!({"rules":r.rules}),
                "/providers/rules" => json!({"providers":r.rule_providers}),
                _ => return StatusCode::NOT_FOUND.into_response(),
            };
            return Json(value).into_response();
        }
        let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        r.writes
            .push((method.to_string(), path.into(), value.clone()));
        let code = r.action_status;
        if code == 204 {
            if path.starts_with("/proxies/") {
                if let Some(n) = name {
                    if let Some(p) = r.proxies.get_mut(n) {
                        if method == Method::PUT {
                            p["now"] = value["name"].clone();
                            if p["type"] != "Selector" {
                                p["fixed"] = value["name"].clone();
                            }
                        } else if method == Method::DELETE {
                            p["fixed"] = json!("");
                        }
                    }
                }
                if let Some(conn) = r.new_connection.take() {
                    data.snapshot.lock().unwrap()["connections"]
                        .as_array_mut()
                        .unwrap()
                        .push(conn);
                }
                if r.fail_sync {
                    r.reads.insert("/proxies".into(), 503);
                }
            } else if path == "/rules/disable" {
                for (k, v) in value.as_object().unwrap() {
                    let i: usize = k.parse().unwrap();
                    r.rules[i]["extra"]["disabled"] = v.clone();
                }
            }
        }
        (
            (StatusCode::from_u16(code).unwrap(), "untrusted action body").into_response(),
            r.stall_action,
        )
    };
    if stall {
        data.action_release.notified().await;
    }
    response
}
