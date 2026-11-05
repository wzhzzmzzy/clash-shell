mod support;
use clash_shell::{
    app::Overlay,
    managed::{self, Client, Command, Source, Status},
};
use crossterm::event::KeyCode as K;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use support::{app, press, snapshot, until, Fake};

#[tokio::test]
async fn external_mode_and_opening_managed_settings_do_not_create_or_start_anything() {
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&dir.path().join("client.json"), &fake.backend);
    until(&mut a, |a| a.connected).await;
    let original = a.target.clone();
    a.managed.root = dir.path().join("optional");
    support::settings_tab(&mut a, 8);
    assert!(matches!(a.overlay, Some(Overlay::Managed(_))));
    for (w, h) in [(80, 24), (120, 36)] {
        let screen = snapshot(&a, w, h);
        assert!(screen.contains("Managed"));
        assert!(screen.contains("External"));
    }
    press(&mut a, K::Down);
    press(&mut a, K::Enter);
    assert!(!a.managed.busy);
    assert!(!a.managed.active);
    assert!(!a.managed.root.exists());
    assert_eq!(a.target, original);
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
    press(&mut a, K::Char('q'));
    assert!(a.overlay.is_none());
    assert!(!a.quit);
}
async fn attach(root: &std::path::Path) -> Client {
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if let Ok(c) = Client::existing(root) {
                if c.request(Command::Status).await.is_ok() {
                    return c;
                }
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("managed controller ready")
}
async fn command(c: &Client, command: Command) -> Status {
    let reply = c.request(command).await.unwrap();
    assert!(reply.error.is_none(), "{:?}", reply.error);
    reply.status
}
async fn config(status: &Status) -> Value {
    let b = status.backend.as_ref().unwrap();
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{}/configs", b.address()))
        .bearer_auth(&b.secret)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}
struct Controller(tokio::task::JoinHandle<Result<(), String>>);
impl Drop for Controller {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test]
#[ignore = "Set MIHOMO_TEST_BINARY to an official Mihomo executable"]
async fn managed_subscription_switch_persistent_settings_restart_and_external_isolation() {
    use axum::{routing::get, Router};
    let binary = std::env::var("MIHOMO_TEST_BINARY").expect("MIHOMO_TEST_BINARY");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("managed");
    let content = Arc::new(std::sync::Mutex::new(
        "mode: rule\nrules: ['MATCH,DIRECT']\n".to_owned(),
    ));
    let shared = content.clone();
    let server = Router::new().route(
        "/subscription",
        get(move || {
            let value = shared.lock().unwrap().clone();
            async move { value }
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let subscription = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let external = Fake::start("external-secret").await;
    let root2 = root.clone();
    let controller = Controller(tokio::spawn(managed::serve(root2)));
    let client = attach(&root).await;
    command(
        &client,
        Command::Binary {
            path: binary.clone(),
        },
    )
    .await;
    let one = command(
        &client,
        Command::Import {
            name: "Subscription".into(),
            source: Source::Url(format!(
                "http://127.0.0.1:{port}/subscription?token=private"
            )),
        },
    )
    .await;
    assert!(one.backend.is_none());
    let first = one.profiles[0].id.clone();
    let running = command(&client, Command::Activate { id: first.clone() }).await;
    assert_eq!(config(&running).await["mode"], "rule");
    let resumed = command(
        &client,
        Command::Binary {
            path: binary.clone(),
        },
    )
    .await;
    assert_eq!(running.backend, resumed.backend);
    command(
        &client,
        Command::Setting {
            path: "/tun/stack".into(),
            expected: config(&running).await["tun"]["stack"].clone(),
            value: json!("mixed"),
        },
    )
    .await;
    command(
        &client,
        Command::Setting {
            path: "/mode".into(),
            expected: json!("rule"),
            value: json!("global"),
        },
    )
    .await;
    let source = dir.path().join("original.yaml");
    let raw = "mode: direct\nrules: ['MATCH,REJECT']\n";
    std::fs::write(&source, raw).unwrap();
    let two = command(
        &client,
        Command::Import {
            name: "Local".into(),
            source: Source::File(source.clone()),
        },
    )
    .await;
    let second = two.profiles[1].id.clone();
    let changed = command(&client, Command::Activate { id: second.clone() }).await;
    assert_eq!(config(&changed).await["mode"], "global");
    assert_eq!(std::fs::read_to_string(source).unwrap(), raw);
    command(&client, Command::Activate { id: first.clone() }).await;
    *content.lock().unwrap() = "mode: direct\nrules: ['MATCH,REJECT']\n".into();
    let refreshed = command(&client, Command::Refresh { id: first.clone() }).await;
    assert_eq!(config(&refreshed).await["mode"], "global");
    let before = std::fs::read(root.join("state.json")).unwrap();
    *content.lock().unwrap() = "not: [valid YAML".into();
    let failed = client
        .request(Command::Refresh { id: first.clone() })
        .await
        .unwrap();
    assert!(failed.error.is_some());
    assert_eq!(std::fs::read(root.join("state.json")).unwrap(), before);
    assert_eq!(config(&failed.status).await["mode"], "global");
    // Dropping a UI/client does not stop the owned core.
    drop(client);
    let client = attach(&root).await;
    let resumed = command(&client, Command::Status).await;
    assert_eq!(config(&resumed).await["mode"], "global");
    let restarted = command(&client, Command::Restart).await;
    assert_eq!(config(&restarted).await["mode"], "global");
    assert_eq!(
        config(&restarted).await["tun"]["stack"]
            .as_str()
            .unwrap()
            .to_lowercase(),
        "mixed"
    );
    let stopped = command(&client, Command::Stop).await;
    assert!(stopped.backend.is_none());
    assert!(external.data.core_writes.lock().unwrap().is_empty());
    assert!(external.data.deleted.lock().unwrap().is_empty());
    drop(controller);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = std::fs::remove_file(root.join("controller.json"));
    let root2 = root.clone();
    let _controller = Controller(tokio::spawn(managed::serve(root2)));
    let restored = attach(&root).await;
    let status = command(&restored, Command::Status).await;
    assert!(status.backend.is_none());
    assert_eq!(status.current, Some(first));
    let status = command(&restored, Command::Start).await;
    assert_eq!(config(&status).await["mode"], "global");
    command(&restored, Command::Stop).await;
    subscription.abort();
}
