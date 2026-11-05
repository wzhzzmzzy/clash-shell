mod support;
use clash_shell::{app::SourceState, config::Backend};
use crossterm::event::KeyCode as K;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};
use support::press;
use support::{app, snapshot, until};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct CoreProcess {
    child: Child,
}
impl Drop for CoreProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn start_core(binary: &Path, dir: &Path) -> CoreProcess {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("core.log"))
        .unwrap();
    CoreProcess {
        child: Command::new(binary)
            .arg("-d")
            .arg(dir)
            .arg("-f")
            .arg(dir.join("config.yaml"))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Set MIHOMO_TEST_BINARY to an official mihomo binary; requires openssl"]
async fn real_core_http_traffic_restart_and_tls() {
    let binary = PathBuf::from(std::env::var_os("MIHOMO_TEST_BINARY").expect("MIHOMO_TEST_BINARY"));
    let dir = tempfile::tempdir().unwrap();
    let api = free_port();
    let tls = free_port();
    let mixed = free_port();
    let cert = dir.path().join("cert.pem");
    let key = dir.path().join("key.pem");
    let result = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-addext",
            "extendedKeyUsage=serverAuth",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "openssl failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let config = serde_json::json!({
        "mixed-port":mixed,"allow-lan":false,"bind-address":"127.0.0.1","ipv6":false,
        "external-controller":format!("127.0.0.1:{api}"),"external-controller-tls":format!("127.0.0.1:{tls}"),
        "secret":"isolated-core-test","mode":"rule","log-level":"silent","find-process-mode":"off",
        "dns":{"enable":false},"tls":{"certificate":cert,"private-key":key},
        "proxies":[],"proxy-groups":[],"rules":["MATCH,DIRECT"]
    });
    std::fs::write(
        dir.path().join("config.yaml"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
    let mut core = Some(start_core(&binary, dir.path()));
    let backend = Backend {
        port: api,
        secret: "isolated-core-test".into(),
        ..Backend::default()
    };
    let mut application = app(&dir.path().join("client.json"), &backend);
    until(&mut application, |a| {
        a.connected
            && a.traffic.state == SourceState::Live
            && a.memory.state == SourceState::Live
            && a.connections.source.state == SourceState::Live
            && a.logs.source.state == SourceState::Live
    })
    .await;
    assert!(application.core.as_ref().unwrap().meta == Some(true));
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_port = target.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let router = axum::Router::new().route(
            "/payload",
            axum::routing::get(|| async { vec![b'x'; 128 * 1024] }),
        );
        axum::serve(target, router).await.unwrap();
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{mixed}")).unwrap())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let body = client
        .get(format!("http://127.0.0.1:{target_port}/payload"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body.len(), 128 * 1024);
    server.abort();
    until(&mut application, |a| {
        a.traffic
            .value
            .is_some_and(|v| v.down_total.unwrap_or(0) > 128 * 1024)
    })
    .await;
    let observed = application.traffic.value.unwrap();
    assert!(observed.down > 0 && observed.up > 0);
    until(&mut application, |a| {
        a.memory.value.is_some_and(|v| v.inuse > 0)
    })
    .await;
    assert!(application.memory.value.unwrap().inuse > 0);
    // Keep a real proxied socket open, identify it in /connections, then close it through the UI.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination_port = listener.local_addr().unwrap().port();
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    let held_server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut hello = [0; 4];
        socket.read_exact(&mut hello).await.unwrap();
        assert_eq!(&hello, b"ping");
        socket.write_all(b"pong").await.unwrap();
        let n = socket.read(&mut hello).await.unwrap();
        let _ = closed_tx.send(n);
    });
    let mut proxied = tokio::net::TcpStream::connect(("127.0.0.1", mixed))
        .await
        .unwrap();
    proxied.write_all(format!("CONNECT 127.0.0.1:{destination_port} HTTP/1.1\r\nHost: 127.0.0.1:{destination_port}\r\n\r\n").as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !response.ends_with(b"\r\n\r\n") && response.len() < 8192 {
            response.push(proxied.read_u8().await.unwrap());
        }
    })
    .await
    .unwrap();
    assert!(String::from_utf8_lossy(&response).contains("200"));
    proxied.write_all(b"ping").await.unwrap();
    let mut pong = [0; 4];
    tokio::time::timeout(Duration::from_secs(5), proxied.read_exact(&mut pong))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&pong, b"pong");
    let destination = destination_port.to_string();
    until(&mut application, |a| {
        a.connections.live.iter().any(|r| {
            r.data
                .metadata
                .get("destinationPort")
                .and_then(|v| v.as_str())
                == Some(&destination)
        }) && a
            .logs
            .entries
            .iter()
            .any(|r| r.record.message.contains(&destination))
    })
    .await;
    let index = application
        .connections
        .live
        .iter()
        .position(|r| {
            r.data
                .metadata
                .get("destinationPort")
                .and_then(|v| v.as_str())
                == Some(&destination)
        })
        .unwrap();
    let id = application.connections.live[index].data.id.clone();
    press(&mut application, K::Char('c'));
    press(&mut application, K::Home);
    for _ in 0..index {
        press(&mut application, K::Down);
    }
    press(&mut application, K::Enter);
    assert!(snapshot(&application, 120, 36).contains("Close this connection?"));
    press(&mut application, K::Left);
    press(&mut application, K::Enter);
    until(&mut application, |a| a.notice == "Connection closed").await;
    assert!(!application.connections.live.iter().any(|r| r.data.id == id));
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), closed_rx)
            .await
            .unwrap()
            .unwrap(),
        0
    );
    held_server.await.unwrap();
    drop(proxied);
    press(&mut application, K::Esc);
    // A fresh self-signed certificate must fail without an explicitly trusted CA.
    let secure = Backend {
        scheme: "https".into(),
        host: "localhost".into(),
        port: tls,
        secret: backend.secret.clone(),
    };
    let mut untrusted = app(&dir.path().join("untrusted.json"), &secure);
    until(&mut untrusted, |a| a.connection_error.is_some()).await;
    assert!(!untrusted.connected);
    drop(untrusted);
    let config_path = dir.path().join("tls-client.json");
    let trust_cert = cert.clone();
    let child = tokio::task::spawn_blocking(move || {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "trusted_tls_child", "--ignored", "--nocapture"])
            .env("CLASH_SHELL_TLS_PORT", tls.to_string())
            .env("CLASH_SHELL_TLS_CONFIG", config_path)
            .env("SSL_CERT_FILE", trust_cert)
            .env_remove("SSL_CERT_DIR")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    // Restart the isolated process. The client preserves the old view, then resumes with a gap.
    core.take();
    until(&mut application, |a| {
        !a.connected && a.connection_error.is_some()
    })
    .await;
    assert!(application.traffic.value.is_some());
    assert!(snapshot(&application, 120, 36).contains("Disconnected"));
    core = Some(start_core(&binary, dir.path()));
    until(&mut application, |a| {
        a.connected
            && a.traffic.state == SourceState::Live
            && a.memory.state == SourceState::Live
            && a.connections.source.state == SourceState::Live
            && a.logs.source.state == SourceState::Live
            && a.traffic.value.is_some_and(|v| v.down_total == Some(0))
    })
    .await;
    assert!(application.history.iter().any(|s| s.down.is_none()));
    println!("Verified official core {}, HTTP/WS, HTTPS/WSS, certificate trust and hostname checks, {} down bytes / {} up bytes, real connection close + peer EOF, live logs, restart recovery",application.core.as_ref().unwrap().version,observed.down_total.unwrap(),observed.up_total.unwrap());
    drop(core);
}

#[tokio::test]
#[ignore = "Helper runs in a child process with an isolated trust store"]
async fn trusted_tls_child() {
    let Ok(port) = std::env::var("CLASH_SHELL_TLS_PORT") else {
        return;
    };
    let path = PathBuf::from(std::env::var_os("CLASH_SHELL_TLS_CONFIG").unwrap());
    let mut backend = Backend {
        scheme: "https".into(),
        host: "localhost".into(),
        port: port.parse().unwrap(),
        secret: "isolated-core-test".into(),
    };
    let mut application = app(&path, &backend);
    until(&mut application, |a| {
        a.connected
            && a.traffic.state == SourceState::Live
            && a.memory.state == SourceState::Live
            && a.connections.source.state == SourceState::Live
            && a.logs.source.state == SourceState::Live
    })
    .await;
    drop(application);
    backend.host = "127.0.0.1".into();
    let mut wrong_host = app(&path, &backend);
    until(&mut wrong_host, |a| a.connection_error.is_some()).await;
    assert!(!wrong_host.connected);
    assert!(wrong_host.traffic.value.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Set MIHOMO_TEST_BINARY to an official mihomo binary"]
async fn real_core_proxy_rules_and_providers() {
    let binary = PathBuf::from(std::env::var_os("MIHOMO_TEST_BINARY").expect("MIHOMO_TEST_BINARY"));
    let dir = tempfile::tempdir().unwrap();
    let api_port = free_port();
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let delay_url = format!(
        "http://127.0.0.1:{}/generate_204",
        target.local_addr().unwrap().port()
    );
    let server = tokio::spawn(async move {
        let router = axum::Router::new().route(
            "/generate_204",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                axum::http::StatusCode::NO_CONTENT
            }),
        );
        axum::serve(target, router).await.unwrap();
    });
    std::fs::write(
        dir.path().join("proxies.yaml"),
        "proxies:\n  - name: provided / A\n    type: direct\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("rules.yaml"),
        "payload:\n  - example.test\n",
    )
    .unwrap();
    let config = serde_json::json!({
        "external-controller":format!("127.0.0.1:{api_port}"),"secret":"isolated-routing-test","mixed-port":0,"allow-lan":false,"mode":"rule","log-level":"silent","find-process-mode":"off","dns":{"enable":false},
        "proxy-providers":{"source / 中文":{"type":"file","path":"./proxies.yaml","health-check":{"enable":false,"url":delay_url}},"inline":{"type":"inline","payload":[{"name":"inline A","type":"direct"}]}},
        "proxy-groups":[{"name":"main / 中文","type":"select","proxies":["DIRECT","auto","REJECT"],"use":["source / 中文"]},{"name":"auto","type":"url-test","proxies":["DIRECT","REJECT"],"url":delay_url,"interval":3600}],
        "rule-providers":{"local / rules":{"type":"file","behavior":"domain","path":"./rules.yaml"},"inline":{"type":"inline","behavior":"domain","payload":["inline.test"]}},
        "rules":["RULE-SET,local / rules,main / 中文","DOMAIN,disabled.test,REJECT","MATCH,main / 中文"]
    });
    std::fs::write(
        dir.path().join("config.yaml"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
    let mut core = Some(start_core(&binary, dir.path()));
    let backend = Backend {
        port: api_port,
        secret: "isolated-routing-test".into(),
        ..Backend::default()
    };
    let mut a = app(&dir.path().join("client.json"), &backend);
    until(&mut a, |a| {
        a.connected
            && a.routing.proxies.state == SourceState::Live
            && a.routing.rules_source.state == SourceState::Live
            && a.routing.proxy_providers.state == SourceState::Live
            && a.routing.rule_providers_source.state == SourceState::Live
    })
    .await;
    assert_eq!(
        a.routing
            .catalog
            .groups()
            .iter()
            .map(|g| g.name.as_str())
            .collect::<Vec<_>>(),
        ["main / 中文", "auto", "GLOBAL"]
    );
    assert_eq!(
        a.routing
            .catalog
            .resolve("provided / A")
            .unwrap()
            .provider
            .as_deref(),
        Some("source / 中文")
    );
    // Runtime writes run only against this disposable loopback core.
    let before = clash_shell::backend::settings::fetch(&backend)
        .await
        .unwrap();
    let field = clash_shell::backend::settings::CORE[0];
    let (actual, message) = clash_shell::backend::settings::patch(
        &backend,
        field,
        before["mode"].clone(),
        json!("global"),
    )
    .await;
    assert_eq!(actual.unwrap()["mode"], "global", "{message}");
    let (actual, message) =
        clash_shell::backend::settings::patch(&backend, field, json!("global"), json!("rule"))
            .await;
    assert_eq!(actual.unwrap()["mode"], "rule", "{message}");
    let before = clash_shell::backend::settings::fetch(&backend)
        .await
        .unwrap();
    assert_eq!(before["tun"]["enable"], false);
    let original_stack = before["tun"]["stack"].clone();
    let requested_stack = if original_stack
        .as_str()
        .unwrap()
        .eq_ignore_ascii_case("mixed")
    {
        "system"
    } else {
        "mixed"
    };
    let field = clash_shell::backend::settings::TUN[1];
    let (actual, message) = clash_shell::backend::settings::patch(
        &backend,
        field,
        before["tun"]["stack"].clone(),
        json!(requested_stack),
    )
    .await;
    let actual = actual.unwrap();
    assert_eq!(actual["tun"]["enable"], false, "{message}");
    assert!(
        actual["tun"]["stack"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case(requested_stack),
        "{message}"
    );
    assert!(message.contains("verified"), "{message}");
    assert!(clash_shell::backend::settings::action(&backend, 1)
        .await
        .contains("accepted"));
    a.routing.choose_group("main / 中文".into());
    a.routing.expanded = true;
    a.routing.member = Some("provided / A".into());
    press(&mut a, K::Char(' '));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(
        a.routing.group().unwrap().now.as_deref(),
        Some("provided / A"),
        "{}",
        a.notice
    );
    a.routing.choose_group("auto".into());
    a.routing.expanded = true;
    a.routing.member = Some("DIRECT".into());
    press(&mut a, K::Char(' '));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(
        a.routing.group().unwrap().fixed.as_deref(),
        Some("DIRECT"),
        "{}",
        a.notice
    );
    press(&mut a, K::Char('a'));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(a.routing.group().unwrap().fixed.as_deref(), Some(""));
    a.config.routing.test_url = delay_url.clone();
    a.routing.choose_group("main / 中文".into());
    press(&mut a, K::Char('e'));
    until(&mut a, |a| a.routing.testing.is_empty()).await;
    let source = clash_shell::backend::routing::MemberSource {
        provider: Some("source / 中文".into()),
        name: "provided / A".into(),
    };
    assert!(
        a.routing
            .delays
            .get(&source)
            .is_some_and(|v| v.as_ref().is_ok_and(|ms| *ms >= 15)),
        "delays: {:?}",
        a.routing.delays
    );
    press(&mut a, K::Char('r'));
    press(&mut a, K::Right);
    a.routing.rule = 1;
    assert_eq!(a.routing.rules[1].disabled(), Some(false));
    press(&mut a, K::Char(' '));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(a.routing.rules[1].disabled(), Some(true), "{}", a.notice);
    press(&mut a, K::Left);
    a.routing.rule_provider = Some("local / rules".into());
    std::fs::write(
        dir.path().join("rules.yaml"),
        "payload:\n  - example.test\n  - second.test\n",
    )
    .unwrap();
    press(&mut a, K::Char(' '));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(
        a.routing.rule_providers["local / rules"].rule_count,
        Some(2),
        "{}",
        a.notice
    );
    support::settings_tab(&mut a, 4);
    a.routing.proxy_provider = Some("source / 中文".into());
    std::fs::write(dir.path().join("proxies.yaml"),"proxies:\n  - name: provided / A\n    type: direct\n  - name: provided B\n    type: direct\n").unwrap();
    press(&mut a, K::Char(' '));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(
        a.routing.catalog.providers["source / 中文"].proxies.len(),
        2,
        "{}",
        a.notice
    );
    press(&mut a, K::Char('e'));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert!(a.notice.contains("health check complete"), "{}", a.notice);
    // Runtime disabled flags are not re-applied by the client on restart.
    assert!(clash_shell::backend::settings::action(&backend, 0)
        .await
        .contains("accepted"));
    let restored = clash_shell::backend::settings::fetch(&backend)
        .await
        .unwrap();
    assert_eq!(restored["tun"]["stack"], original_stack);
    core.take();
    until(&mut a, |a| !a.connected).await;
    core = Some(start_core(&binary, dir.path()));
    until(&mut a, |a| {
        a.connected && a.routing.rules_source.state == SourceState::Live
    })
    .await;
    assert_eq!(a.routing.rules[1].disabled(), Some(false));
    println!("Verified official {}: encoded selector/provider names, Auto/fixed, per-member delay including provider node, runtime rule disable, file Rule/Proxy Provider refresh, provider health check, runtime mode/TUN stack readback, FakeIP flush, reload and restart without patch replay",a.core.as_ref().unwrap().version);
    server.abort();
    drop(core);
}
