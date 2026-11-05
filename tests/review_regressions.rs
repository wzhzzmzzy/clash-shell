mod support;
use clash_shell::{
    app::{Application, Options, Overlay, ResultKey, SourceState},
    backend::{
        self,
        routing::{self as api, Catalog},
    },
    config::Store,
    managed::Client,
};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use support::{app, press, snapshot, until, Fake};

fn connection(id: &str) -> Value {
    json!({"id":id,"metadata":{"host":"example.test"},"chains":["same"]})
}
async fn setup() -> (Fake, tempfile::TempDir, Application) {
    let fake = Fake::start("").await;
    {
        let mut r = fake.data.routing.lock().unwrap();
        r.proxies = json!({"same":{"name":"same","type":"Selector","all":["a","b"],"now":"a"},
            "a":{"name":"a","type":"Direct"},"b":{"name":"b","type":"Direct"}});
        r.proxy_providers = json!({"same":{"name":"same","vehicleType":"File","proxies":[]}});
        r.rule_providers = json!({"same":{"name":"same","vehicleType":"File"},
            "second":{"name":"second","vehicleType":"HTTP"},"third":{"name":"third","vehicleType":"HTTP"}});
        r.rules = json!([
            {"index":0,"type":"Domain","payload":"keep-a","proxy":"same","extra":{"disabled":false}},
            {"index":1,"type":"Domain","payload":"hidden","proxy":"same","extra":{"disabled":false}},
            {"index":2,"type":"Domain","payload":"keep-b","proxy":"same","extra":{"disabled":true}},
            {"index":3,"type":"Domain","payload":"keep-c","proxy":"same","extra":{"disabled":false}}
        ]);
    }
    fake.data.set_connections(vec![connection("old")]);
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&dir.path().join("client.json"), &fake.backend);
    until(&mut a, |a| {
        a.connected
            && a.connections.source.state == SourceState::Live
            && a.routing.rule_providers_source.state == SourceState::Live
    })
    .await;
    (fake, dir, a)
}
async fn done(a: &mut Application) {
    until(a, |a| a.routing.busy.is_none()).await;
}

#[tokio::test]
async fn provider_and_group_results_keep_separate_identities() {
    let (fake, _dir, mut a) = setup().await;
    press(&mut a, K::Char('r'));
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    a.config.routing.close_related = false;
    press(&mut a, K::Char('p'));
    a.routing.choose_group("same".into());
    a.routing.member = Some("b".into());
    a.routing.expanded = true;
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    fake.data.routing.lock().unwrap().action_status = 403;
    support::settings_tab(&mut a, 4);
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert_eq!(
        a.routing.results[&ResultKey::RuleProvider("same".into())],
        "Provider updated"
    );
    assert!(a.routing.results[&ResultKey::ProxyProvider("same".into())].contains("403"));
    assert_eq!(
        a.routing.results[&ResultKey::Group("same".into())],
        "Proxy switched"
    );
    press(&mut a, K::Esc);
    press(&mut a, K::Char('r'));
    press(&mut a, K::Char('i'));
    assert!(
        matches!(&a.overlay, Some(Overlay::RoutingDetail(d)) if d.text.contains("Provider updated") && !d.text.contains("403"))
    );
}

#[tokio::test]
async fn visual_provider_selection_expands_shrinks_and_refreshes_only_the_range() {
    let (fake, _dir, mut a) = setup().await;
    press(&mut a, K::Char('r'));
    press(&mut a, K::Char('v'));
    press(&mut a, K::Char('j'));
    press(&mut a, K::Char('j'));
    assert_eq!(a.selected_rules().len(), 3);
    press(&mut a, K::Char('k'));
    assert_eq!(a.selected_rules().len(), 2);
    assert!(snapshot(&a, 120, 36).contains("Select · 2 selected"));
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    let writes = fake.data.routing.lock().unwrap().writes.clone();
    assert_eq!(writes.len(), 2);
    assert!(writes
        .iter()
        .all(|(_, p, _)| p.ends_with("/same") || p.ends_with("/second")));
    assert!(a.routing.selection.is_some());
    assert!(!a.notice.contains("failed") && !a.notice.contains("unknown"));
    press(&mut a, K::Esc);
    assert!(a.routing.selection.is_none() && !a.quit);
    press(&mut a, K::Char('v'));
    press(&mut a, K::Right);
    assert!(a.routing.selection.is_none());
    press(&mut a, K::Char('v'));
    press(&mut a, K::Char('/'));
    assert!(a.routing.selection.is_none());
}

#[tokio::test]
async fn visual_rules_disable_one_batch_preserving_hidden_and_already_disabled_rows() {
    let (fake, _dir, mut a) = setup().await;
    press(&mut a, K::Char('r'));
    a.query.filter = "keep".into();
    press(&mut a, K::Right);
    press(&mut a, K::Char('v'));
    a.key(KeyEvent::new(K::Char('d'), M::CONTROL));
    assert_eq!(a.selected_rules().len(), 3);
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert_eq!(
        fake.data.routing.lock().unwrap().writes,
        vec![(
            "PATCH".into(),
            "/rules/disable".into(),
            json!({"0":true,"3":true})
        )]
    );
    assert_eq!(a.routing.rules[1].disabled(), Some(false));
    assert_eq!(a.routing.rules[2].disabled(), Some(true));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
    press(&mut a, K::Esc);
    assert!(a.routing.selection.is_none() && !a.quit);
    assert_eq!(a.query.filter, "keep");
    press(&mut a, K::Char('v'));
    a.routing.rules[0].payload = "replacement".into();
    press(&mut a, K::Down);
    assert!(a.routing.selection.is_none());
}

#[tokio::test]
async fn changed_rules_reject_a_selected_batch_before_writing() {
    let (fake, _dir, mut a) = setup().await;
    press(&mut a, K::Char('r'));
    press(&mut a, K::Right);
    press(&mut a, K::Char('v'));
    press(&mut a, K::Down);
    fake.data.routing.lock().unwrap().rules[0]["payload"] = json!("replacement");
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert!(fake.data.routing.lock().unwrap().writes.is_empty());
    assert!(a.routing.selection.is_none());
    assert!(a.notice.contains("skipped"));
}

#[tokio::test]
async fn batch_close_reads_three_snapshots_and_never_includes_new_connections() {
    let (fake, _dir, a) = setup().await;
    drop(a);
    fake.data
        .set_connections((0..5).map(|i| connection(&format!("old-{i}"))).collect());
    fake.data.routing.lock().unwrap().new_connection = Some(connection("new"));
    fake.data.requests.lock().unwrap().clear();
    let result = api::select(&fake.backend, "same", Some("b"), true).await;
    assert!(result.contains("5 related closed"), "{result}");
    assert_eq!(
        fake.data
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == "/connections")
            .count(),
        3
    );
    assert_eq!(fake.data.deleted.lock().unwrap().len(), 5);
    assert!(!fake.data.deleted.lock().unwrap().contains(&"new".into()));
    assert_eq!(
        fake.data.snapshot.lock().unwrap()["connections"][0]["id"],
        "new"
    );
}

#[tokio::test]
async fn batch_close_reports_rejected_still_open_and_unknown_without_retry() {
    for code in [403, 200] {
        let (fake, _dir, a) = setup().await;
        drop(a);
        fake.data.close_status.store(code, Ordering::SeqCst);
        let result = api::select(&fake.backend, "same", Some("b"), true).await;
        assert!(result.contains("1 closure failed"), "{result}");
        assert!(!result.contains("unknown"));
        assert_eq!(fake.data.deleted.lock().unwrap().len(), 1);
    }
    let (fake, _dir, a) = setup().await;
    drop(a);
    fake.data.stall_close.store(true, Ordering::SeqCst);
    let backend = fake.backend.clone();
    let action = tokio::spawn(async move { api::select(&backend, "same", Some("b"), true).await });
    fake.data.requested("DELETE /connections/old").await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    let result = action.await.unwrap();
    assert!(result.contains("1 closure unknown"), "{result}");
    assert!(!result.contains("failed"));
    assert_eq!(fake.data.deleted.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn batch_close_preserves_partial_success_and_reports_failed_verification_as_unknown() {
    let (fake, _dir, a) = setup().await;
    drop(a);
    fake.data
        .set_connections(vec![connection("ok"), connection("rejected")]);
    fake.data
        .close_responses
        .lock()
        .unwrap()
        .insert("rejected".into(), 403);
    let result = api::select(&fake.backend, "same", Some("b"), true).await;
    assert!(
        result.contains("1 related closed") && result.contains("1 closure failed"),
        "{result}"
    );
    assert_eq!(fake.data.deleted.lock().unwrap().len(), 2);
    fake.data
        .fail_connections_after_close
        .store(true, Ordering::SeqCst);
    fake.data.close_responses.lock().unwrap().clear();
    let result = api::select(&fake.backend, "same", Some("a"), true).await;
    assert!(result.contains("1 closure unknown"), "{result}");
    assert_eq!(fake.data.deleted.lock().unwrap().len(), 3);
}

#[test]
fn catalog_index_tracks_ambiguity_provider_replacement_and_removal() {
    let mut cat = Catalog::new(
        serde_json::from_value(json!({"global":{"name":"global","type":"Direct"}})).unwrap(),
        serde_json::from_value(json!({"p":{"name":"p","vehicleType":"File","proxies":[{"name":"node","type":"Direct","history":[{"delay":11}]}]}})).unwrap(),
    );
    assert!(cat.resolve("global").unwrap().provider.is_none());
    assert_eq!(
        cat.node(&cat.resolve("node").unwrap()).unwrap().delay(),
        Some(11)
    );
    cat.providers
        .get_mut("p")
        .unwrap()
        .proxies
        .push(cat.proxies["global"].clone());
    cat.reindex();
    assert!(cat.resolve("global").unwrap_err().contains("Ambiguous"));
    cat.providers.get_mut("p").unwrap().proxies.remove(0);
    cat.reindex();
    assert!(cat.resolve("node").is_err());
    cat.providers.clear();
    cat.reindex();
    assert!(cat.resolve("global").is_ok());
}

#[tokio::test]
async fn settings_navigation_clamps_with_or_without_filter_and_blocks_empty_actions() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Application::new(
        Store::new(dir.path().join("client.json")),
        Options::default(),
    );
    for filter in ["", "o"] {
        support::settings_tab(&mut a, 7);
        a.query.filter = filter.into();
        for key in [K::Down, K::Tab, K::Char('j'), K::End] {
            press(&mut a, key);
        }
        assert!(matches!(&a.overlay, Some(Overlay::Palette(f)) if f.index == 1));
        for key in [K::Up, K::BackTab, K::Char('k'), K::Home] {
            press(&mut a, key);
        }
        assert!(matches!(&a.overlay, Some(Overlay::Palette(f)) if f.index == 0));
        a.key(KeyEvent::new(K::Char('d'), M::CONTROL));
        assert!(matches!(&a.overlay, Some(Overlay::Palette(f)) if f.index == 1));
    }
    a.query.filter = "no matches".into();
    press(&mut a, K::Enter);
    assert!(matches!(&a.overlay, Some(Overlay::Palette(f)) if !f.busy));
    assert!(!dir.path().join("client.json").exists());
}

#[tokio::test]
async fn traffic_count_uses_current_unfiltered_connections_and_hides_stale_values() {
    let (fake, _dir, mut a) = setup().await;
    press(&mut a, K::Char('c'));
    press(&mut a, K::Char('u'));
    a.query.filter = "no matches".into();
    fake.data
        .set_connections(vec![connection("one"), connection("two")]);
    until(&mut a, |a| a.connections.live.len() == 2).await;
    let frame = snapshot(&a, 120, 36);
    assert!(frame.contains("Traffic · last 120s · 2 active"), "{frame}");
    assert!(!frame.contains("Live"));
    a.connections.source.state = SourceState::Stale("disconnected".into());
    assert!(snapshot(&a, 120, 36).contains("Traffic · last 120s · — active"));
}

#[tokio::test]
async fn managed_controller_loss_never_falls_back_to_patch_and_reconnect_restores_saving() {
    let (fake, dir, mut a) = setup().await;
    let available = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let backend = fake.backend.clone();
    let router = axum::Router::new().route("/command", axum::routing::post({
        let (available, writes) = (available.clone(), writes.clone());
        move |axum::Json(command): axum::Json<Value>| {
            let (available, writes, backend) = (available.clone(), writes.clone(), backend.clone());
            async move {
                if !available.load(Ordering::SeqCst) { return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE); }
                if command["action"] == "setting" { writes.lock().unwrap().push(command); }
                Ok(axum::Json(json!({"status":{"binary":"mihomo","profiles":[],"current":null,"backend":backend,"message":"Saved","autostart":null,"autostart_error":null},"error":null})))
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    std::fs::write(
        dir.path().join("controller.json"),
        json!({"port":port,"token":uuid::Uuid::new_v4().to_string()}).to_string(),
    )
    .unwrap();
    a.managed.active = true;
    a.managed.target = true;
    a.managed.root = dir.path().to_owned();
    a.managed.client = Some(Client::existing(dir.path()).unwrap());
    support::settings_tab(&mut a, 5);
    until(&mut a, |a| !a.managed.busy).await;
    assert!(a.managed.target && a.managed.client.is_none());
    support::settings_tab(&mut a, 0);
    until(&mut a, |a| !a.runtime.busy).await;
    for key in [K::Enter, K::Right, K::Enter] {
        press(&mut a, key);
    }
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
    assert!(a.runtime.status.contains("reconnect"));
    available.store(true, Ordering::SeqCst);
    support::settings_tab(&mut a, 5);
    until(&mut a, |a| !a.managed.busy).await;
    assert!(a.managed.client.is_some());
    support::settings_tab(&mut a, 0);
    until(&mut a, |a| !a.runtime.busy).await;
    for key in [K::Enter, K::Right, K::Enter] {
        press(&mut a, key);
    }
    until(&mut a, |a| !a.runtime.busy).await;
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn external_without_saved_backend_marks_all_old_sources_stale_and_rejects_late_events() {
    let (_fake, _dir, mut a) = setup().await;
    let old_session = a.session;
    a.managed.active = true;
    a.managed.target = true;
    a.overlay = Some(Overlay::Backend(Default::default()));
    press(&mut a, K::Enter);
    assert!(!a.connected && a.target.is_none());
    assert!(matches!(a.connections.source.state, SourceState::Stale(_)));
    assert!(matches!(a.routing.proxies.state, SourceState::Stale(_)));
    assert!(matches!(
        a.routing.rules_source.state,
        SourceState::Stale(_)
    ));
    assert!(a.session > old_session);
    a.backend_event(backend::Event {
        session: old_session,
        epoch: a.epoch,
        kind: backend::Update::Connected(backend::Core {
            version: "late".into(),
            meta: Some(true),
            mode: None,
        }),
    });
    assert!(!a.connected);
}

#[tokio::test]
async fn stopping_managed_core_clears_pending_work_and_restarting_binds_a_new_session() {
    let (fake, dir, mut a) = setup().await;
    let running = Arc::new(AtomicBool::new(true));
    let backend = fake.backend.clone();
    let router = axum::Router::new().route("/command", axum::routing::post({
        let running = running.clone();
        move |axum::Json(command): axum::Json<Value>| {
            let (running, backend) = (running.clone(), backend.clone());
            async move {
                match command["action"].as_str() {
                    Some("stop") => running.store(false, Ordering::SeqCst),
                    Some("start") => running.store(true, Ordering::SeqCst),
                    _ => {},
                }
                axum::Json(json!({"status":{"binary":"mihomo","profiles":[],"current":null,
                    "backend":running.load(Ordering::SeqCst).then_some(backend),"message":"Ready"},"error":null}))
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    std::fs::write(
        dir.path().join("controller.json"),
        json!({"port":port,"token":uuid::Uuid::new_v4().to_string()}).to_string(),
    )
    .unwrap();
    a.managed.active = true;
    a.managed.target = true;
    a.managed.root = dir.path().to_owned();
    a.managed.client = Some(Client::existing(dir.path()).unwrap());
    // Exercise cancellation of a pending group test and routing read during stop.
    press(&mut a, K::Char('e'));
    let old_session = a.session;
    support::settings_tab(&mut a, 5);
    until(&mut a, |a| !a.managed.busy).await;
    for _ in 0..3 {
        press(&mut a, K::Down);
    }
    for key in [K::Enter, K::Left, K::Enter] {
        press(&mut a, key);
    }
    until(&mut a, |a| !a.managed.busy).await;
    assert!(!a.connected && a.target.is_none() && !a.managed.target);
    assert!(a.routing.testing.is_empty() && a.routing.busy.is_none());
    assert!(matches!(a.connections.source.state, SourceState::Stale(_)));
    assert!(matches!(a.routing.proxies.state, SourceState::Stale(_)));
    assert!(matches!(a.logs.source.state, SourceState::Stale(_)));
    assert!(a.session > old_session);
    press(&mut a, K::Up);
    press(&mut a, K::Enter);
    until(&mut a, |a| {
        !a.managed.busy && a.connected && a.routing.proxies.state == SourceState::Live
    })
    .await;
    assert!(a.managed.target);
    assert!(!snapshot(&a, 120, 36).contains("Live"));
    server.abort();
}
