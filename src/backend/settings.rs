use super::{body, client, get, http_failure, Failure};
use crate::config::Backend;
use reqwest::Method;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Copy)]
pub enum Kind {
    Toggle,
    Choice(&'static [&'static str]),
    Port,
    Text,
}
#[derive(Clone, Copy)]
pub struct Field {
    pub label: &'static str,
    pub path: &'static str,
    pub kind: Kind,
    pub hint: &'static str,
}
use Kind::*;
pub const CORE: &[Field] = &[
    Field {
        label: "Mode",
        path: "/mode",
        kind: Choice(&["rule", "global", "direct"]),
        hint: "How the core routes traffic",
    },
    Field {
        label: "Core log level",
        path: "/log-level",
        kind: Choice(&["debug", "info", "warning", "error", "silent"]),
        hint: "Core output level; Logs controls the local subscription",
    },
    Field {
        label: "Allow LAN",
        path: "/allow-lan",
        kind: Toggle,
        hint: "Allow other devices to use the proxy listeners",
    },
    Field {
        label: "IPv6",
        path: "/ipv6",
        kind: Toggle,
        hint: "Enable IPv6 resolution and connections",
    },
    Field {
        label: "Sniffing",
        path: "/sniffing",
        kind: Toggle,
        hint: "Use protocol sniffing to identify destinations",
    },
    Field {
        label: "TCP concurrent",
        path: "/tcp-concurrent",
        kind: Toggle,
        hint: "Race resolved IP addresses when connecting",
    },
    Field {
        label: "Find process",
        path: "/find-process-mode",
        kind: Choice(&["strict", "always", "off"]),
        hint: "Process lookup policy",
    },
    Field {
        label: "Bind address",
        path: "/bind-address",
        kind: Text,
        hint: "Proxy listen address; * binds all interfaces",
    },
    Field {
        label: "HTTP port",
        path: "/port",
        kind: Port,
        hint: "0 disables this listener; 1–65535 enables it",
    },
    Field {
        label: "SOCKS port",
        path: "/socks-port",
        kind: Port,
        hint: "0 disables this listener; 1–65535 enables it",
    },
    Field {
        label: "Mixed port",
        path: "/mixed-port",
        kind: Port,
        hint: "HTTP + SOCKS; 0 disables this listener",
    },
    Field {
        label: "Redir port",
        path: "/redir-port",
        kind: Port,
        hint: "Transparent redirect; platform support is required",
    },
    Field {
        label: "TProxy port",
        path: "/tproxy-port",
        kind: Port,
        hint: "Transparent proxy; platform support is required",
    },
];
pub const TUN: &[Field] = &[
    Field {
        label: "Enable TUN",
        path: "/tun/enable",
        kind: Toggle,
        hint: "Requires core privileges; may change system routes",
    },
    Field {
        label: "IP stack",
        path: "/tun/stack",
        kind: Choice(&["system", "gvisor", "mixed"]),
        hint: "TUN networking stack",
    },
    Field {
        label: "Device name",
        path: "/tun/device",
        kind: Text,
        hint: "TUN interface name; platform naming rules apply",
    },
    Field {
        label: "Outbound interface",
        path: "/interface-name",
        kind: Text,
        hint: "Empty lets the core choose its outbound interface",
    },
    Field {
        label: "Auto route",
        path: "/tun/auto-route",
        kind: Toggle,
        hint: "Let the core configure TUN routes",
    },
    Field {
        label: "Auto detect interface",
        path: "/tun/auto-detect-interface",
        kind: Toggle,
        hint: "Detect the default outbound interface",
    },
    Field {
        label: "Strict route",
        path: "/tun/strict-route",
        kind: Toggle,
        hint: "Enforce TUN routes; depends on platform support",
    },
];
impl Field {
    pub(crate) fn same(self, actual: Option<&Value>, expected: &Value) -> bool {
        match (self.kind, actual.and_then(Value::as_str), expected.as_str()) {
            (Choice(_), Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => actual == Some(expected),
        }
    }
    pub fn parse(self, input: &str) -> Result<Value, String> {
        let input = input.trim();
        match self.kind {
            Toggle => input
                .parse::<bool>()
                .map(Value::Bool)
                .map_err(|_| "Choose true or false".into()),
            Choice(choices) => choices
                .iter()
                .find(|c| c.eq_ignore_ascii_case(input))
                .map(|s| json!(s))
                .ok_or_else(|| format!("Choose {}", choices.join(" / "))),
            Port => input
                .parse::<u16>()
                .map(|n| json!(n))
                .map_err(|_| "Port must be 0–65535".into()),
            Text if input.chars().any(char::is_control) => {
                Err("Control characters are not allowed".into())
            }
            Text if self.path == "/bind-address"
                && input != "*"
                && input.parse::<std::net::IpAddr>().is_err() =>
            {
                Err("Enter an IP address or *".into())
            }
            Text => Ok(json!(input)),
        }
    }
}
pub fn value_text(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}
pub async fn fetch(b: &Backend) -> Result<Value, String> {
    let c = client(b).map_err(|e| e.to_string())?;
    let value = get(&c, b, "/configs").await.map_err(|e| e.to_string())?;
    if !value.is_object() {
        return Err("Invalid core configuration".into());
    }
    Ok(value)
}
fn write_error(e: Failure) -> String {
    if matches!(
        e,
        Failure::Transport | Failure::Timeout | Failure::InvalidData
    ) {
        format!("Outcome unknown: {e}; no automatic retry")
    } else {
        format!("Request rejected: {e}")
    }
}
// Returns readback even on mismatch so the screen always shows the core's actual value.
pub async fn patch(
    b: &Backend,
    field: Field,
    expected: Value,
    value: Value,
) -> (Option<Value>, String) {
    let result = async {
        let c = client(b).map_err(|e| e.to_string())?;
        let current = get(&c, b, "/configs").await.map_err(|e| e.to_string())?;
        if !field.same(current.pointer(field.path), &expected) {
            return Ok((
                Some(current),
                "Value changed elsewhere; refreshed; edit again".into(),
            ));
        }
        if field.same(current.pointer(field.path), &value) {
            return Ok((Some(current), "Already applied · Runtime only".into()));
        }
        let mut data = json!({});
        let parts: Vec<_> = field.path.trim_start_matches('/').split('/').collect();
        if parts.len() == 2 {
            // Mihomo's tun.enable is a non-pointer bool: omitting it would disable TUN.
            let enable = current
                .pointer("/tun/enable")
                .and_then(Value::as_bool)
                .ok_or("TUN state unavailable")?;
            data[parts[0]] = json!({"enable":enable});
            data[parts[0]][parts[1]] = value.clone();
        } else {
            data[parts[0]] = value.clone();
        }
        let request = c
            .patch(b.url("/configs", false).map_err(|e| e.to_string())?)
            .timeout(Duration::from_secs(15))
            .json(&data);
        body(
            request
                .send()
                .await
                .map_err(http_failure)
                .map_err(write_error)?,
        )
        .await
        .map_err(write_error)?;
        let actual = get(&c, b, "/configs")
            .await
            .map_err(|e| format!("Request accepted; readback failed: {e}; refresh to verify"))?;
        let message = if field.same(actual.pointer(field.path), &value) {
            "Applied and verified · Runtime only".into()
        } else {
            "Core did not apply the requested value; showing actual state".into()
        };
        Ok::<_, String>((Some(actual), message))
    }
    .await;
    result.unwrap_or_else(|e| (None, e))
}

#[derive(Clone, Copy)]
pub struct Action {
    pub label: &'static str,
    pub path: &'static str,
    pub warning: &'static str,
}
pub const ACTIONS: &[Action] = &[
    Action {
        label: "Reload configuration",
        path: "/configs?force=true",
        warning: "Reload the backend file; runtime overrides may be reset.",
    },
    Action {
        label: "Flush FakeIP cache",
        path: "/cache/fakeip/flush",
        warning: "Clear cached FakeIP mappings on the backend.",
    },
    Action {
        label: "Update GEO databases",
        path: "/upgrade/geo",
        warning: "Download and replace the backend GEO databases.",
    },
    Action {
        label: "Update web dashboard",
        path: "/upgrade/ui",
        warning: "Replace the backend web dashboard; this does not update the TUI.",
    },
    Action {
        label: "Upgrade core · auto",
        path: "/upgrade",
        warning: "Replace the backend executable using the core's current channel.",
    },
    Action {
        label: "Upgrade core · release",
        path: "/upgrade?channel=release",
        warning: "Replace the backend executable with the release channel version.",
    },
    Action {
        label: "Upgrade core · alpha",
        path: "/upgrade?channel=alpha",
        warning: "Replace the backend executable with the experimental alpha version.",
    },
    Action {
        label: "Restart core",
        path: "/restart",
        warning: "Restart the backend; active connections may be interrupted.",
    },
];
pub async fn action(b: &Backend, index: usize) -> String {
    let Some(action) = ACTIONS.get(index) else {
        return "Unknown action".into();
    };
    let result = async {
        let c = client(b).map_err(|e| e.to_string())?;
        let method = if index == 0 {
            Method::PUT
        } else {
            Method::POST
        };
        let url = format!("{}{}", b.address(), action.path);
        let request = c
            .request(method, url)
            .timeout(Duration::from_secs(120))
            .json(&json!({"path":"","payload":""}));
        body(
            request
                .send()
                .await
                .map_err(http_failure)
                .map_err(write_error)?,
        )
        .await
        .map_err(write_error)?;
        Ok::<_, String>(format!("{}: request accepted by core", action.label))
    }
    .await;
    result.unwrap_or_else(|e| e)
}
