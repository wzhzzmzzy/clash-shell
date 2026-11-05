mod support;
use clash_shell::{
    app::{Application, Options, Overlay, SourceState},
    backend::{Core, Event, Update},
    config::{Change, Profile, Store},
};
use crossterm::event::KeyCode as K;
use std::{sync::atomic::Ordering, time::Duration};
use support::*;

#[tokio::test]
async fn form_connects_saves_and_restores_real_http_ws_session() {
    let fake = Fake::start("test-q-secret").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut app = Application::new(Store::new(path.clone()), Options::default());
    assert!(snapshot(&app, 80, 24).contains("Connect backend"));
    fill_form(&mut app, &fake.backend, "My core");
    assert!(!app.quit);
    assert!(!snapshot(&app, 120, 36).contains("test-q-secret"));
    press(&mut app, K::Enter);
    until(&mut app, |a| {
        a.connected && a.traffic.state == SourceState::Live && a.memory.state == SourceState::Live
    })
    .await;
    let frame = snapshot(&app, 120, 36);
    assert!(
        frame.contains("Connected") && frame.contains("test-core") && frame.contains("32.00 MiB")
    );
    assert!(frame.contains("4.00 KiB/s") && frame.contains("888 B"));
    assert!(!frame.contains("Saved") && !frame.contains("test-q-secret"));
    let config = Store::new(path.clone()).load().unwrap();
    assert_eq!(config.profiles.len(), 1);
    assert_eq!(config.last().unwrap().backend, fake.backend);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    {
        let requests = fake.data.requests.lock().unwrap();
        for endpoint in ["/version", "/configs", "/traffic", "/memory"] {
            assert!(requests
                .iter()
                .any(|(p, h)| p == endpoint && h.as_deref() == Some("Bearer test-q-secret")));
        }
    }
    drop(app);
    let mut restored = Application::new(Store::new(path), Options::default());
    until(&mut restored, |a| a.traffic.state == SourceState::Live).await;
    assert_eq!(restored.target_label, "My core");
    assert!(snapshot(&restored, 120, 36).contains("Connected"));
    assert!(restored.overlay.is_none());
}

#[tokio::test]
async fn authentication_failure_keeps_editable_draft_and_does_not_save() {
    let fake = Fake::start("correct-secret").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut app = Application::new(Store::new(path.clone()), Options::default());
    let mut wrong = fake.backend.clone();
    wrong.secret = "wrong-secret".into();
    fill_form(&mut app, &wrong, "Core");
    press(&mut app, K::Enter);
    until(
        &mut app,
        |a| matches!(&a.overlay,Some(Overlay::Form(f)) if f.error.is_some() && !f.busy),
    )
    .await;
    let frame = snapshot(&app, 80, 24);
    assert!(frame.contains("Authentication failed"));
    assert!(!frame.contains("correct-secret") && !frame.contains("wrong-secret"));
    assert!(!path.exists());
    fill_form(&mut app, &fake.backend, "Core");
    press(&mut app, K::Enter);
    until(&mut app, |a| {
        a.connected && a.traffic.state == SourceState::Live
    })
    .await;
    assert!(path.exists());
}

#[tokio::test]
async fn cli_new_target_never_inherits_secret_or_changes_saved_profile() {
    let old = Fake::start("old-secret").await;
    let new = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let store = Store::new(path.clone());
    let profile = Profile {
        id: "saved".into(),
        label: "Saved".into(),
        backend: old.backend.clone(),
    };
    store
        .save(Change::Upsert {
            original: None,
            updated: (profile.clone()).into(),
            previous_last: None,
        })
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut app = Application::new(
        store,
        Options {
            host: Some(new.backend.host.clone()),
            port: Some(new.backend.port),
            ..Options::default()
        },
    );
    assert!(matches!(&app.overlay,Some(Overlay::Form(f)) if f.temporary && f.fields[4].is_empty()));
    assert!(app.target.is_none());
    press(&mut app, K::Enter);
    until(&mut app, |a| {
        a.connected && a.traffic.state == SourceState::Live
    })
    .await;
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(new
        .data
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(_, auth)| auth.is_none()));
    drop(app);
    let mut same = Application::new(
        Store::new(path),
        Options {
            port: Some(old.backend.port),
            ..Options::default()
        },
    );
    until(&mut same, |a| a.traffic.state == SourceState::Live).await;
    assert!(same.overlay.is_none());
}

#[tokio::test]
async fn individual_stream_failure_preserves_other_stream_and_reconnects() {
    let fake = Fake::start("").await;
    fake.data.memory_status.store(404, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    until(&mut app, |a| {
        a.traffic.state == SourceState::Live && a.memory.state == SourceState::Unsupported
    })
    .await;
    assert!(app.connected);
    assert!(snapshot(&app, 120, 36).contains("Unsupported"));
    *fake.data.initial_traffic.lock().unwrap() =
        r#"{"up":1024,"down":8192,"upTotal":1000,"downTotal":2000}"#.into();
    fake.data.traffic.send(Frame::Close).unwrap();
    until(&mut app, |a| {
        matches!(a.traffic.state, SourceState::Stale(_))
    })
    .await;
    assert!(app.connected);
    assert_eq!(app.traffic.value.unwrap().down, 4096);
    app.tick(tokio::time::Instant::now() + Duration::from_secs(1));
    assert!(app.history.back().unwrap().down.is_none());
    until(&mut app, |a| {
        a.traffic.value.is_some_and(|t| t.down == 8192) && a.traffic.state == SourceState::Live
    })
    .await;
    assert!(snapshot(&app, 120, 36).contains("8.00 KiB/s"));
    app.tick(app.now + Duration::from_secs(1));
    assert_eq!(app.history.back().unwrap().down, Some(8192.0));
    press(&mut app, K::Char('?'));
    press(&mut app, K::Char(','));
    assert!(snapshot(&app, 120, 36).contains("Backends"));
}

#[tokio::test]
async fn backend_metadata_cannot_inject_terminal_control_characters() {
    for field in ["version", "mode"] {
        let fake = Fake::start("").await;
        let value = if field == "version" {
            &fake.data.version_text
        } else {
            &fake.data.mode_text
        };
        *value.lock().unwrap() = "\u{1b}]52;c;sensitive-response\u{7}".into();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut app = Application::new(Store::new(path.clone()), Options::default());
        fill_form(&mut app, &fake.backend, "Core");
        press(&mut app, K::Enter);
        until(
            &mut app,
            |a| matches!(&a.overlay, Some(Overlay::Form(f)) if !f.busy && f.error.is_some()),
        )
        .await;
        let frame = snapshot(&app, 120, 36);
        assert!(frame.contains("Invalid or oversized"));
        assert!(!frame.contains("sensitive-response"));
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn bad_stream_json_is_visible_and_raw_payload_is_not_printed() {
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    until(&mut app, |a| {
        a.traffic.state == SourceState::Live && a.memory.state == SourceState::Live
    })
    .await;
    fake.data
        .traffic
        .send(Frame::Text(
            r#"{"up":"sensitive-response","down":1}"#.into(),
        ))
        .unwrap();
    until(&mut app, |a| {
        matches!(a.traffic.state, SourceState::Stale(_))
    })
    .await;
    let frame = snapshot(&app, 120, 36);
    assert!(frame.contains("Invalid or oversized"));
    assert!(!frame.contains("sensitive-response"));
    assert_eq!(app.memory.state, SourceState::Live);
    assert!(app.connected);
}

#[tokio::test]
async fn full_http_body_has_deadline_and_form_remains_usable() {
    let fake = Fake::start("").await;
    fake.data.stall_version.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut app = Application::new(
        Store::new(dir.path().join("config.json")),
        Options::default(),
    );
    fill_form(&mut app, &fake.backend, "Slow");
    press(&mut app, K::Enter);
    fake.data.requested("/version").await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    until(
        &mut app,
        |a| matches!(&a.overlay,Some(Overlay::Form(f)) if !f.busy && f.error.is_some()),
    )
    .await;
    assert!(snapshot(&app, 80, 24).contains("timed out"));
    press(&mut app, K::Char(','));
    assert!(snapshot(&app, 80, 24).contains("Backends"));
}

#[tokio::test]
async fn changed_target_rejects_old_session_results_and_hidden_inputs() {
    let first = Fake::start("").await;
    let second = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut app = app(&path, &first.backend);
    until(&mut app, |a| {
        a.connected && a.traffic.state == SourceState::Live
    })
    .await;
    let previous = app.session;
    press(&mut app, K::Char(','));
    support::settings_tab(&mut app, 5);
    press(&mut app, K::Char('n'));
    fill_form(&mut app, &second.backend, "Second");
    press(&mut app, K::Tab);
    press(&mut app, K::Enter);
    app.resize(79, 24);
    press(&mut app, K::Char('q'));
    assert!(!app.quit);
    assert!(matches!(&app.overlay, Some(Overlay::Form(f)) if f.editing && f.fields[0] == "Second"));
    press(&mut app, K::Esc);
    app.resize(120, 36);
    press(&mut app, K::BackTab);
    app.resize(79, 24);
    press(&mut app, K::Enter);
    assert!(!path.exists());
    assert!(snapshot(&app, 79, 24).contains("Terminal too small"));
    app.resize(120, 36);
    press(&mut app, K::Enter);
    until(&mut app, |a| {
        a.session != previous && a.connected && a.traffic.state == SourceState::Live
    })
    .await;
    app.backend_event(Event {
        session: previous,
        epoch: u64::MAX,
        kind: Update::Connected(Core {
            version: "wrong-old-core".into(),
            meta: Some(true),
            mode: None,
        }),
    });
    let frame = snapshot(&app, 120, 36);
    assert_eq!(app.target_label, "Second");
    assert!(!frame.contains("wrong-old-core"));
    for key in ['1', '2', '3'] {
        press(&mut app, K::Char(key));
    }
    let frame = snapshot(&app, 80, 24);
    assert!(frame.contains("All panels hidden"));
    assert!(frame.lines().last().unwrap().contains("q quit"));
}

#[tokio::test]
async fn broken_configuration_is_preserved_on_connect() {
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let original = b"{ broken json including a secret }";
    std::fs::write(&path, original).unwrap();
    let mut app = Application::new(Store::new(path.clone()), Options::default());
    fill_form(&mut app, &fake.backend, "Core");
    press(&mut app, K::Enter);
    until(
        &mut app,
        |a| matches!(&a.overlay,Some(Overlay::Form(f)) if f.error.is_some() && !f.busy),
    )
    .await;
    assert!(snapshot(&app, 120, 36).contains("original file preserved"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(app.target.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_and_ws_ignore_proxy_environment() {
    let fake = Fake::start("proxy-test-secret").await;
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let target = fake.backend.clone();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let child = tokio::task::spawn_blocking(move || {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "proxy_child", "--nocapture"])
            .env("CLASH_SHELL_PROXY_CHILD", target.port.to_string())
            .env("CLASH_SHELL_PROXY_CONFIG", path);
        for name in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            command.env(name, format!("http://{address}"));
        }
        command.env("NO_PROXY", "").env("no_proxy", "");
        command.output().unwrap()
    });
    tokio::select! {
        result=child=>{let result=result.unwrap();assert!(result.status.success(),"{}\n{}",String::from_utf8_lossy(&result.stdout),String::from_utf8_lossy(&result.stderr));},
        _=proxy.accept()=>panic!("A control request reached the configured proxy"),
    }
    assert!(fake
        .data
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(p, _)| p == "/traffic"));
    assert!(fake
        .data
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(p, _)| p == "/memory"));
}
#[tokio::test]
async fn proxy_child() {
    let Ok(port) = std::env::var("CLASH_SHELL_PROXY_CHILD") else {
        return;
    };
    let backend = clash_shell::config::Backend {
        port: port.parse().unwrap(),
        secret: "proxy-test-secret".into(),
        ..Default::default()
    };
    let path = std::path::PathBuf::from(std::env::var_os("CLASH_SHELL_PROXY_CONFIG").unwrap());
    let mut application = app(&path, &backend);
    until(&mut application, |a| {
        a.traffic.state == SourceState::Live && a.memory.state == SourceState::Live
    })
    .await;
}

#[tokio::test]
async fn editing_a_pending_connection_cancels_that_attempt() {
    let fake = Fake::start("").await;
    fake.data.stall_version.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut app = Application::new(Store::new(path.clone()), Options::default());
    fill_form(&mut app, &fake.backend, "Slow");
    press(&mut app, K::Enter);
    fake.data.requested("/version").await;
    press(&mut app, K::Tab);
    press(&mut app, K::Enter);
    text(&mut app, " revised");
    press(&mut app, K::Enter);
    assert!(
        matches!(&app.overlay,Some(Overlay::Form(f)) if !f.busy && f.fields[0]=="Slow revised")
    );
    assert!(!path.exists());
    assert!(app.target.is_none());
    // The same form can be submitted after the slow attempt has been cancelled.
    fake.data.stall_version.store(false, Ordering::SeqCst);
    for _ in 0..5 {
        press(&mut app, K::Tab);
    }
    press(&mut app, K::Enter);
    until(&mut app, |a| {
        a.connected && a.traffic.state == SourceState::Live
    })
    .await;
    assert_eq!(
        Store::new(path).load().unwrap().last().unwrap().label,
        "Slow revised"
    );
}
