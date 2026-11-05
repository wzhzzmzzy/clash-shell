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
async fn external_backend_settings_do_not_create_or_start_managed_core() {
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&dir.path().join("client.json"), &fake.backend);
    until(&mut a, |a| a.connected).await;
    let original = a.target.clone();
    a.managed.root = dir.path().join("optional");
    support::settings_tab(&mut a, 5);
    assert!(matches!(a.overlay, Some(Overlay::Backend(_))));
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

#[tokio::test]
async fn backend_tab_edits_external_connections_and_shows_only_managed_controls_in_managed_mode() {
    use clash_shell::{
        app::{managed::BackendForm, settings::TABS},
        config::{Change, Profile, Store},
    };
    let fake = Fake::start("hidden-secret").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.json");
    Store::new(path.clone())
        .save(Change::Upsert {
            original: None,
            updated: Box::new(Profile {
                id: "external".into(),
                label: "Saved external".into(),
                backend: fake.backend.clone(),
            }),
            previous_last: None,
        })
        .unwrap();
    let mut a = app(&path, &fake.backend);
    until(&mut a, |a| a.connected).await;
    support::settings_tab(&mut a, 5);
    assert_eq!(
        TABS,
        &[
            "Core",
            "TUN",
            "Tests",
            "Logs",
            "Providers",
            "Backend",
            "Actions",
            "Palette"
        ]
    );
    let screen = snapshot(&a, 80, 24);
    assert!(screen.contains("Saved external"));
    assert!(!screen.contains("hidden-secret"));
    assert!(!screen.contains("Start at login"));
    press(&mut a, K::Down);
    press(&mut a, K::Down);
    press(&mut a, K::Char('e'));
    assert!(
        matches!(&a.overlay, Some(Overlay::Form(f)) if f.fields[2] == fake.backend.host && f.fields[4] == "hidden-secret")
    );
    press(&mut a, K::Esc);
    a.managed.active = true;
    // A pre-upgrade controller omits startup fields. The new UI must not invent an On/Off value.
    a.managed.status = Some(
        serde_json::from_value(json!({
            "binary": "/custom/mihomo", "profiles": [], "current": null,
            "backend": null, "message": ""
        }))
        .unwrap(),
    );
    a.overlay = Some(Overlay::Backend(BackendForm::default()));
    for (w, h) in [(80, 24), (120, 36)] {
        let screen = snapshot(&a, w, h);
        assert!(screen.contains("Core executable"));
        assert!(screen.contains("Start at login"));
        assert!(screen.contains("Unavailable"));
        assert!(!screen.contains("Saved external"));
    }
    for _ in 0..6 {
        press(&mut a, K::Down);
    }
    press(&mut a, K::Enter);
    assert!(!a.managed.busy);
    assert!(a.managed.message.contains("upgrading"));
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
}
async fn attach(root: &std::path::Path) -> Client {
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if let Ok(c) = Client::existing(root) {
                if c.request(Command::Ready).await.is_ok() {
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

#[tokio::test]
async fn managed_startup_connects_without_opening_settings() {
    use clash_shell::{
        app::{Application, Options},
        config::{Change, Store},
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("managed");
    let _controller = Controller(tokio::spawn(managed::serve(root.clone())));
    let client = attach(&root).await;
    let ready = client.request(Command::Ready).await.unwrap().status;
    assert!(ready.autostart.is_none() && ready.autostart_error.is_none());

    for saved_mode in [true, false] {
        let store = Store::new(dir.path().join(format!("client-{saved_mode}.json")));
        let options = if saved_mode {
            store
                .save(Change::Managed {
                    original: None,
                    updated: Some(root.clone()),
                })
                .unwrap();
            Options::default()
        } else {
            Options {
                managed: true,
                managed_dir: Some(root.clone()),
                ..Options::default()
            }
        };

        let mut a = Application::new(store, options);
        assert!(a.overlay.is_none(), "Managed startup opened Settings");
        until(&mut a, |a| a.managed.active && !a.managed.busy).await;
        assert!(a.overlay.is_none(), "Managed connection opened Settings");
        assert_eq!(a.managed.root, root);

        support::settings_tab(&mut a, 5);
        assert!(matches!(a.overlay, Some(Overlay::Backend(_))));
        press(&mut a, K::Esc);
        assert!(a.overlay.is_none());
        assert!(a.managed.active);
    }
}

#[tokio::test]
async fn managed_readiness_falls_back_to_older_controllers() {
    use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
    use std::sync::{Arc, Mutex};
    let actions = Arc::new(Mutex::new(Vec::new()));
    let observed = actions.clone();
    let router = Router::new().route(
        "/command",
        post(move |Json(request): Json<Value>| {
            let observed = observed.clone();
            async move {
                observed
                    .lock()
                    .unwrap()
                    .push(request["action"].as_str().unwrap().to_owned());
                if request["action"] == "ready" {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                Json(serde_json::json!({"error":null,"status":{
                    "binary":"legacy-core","profiles":[],"current":null,"backend":null,
                    "message":"legacy controller","autostart":true
                }}))
                .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let _server = Controller(tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .map_err(|e| e.to_string())
    }));
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("controller.json"),
        serde_json::to_vec(&serde_json::json!({
            "port":port,"token":uuid::Uuid::new_v4().to_string()
        }))
        .unwrap(),
    )
    .unwrap();
    let (_, status) = Client::connect(
        root.path().to_owned(),
        std::path::Path::new("must-not-spawn"),
    )
    .await
    .unwrap();
    assert_eq!(status.autostart, Some(true));
    assert_eq!(*actions.lock().unwrap(), ["ready", "status"]);
}
