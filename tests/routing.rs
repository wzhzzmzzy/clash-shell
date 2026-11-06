mod support;
use clash_shell::{
    app::{Application, Overlay, SourceState},
    backend::routing::{self as api, MemberSource},
    config::{Change, RoutingPreferences, Store},
};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use support::{app, press, snapshot, until, Fake};
use tokio::time::{Duration, Instant};

fn node(name: &str, kind: &str) -> Value {
    json!({"name":name,"type":kind,"history":[]})
}
fn connection(id: &str, group: &str) -> Value {
    json!({"id":id,"metadata":{"host":"test"},"upload":0,"download":0,"chains":["DIRECT",group]})
}
async fn setup() -> (Fake, tempfile::TempDir, Application) {
    let fake = Fake::start("private-secret").await;
    {
        let mut r = fake.data.routing.lock().unwrap();
        r.proxies = json!({
            "main": {"name":"main","type":"Selector","all":["DIRECT","auto","REJECT","cycle"],"now":"DIRECT"},
            "auto": {"name":"auto","type":"URLTest","all":["DIRECT","REJECT"],"now":"DIRECT","fixed":""},
            "cycle":{"name":"cycle","type":"Selector","all":["main"],"now":"main"},
            "balance":{"name":"balance","type":"LoadBalance","all":["DIRECT"],"now":"DIRECT"},
            "test / 中文":{"name":"test / 中文","type":"Selector","all":["DIRECT","sub / 中文","bad","duplicate"],"now":"DIRECT"},
            "DIRECT":node("DIRECT","Direct"),"REJECT":node("REJECT","Reject"),"bad":node("bad","Socks5")
        });
        r.proxy_providers = json!({
            "subscription / 中文":{"name":"subscription / 中文","vehicleType":"File","proxies":[node("sub / 中文","Direct"),node("duplicate","Direct")]},
            "inline":{"name":"inline","vehicleType":"Inline","proxies":[node("duplicate","Direct")]},
            "default":{"name":"default","vehicleType":"Compatible","proxies":[node("DIRECT","Direct")]}
        });
        r.rules = json!([{"index":0,"type":"DomainSuffix","payload":"example.test","proxy":"main","extra":{"disabled":false,"hitCount":1}},
            {"index":1,"type":"Match","payload":"","proxy":"DIRECT","extra":{"disabled":false,"hitCount":0}}]);
        r.rule_providers = json!({"file / 中文":{"name":"file / 中文","vehicleType":"File","ruleCount":3,"updatedAt":"2026-11-05T12:00:00+08:00"},"inline":{"name":"inline","vehicleType":"Inline","ruleCount":1}});
    }
    let dir = tempfile::tempdir().unwrap();
    let mut application = app(&dir.path().join("client.json"), &fake.backend);
    until(&mut application, |a| {
        a.connected
            && a.routing.proxies.state == SourceState::Live
            && a.routing.rules_source.state == SourceState::Live
    })
    .await;
    (fake, dir, application)
}
async fn done(a: &mut Application) {
    until(a, |a| a.routing.busy.is_none()).await;
}
fn choose(a: &mut Application, group: &str, member: &str) {
    a.routing.choose_group(group.into());
    a.routing.expanded = true;
    a.routing.member = Some(member.into());
}

#[tokio::test]
async fn space_selects_subgroups_without_navigation_and_preserves_context() {
    let (fake, _dir, mut a) = setup().await;
    a.routing.choose_group("main".into());
    press(&mut a, K::Char(' '));
    press(&mut a, K::Right);
    press(&mut a, K::Enter);
    assert!(fake.data.routing.lock().unwrap().writes.is_empty());
    assert_eq!(a.routing.member.as_deref(), Some("auto"));
    press(&mut a, K::Char(' '));
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
    assert_eq!(a.routing.group.as_deref(), Some("main"));
    assert_eq!(a.routing.member.as_deref(), Some("auto"));
    assert_eq!(a.routing.group().unwrap().now.as_deref(), Some("auto"));
    assert_eq!(a.routing.catalog.proxies["auto"].fixed.as_deref(), Some(""));
    assert!(a.routing.expanded);
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert!(a.notice.contains("Already selected"));
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
    let frame = snapshot(&a, 120, 36);
    assert!(frame.contains("GROUP"));
    assert!(frame.contains("␣ select"));
    assert!(!frame.contains("select/open"));
    assert!(!frame.contains("not available"));
    press(&mut a, K::Esc);
    assert!(!a.routing.expanded);
    assert_eq!(a.routing.group.as_deref(), Some("main"));
    assert_eq!(a.routing.member.as_deref(), Some("auto"));
}
#[tokio::test]
async fn automatic_pin_uses_fixed_and_closes_only_preexisting_chain_ids() {
    let (fake, _dir, mut a) = setup().await;
    fake.data
        .set_connections(vec![connection("old", "auto"), connection("other", "main")]);
    fake.data.routing.lock().unwrap().new_connection = Some(connection("new", "auto"));
    choose(&mut a, "auto", "DIRECT");
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert_eq!(a.routing.group().unwrap().fixed.as_deref(), Some("DIRECT"));
    assert_eq!(*fake.data.deleted.lock().unwrap(), ["old"]);
    press(&mut a, K::Char('a'));
    done(&mut a).await;
    assert_eq!(a.routing.group().unwrap().fixed.as_deref(), Some(""));
    let writes = fake.data.routing.lock().unwrap().writes.len();
    let closes = fake.data.deleted.lock().unwrap().len();
    press(&mut a, K::Char('a'));
    done(&mut a).await;
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), writes);
    assert_eq!(fake.data.deleted.lock().unwrap().len(), closes);
    choose(&mut a, "balance", "DIRECT");
    press(&mut a, K::Char(' '));
    assert!(a.notice.contains("does not support"));
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), writes);
}
#[tokio::test]
async fn lost_readback_never_triggers_delayed_related_closure() {
    let (fake, _dir, mut a) = setup().await;
    fake.data.set_connections(vec![connection("old", "main")]);
    fake.data.routing.lock().unwrap().fail_sync = true;
    choose(&mut a, "main", "REJECT");
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert!(a.notice.contains("acknowledged; state sync failed"));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    fake.data.routing.lock().unwrap().reads.clear();
    a.tick(Instant::now() + Duration::from_secs(10));
    // Fresh success is only a sync, never authority to replay closure.
    for _ in 0..20 {
        tokio::select! {_=a.next_update()=>{},_=tokio::time::sleep(Duration::from_millis(5))=>{}}
    }
    assert!(fake.data.deleted.lock().unwrap().is_empty());
}
#[tokio::test]
async fn rule_target_is_fixed_and_statistics_do_not_invalidate_structure() {
    let (fake, _dir, mut a) = setup().await;
    press(&mut a, K::Char('r'));
    press(&mut a, K::Right);
    fake.data.routing.lock().unwrap().rules[0]["extra"]["hitCount"] = json!(900);
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert_eq!(a.routing.rules[0].disabled(), Some(true));
    assert!(a.notice.contains("no unique association"));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    // User sees disabled=true and asks to enable; another client has already enabled it.
    fake.data.routing.lock().unwrap().rules[0]["extra"]["disabled"] = json!(false);
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert_eq!(a.routing.rules[0].disabled(), Some(false));
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
    fake.data.routing.lock().unwrap().rules[0]["payload"] = json!("changed.test");
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert!(a.notice.contains("Rule changed; select again"));
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
    press(&mut a, K::Char('i'));
    let frame = snapshot(&a, 120, 36);
    assert!(frame.contains("match evaluations"));
}
#[tokio::test]
async fn testing_uses_encoded_source_routes_and_keeps_partial_results_without_writes() {
    let (fake, _dir, mut a) = setup().await;
    a.routing.choose_group("test / 中文".into());
    press(&mut a, K::Char('e'));
    press(&mut a, K::Char('e'));
    press(&mut a, K::Char('r'));
    assert_eq!(a.right_tab, clash_shell::app::Tab::Rules);
    until(&mut a, |a| a.routing.testing.is_empty()).await;
    assert_eq!(
        a.routing.delays.get(&MemberSource {
            provider: None,
            name: "DIRECT".into()
        }),
        Some(&Ok(37))
    );
    assert!(a
        .routing
        .delays
        .get(&MemberSource {
            provider: None,
            name: "bad".into()
        })
        .unwrap()
        .is_err());
    let r = fake.data.routing.lock().unwrap();
    assert!(r.writes.is_empty());
    assert_eq!(r.delays.len(), 3);
    assert!(r
        .delays
        .iter()
        .any(|(p, _)| p.contains("subscription%20%2F%20")
            && p.contains("/sub%20%2F%20")
            && p.ends_with("/healthcheck")));
    assert!(r
        .delays
        .iter()
        .all(|(_, q)| q["timeout"] == "2000" && q["url"].contains("generate_204")));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
}
#[tokio::test]
async fn large_provider_catalog_loads_and_tests_members() {
    let (fake, dir, a) = setup().await;
    drop(a);
    {
        let mut r = fake.data.routing.lock().unwrap();
        let history = vec![json!({"time":"2026-11-06T12:00:00+08:00","delay":37}); 10];
        let nodes: Vec<_> = (0..2400)
            .map(|i| json!({"name":format!("cached-{i}"),"type":"Direct","history":history}))
            .collect();
        r.proxy_providers["default"]["proxies"] = json!(nodes);
        let bytes = serde_json::to_vec(&json!({"providers":r.proxy_providers}))
            .unwrap()
            .len();
        assert!(bytes > 1024 * 1024 && bytes < 2 * 1024 * 1024);
    }
    let mut a = app(&dir.path().join("client.json"), &fake.backend);
    until(&mut a, |a| {
        a.connected && a.routing.proxies.state == SourceState::Live
    })
    .await;
    a.routing.choose_group("test / 中文".into());
    press(&mut a, K::Char('e'));
    assert!(
        !a.routing.testing.is_empty(),
        "{}; proxies={:?}; providers={:?}",
        a.notice,
        a.routing.proxies.state,
        a.routing.proxy_providers.state
    );
    until(&mut a, |a| a.routing.testing.is_empty()).await;
    assert_eq!(a.routing.proxy_providers.state, SourceState::Live);
    assert_eq!(
        a.routing.delays.get(&MemberSource {
            provider: Some("subscription / 中文".into()),
            name: "sub / 中文".into(),
        }),
        Some(&Ok(37))
    );
    let r = fake.data.routing.lock().unwrap();
    assert_eq!(r.delays.len(), 3);
    assert!(r.writes.is_empty());
}

#[tokio::test]
async fn oversized_chunked_provider_response_is_rejected() {
    use axum::{
        body::{Body, Bytes},
        response::Response,
        routing::get,
        Router,
    };
    use std::convert::Infallible;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = Router::new().route(
        "/providers/proxies",
        get(|| async {
            // Valid JSON, streamed without Content-Length; removing the cap would accept it.
            let chunks = std::iter::once(Bytes::from_static(b"{\"providers\":{},\"padding\":\""))
                .chain(std::iter::repeat_n(Bytes::from(vec![b'x'; 64 * 1024]), 256))
                .chain(std::iter::once(Bytes::from_static(b"\"}")))
                .map(Ok::<_, Infallible>);
            Response::new(Body::from_stream(futures_util::stream::iter(chunks)))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let result = api::snapshot(&clash_shell::config::Backend {
        port,
        ..Default::default()
    })
    .await;
    server.abort();
    assert_eq!(
        result.proxy_providers.unwrap_err(),
        clash_shell::backend::Failure::InvalidData
    );
}

#[tokio::test]
async fn providers_handle_inline_bulk_partial_failure_and_details() {
    let (fake, _dir, mut a) = setup().await;
    support::settings_tab(&mut a, 4);
    assert!(matches!(a.overlay, Some(Overlay::ProxyProviders)));
    a.routing.proxy_provider = Some("inline".into());
    press(&mut a, K::Char(' '));
    assert!(a.notice.contains("Inline"));
    assert!(fake.data.routing.lock().unwrap().writes.is_empty());
    press(&mut a, K::Char('U'));
    done(&mut a).await;
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
    assert_eq!(a.routing.results.len(), 2);
    a.routing.proxy_provider = Some("subscription / 中文".into());
    press(&mut a, K::Char('e'));
    done(&mut a).await;
    let frame = snapshot(&a, 120, 36);
    assert!(frame.contains("Quota —"));
    press(&mut a, K::Char('i'));
    assert!(snapshot(&a, 120, 36).contains("health check complete"));
    press(&mut a, K::Esc);
    assert!(matches!(a.overlay, Some(Overlay::ProxyProviders)));
    press(&mut a, K::Esc);
    press(&mut a, K::Esc);
    press(&mut a, K::Char('r'));
    press(&mut a, K::Left);
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert!(fake
        .data
        .routing
        .lock()
        .unwrap()
        .writes
        .iter()
        .any(|(_, p, _)| p.starts_with("/providers/rules/file%20%2F%20")));
}
#[tokio::test]
async fn routing_preferences_autosave_and_merge_independent_fields() {
    let (_fake, dir, mut a) = setup().await;
    press(&mut a, K::Char(','));
    support::settings_tab(&mut a, 2);
    press(&mut a, K::Down);
    press(&mut a, K::Enter);
    a.key(KeyEvent::new(K::Char('u'), KeyModifiers::CONTROL));
    support::text(&mut a, "1200");
    press(&mut a, K::Enter);
    until(&mut a, |a| a.config.routing.timeout_ms == 1200).await;
    assert_eq!(
        Store::new(dir.path().join("client.json"))
            .load()
            .unwrap()
            .routing
            .timeout_ms,
        1200
    );
    press(&mut a, K::Down);
    press(&mut a, K::Enter);
    until(&mut a, |a| !a.config.routing.close_related).await;
    let store = Store::new(dir.path().join("merge.json"));
    let base = RoutingPreferences::default();
    let mut one = base.clone();
    one.timeout_ms = 1000;
    store
        .save(Change::Routing {
            original: base.clone(),
            updated: one,
        })
        .unwrap();
    let mut two = base.clone();
    two.close_related = false;
    let saved = store
        .save(Change::Routing {
            original: base.clone(),
            updated: two,
        })
        .unwrap();
    assert_eq!(saved.routing.timeout_ms, 1000);
    assert!(!saved.routing.close_related);
    let mut conflict = base.clone();
    conflict.timeout_ms = 1500;
    assert!(store
        .save(Change::Routing {
            original: base,
            updated: conflict
        })
        .is_err());
}
#[tokio::test]
async fn unrelated_log_failure_does_not_block_proxy_writes_and_partial_close_is_reported() {
    let (fake, _dir, mut a) = setup().await;
    fake.data.logs_status.store(403, Ordering::SeqCst);
    fake.data.close_status.store(403, Ordering::SeqCst);
    fake.data.set_connections(vec![connection("old", "main")]);
    choose(&mut a, "main", "REJECT");
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert!(a.notice.contains("Proxy switched"));
    assert!(a.notice.contains("partial"));
}
#[tokio::test]
async fn uncertain_write_expires_and_does_not_retry_or_close() {
    let (fake, _dir, mut a) = setup().await;
    fake.data.set_connections(vec![connection("old", "main")]);
    fake.data.routing.lock().unwrap().stall_action = true;
    choose(&mut a, "main", "REJECT");
    press(&mut a, K::Char(' '));
    fake.data.requested("PUT /proxies/main").await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert!(a.notice.contains("Outcome unknown") || a.notice.contains("interrupted"));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
}
#[tokio::test]
async fn old_or_ambiguous_sources_are_not_guessed() {
    let (fake, _dir, a) = setup().await;
    let cat = a.routing.catalog.clone();
    assert!(cat.resolve("duplicate").unwrap_err().contains("Ambiguous"));
    assert!(cat.resolve("DIRECT").is_ok());
    fake.data.routing.lock().unwrap().proxy_providers["subscription / 中文"]["proxies"] = json!([]);
    let result = api::prepare_test(&fake.backend, &a.routing.catalog).await;
    assert!(result.unwrap_err().contains("Source changed"));
    assert!(fake.data.routing.lock().unwrap().delays.is_empty());
}

#[tokio::test]
async fn switching_backend_cancels_old_action_and_does_not_close_old_connections() {
    let (fake, dir, mut a) = setup().await;
    fake.data.set_connections(vec![connection("old", "main")]);
    fake.data.routing.lock().unwrap().stall_action = true;
    choose(&mut a, "main", "REJECT");
    press(&mut a, K::Char(' '));
    fake.data.requested("PUT /proxies/main").await;
    let other = Fake::start("another-secret").await;
    let store = Store::new(dir.path().join("client.json"));
    store
        .save(Change::Upsert {
            original: None,
            updated: Box::new(clash_shell::config::Profile {
                id: "other".into(),
                label: "Other".into(),
                backend: other.backend.clone(),
            }),
            previous_last: None,
        })
        .unwrap();
    press(&mut a, K::Char(','));
    support::settings_tab(&mut a, 5);
    press(&mut a, K::Down);
    press(&mut a, K::Down);
    press(&mut a, K::Enter);
    until(&mut a, |a| {
        a.connected
            && a.target.as_ref() == Some(&other.backend)
            && a.routing.proxies.state == SourceState::Live
    })
    .await;
    assert!(a.routing.busy.is_none());
    assert!(a.routing.catalog.proxies.is_empty());
    assert!(a.notice.contains("Previous backend action"));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    assert!(other.data.routing.lock().unwrap().writes.is_empty());
}
#[tokio::test]
async fn grid_visual_directions_mouse_and_small_terminal_preserve_context() {
    use clash_shell::app::Hit;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let (_fake, _dir, mut a) = setup().await;
    for size in [(120, 36), (80, 24), (160, 48)] {
        a.resize(size.0, size.1);
        a.routing.expanded = false;
        a.routing.choose_group("auto".into());
        let before = a.routing.group.clone();
        press(&mut a, K::Left);
        assert_eq!(a.routing.group, before);
        let cols = a.routing_columns(false);
        press(&mut a, K::Down);
        assert_eq!(a.routing.group_index(), cols);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(size.0, size.1)).unwrap();
        let mut hits = vec![];
        terminal
            .draw(|f| hits = clash_shell::ui::draw(f, &a))
            .unwrap();
        let (rect, hit) = hits
            .iter()
            .find(|(_, h)| matches!(h, Hit::ProxyGroup(_)))
            .unwrap();
        let Hit::ProxyGroup(name) = hit else {
            unreachable!()
        };
        let expected = name.clone();
        a.mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x + 1,
                row: rect.y + 1,
                modifiers: KeyModifiers::NONE,
            },
            &hits,
        );
        assert_eq!(a.routing.group.as_ref(), Some(&expected));
        press(&mut a, K::Char(' '));
        assert!(a.routing.expanded);
        assert!(snapshot(&a, size.0, size.1).contains("Esc back"));
    }
    a.resize(79, 24);
    let before = a.routing.group.clone();
    press(&mut a, K::Down);
    press(&mut a, K::Char(' '));
    assert_eq!(a.routing.group, before);
    assert!(snapshot(&a, 79, 24).contains("Terminal too small"));
}
#[tokio::test]
async fn missing_fixed_is_unknown_and_rejected_write_does_not_close() {
    let (fake, _dir, mut a) = setup().await;
    fake.data.routing.lock().unwrap().proxies["auto"]
        .as_object_mut()
        .unwrap()
        .remove("fixed");
    a.routing.catalog.proxies.get_mut("auto").unwrap().fixed = None;
    choose(&mut a, "auto", "DIRECT");
    assert!(snapshot(&a, 120, 36).contains("Pin unknown"));
    fake.data.routing.lock().unwrap().action_status = 403;
    fake.data.set_connections(vec![connection("old", "auto")]);
    press(&mut a, K::Char(' '));
    done(&mut a).await;
    assert!(a.notice.contains("Permission denied"));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
}

#[tokio::test]
async fn config_order_overrides_map_order_and_custom_global_order() {
    let (_fake, _dir, mut a) = setup().await;
    let expected = ["test / 中文", "main", "balance", "cycle", "auto"];
    a.routing
        .catalog
        .providers
        .get_mut("default")
        .unwrap()
        .proxies = expected
        .iter()
        .map(|name| a.routing.catalog.proxies[*name].clone())
        .collect();
    assert_eq!(
        a.routing
            .catalog
            .groups()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    let mut global = a.routing.catalog.proxies["main"].clone();
    global.name = "GLOBAL".into();
    global.all = Some(vec!["auto".into(), "main".into()]);
    a.routing.catalog.proxies.insert("GLOBAL".into(), global);
    let groups: Vec<_> = a
        .routing
        .catalog
        .groups()
        .iter()
        .map(|p| p.name.clone())
        .collect();
    assert_eq!(&groups[..5], expected);
    assert_eq!(groups.last().unwrap(), "GLOBAL");
    a.routing.catalog.providers.remove("default");
    let groups: Vec<_> = a
        .routing
        .catalog
        .groups()
        .iter()
        .map(|p| p.name.clone())
        .collect();
    assert_eq!(&groups[..2], ["auto", "main"]);
}

#[tokio::test]
async fn settings_cjk_and_escape_follow_visible_context() {
    use clash_shell::app::{Hit, Tab};
    let (_fake, _dir, mut a) = setup().await;
    let visible = a.visible;
    for c in ['1', '2', '3'] {
        press(&mut a, K::Char(c));
    }
    assert_eq!(a.visible, [false; 3]);
    for c in ['1', '2', '3'] {
        press(&mut a, K::Char(c));
    }
    assert_eq!(a.visible, visible);
    press(&mut a, K::Char('p'));
    press(&mut a, K::Char('，'));
    assert!(matches!(a.overlay, Some(Overlay::Runtime(_))));
    support::settings_tab(&mut a, 5);
    assert!(matches!(a.overlay, Some(Overlay::Backend(_))));
    press(&mut a, K::Char('n'));
    press(&mut a, K::Tab);
    press(&mut a, K::Enter);
    support::text(&mut a, "，。【】ｑ");
    assert!(matches!(&a.overlay,Some(Overlay::Form(f)) if f.fields[0].ends_with("，。【】ｑ")));
    assert!(!a.quit);
    press(&mut a, K::Esc);
    press(&mut a, K::Esc);
    press(&mut a, K::Char('?'));
    assert!(matches!(a.overlay, Some(Overlay::Help)));
    press(&mut a, K::Esc);
    press(&mut a, K::Char('【'));
    assert_eq!(a.focus, 2);
    press(&mut a, K::Char('】'));
    assert_eq!(a.focus, 3);
    a.routing.choose_group("main".into());
    press(&mut a, K::Char('　'));
    assert!(a.routing.expanded);
    press(&mut a, K::Char('c'));
    assert_eq!(a.left_tab, Tab::Connections);
    press(&mut a, K::Esc);
    assert!(!a.routing.expanded);
    assert!(!a.quit);
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36)).unwrap();
    let mut hits = vec![];
    t.draw(|f| hits = clash_shell::ui::draw(f, &a)).unwrap();
    let (rect, _) = hits.iter().find(|(_, h)| *h == Hit::Toggle(0)).unwrap();
    a.mouse(
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &hits,
    );
    assert!(!a.visible[0]);
    press(&mut a, K::Char('，'));
    press(&mut a, K::Esc);
    assert!(!a.quit);
    press(&mut a, K::Esc);
    assert!(a.quit);
}

#[tokio::test]
async fn footer_panel_hints_and_rule_status_styles_fit_the_terminal() {
    use ratatui::{
        backend::TestBackend,
        style::{Color, Modifier},
        Terminal,
    };
    let (_fake, _dir, mut a) = setup().await;
    until(&mut a, |a| {
        a.memory.state == SourceState::Live && a.traffic.state == SourceState::Live
    })
    .await;
    a.routing.rules_column = 1;
    a.routing.rules[1].extra = Some(json!({"disabled":true}));
    a.history.clear();
    for i in 0..120 {
        let phase = i as f64 / 12.0;
        a.history.push_back(clash_shell::app::Sample {
            at: a.now - Duration::from_secs(119 - i),
            memory: Some((24.0 + phase.sin() * 6.0) * 1024.0 * 1024.0),
            down: Some(2048.0 + phase.sin().abs() * 4096.0),
            up: Some(512.0 + phase.cos().abs() * 2048.0),
        });
    }

    press(&mut a, K::Char('r'));
    for (w, h) in [(80, 24), (120, 36), (160, 48)] {
        a.resize(w, h);
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            clash_shell::ui::draw(f, &a);
        })
        .unwrap();
        let buf = t.backend().buffer();
        let lines: Vec<String> = (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert!(lines[0].contains("1 Overview"));
        assert!(lines.iter().any(|line| line.contains("info ── pause")));
        assert!(!lines[1].contains("Live"));
        assert!(lines[h as usize - 1].trim_end().ends_with("● Connected"));
        assert!(
            lines[h as usize - 1].contains("settings") && !lines[h as usize - 1].contains("detail")
        );
        assert!(lines.iter().any(|l| l.contains("Status")));
        assert!(lines.iter().any(|l| l.contains("␣ toggle")));
        for (needle, color) in [
            ("ON", Color::Rgb(166, 227, 161)),
            ("OFF", Color::Rgb(243, 139, 168)),
        ] {
            let (y, line) = lines
                .iter()
                .enumerate()
                .find(|(_, l)| l.contains(needle))
                .unwrap();
            let col = line[..line.find(needle).unwrap()].chars().count() as u16;
            assert_eq!(buf[(col, y as u16)].fg, color);
            assert!(buf[(col, y as u16)].modifier.contains(Modifier::BOLD));
        }
        let keycell = buf[(
            lines[h as usize - 1]
                .chars()
                .position(|c| c == '?')
                .unwrap() as u16,
            h - 1,
        )]
            .clone();
        assert_eq!(keycell.fg, Color::Rgb(250, 179, 135));
        assert!(keycell.modifier.contains(Modifier::BOLD));
        if std::env::var_os("CLASH_SHELL_UI_PREVIEW").is_some() {
            std::fs::write(
                format!("/private/tmp/clash-shell-feedback-{w}.txt"),
                lines.join("\n"),
            )
            .unwrap();
            let cells:Vec<_>=(0..h).flat_map(|y|(0..w).map(move|x|{let c=&buf[(x,y)];json!({"x":x,"y":y,"s":c.symbol(),"fg":format!("{:?}",c.fg),"bg":format!("{:?}",c.bg),"bold":c.modifier.contains(Modifier::BOLD)})})).collect();
            std::fs::write(
                format!("/private/tmp/clash-shell-feedback-{w}.json"),
                serde_json::to_vec(&json!({"width":w,"height":h,"cells":cells})).unwrap(),
            )
            .unwrap();
        }
    }
}

#[tokio::test]
async fn batch_test_fetches_catalog_once_instead_of_per_node() {
    let (fake, _dir, mut a) = setup().await;
    {
        let mut r = fake.data.routing.lock().unwrap();
        let names: Vec<_> = (0..25).map(|i| format!("node{i}")).collect();
        for n in &names {
            r.proxies[n] = node(n, "Direct");
            a.routing.catalog.proxies.insert(
                n.clone(),
                serde_json::from_value(node(n, "Direct")).unwrap(),
            );
        }
        r.proxies["main"]["all"] = json!(names);
        a.routing.catalog.proxies.get_mut("main").unwrap().all = Some(names);
    }
    fake.data.requests.lock().unwrap().clear();
    a.routing.choose_group("main".into());
    let start = std::time::Instant::now();
    press(&mut a, K::Char('e'));
    until(&mut a, |a| a.routing.testing.is_empty()).await;
    let requests = fake.data.requests.lock().unwrap();
    let catalog_reads = requests
        .iter()
        .filter(|(p, _)| p == "GET /proxies" || p == "GET /providers/proxies")
        .count();
    assert!((2..=4).contains(&catalog_reads),"{catalog_reads} catalog reads for 25 nodes; only batch preflight and final sync are allowed");
    assert_eq!(fake.data.routing.lock().unwrap().delays.len(), 25);
    println!(
        "25-node batch: {catalog_reads} catalog requests; elapsed {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn focus_controls_selection_background_and_proxy_title_emphasis() {
    use clash_shell::app::Hit;
    use ratatui::{
        backend::TestBackend,
        style::{Color, Modifier},
        Terminal,
    };
    let (fake, _dir, mut a) = setup().await;
    fake.data
        .set_connections(vec![connection("selected-connection", "main")]);
    until(&mut a, |a| !a.connections.live.is_empty()).await;
    let mut t = Terminal::new(TestBackend::new(120, 36)).unwrap();
    for focus in [2, 3] {
        a.focus = focus;
        let mut hits = vec![];
        t.draw(|f| hits = clash_shell::ui::draw(f, &a)).unwrap();
        let (rect, _) = hits
            .iter()
            .find(|(_, h)| matches!(h, Hit::ConnectionRow(_)))
            .unwrap();
        assert_eq!(
            t.backend().buffer()[(rect.x, rect.y)].bg,
            if focus == 2 {
                Color::Rgb(203, 166, 247)
            } else {
                Color::Rgb(30, 30, 46)
            }
        );
    }
    a.routing.choose_group("main".into());
    let mut hits = vec![];
    t.draw(|f| hits = clash_shell::ui::draw(f, &a)).unwrap();
    let (rect, _) = hits
        .iter()
        .find(|(_, h)| *h == Hit::ProxyGroup("main".into()))
        .unwrap();
    let c = &t.backend().buffer()[(rect.x + 4, rect.y)];
    assert_eq!(c.fg, Color::Rgb(203, 166, 247));
    assert!(c.modifier.contains(Modifier::BOLD));
    press(&mut a, K::Char('r'));
    press(&mut a, K::Right);
    t.draw(|f| hits = clash_shell::ui::draw(f, &a)).unwrap();
    let (rect, _) = hits.iter().find(|(_, h)| *h == Hit::RuleRow(0)).unwrap();
    assert_eq!(
        t.backend().buffer()[(rect.x, rect.y)].bg,
        Color::Rgb(203, 166, 247)
    );
}

#[tokio::test]
async fn both_themes_keep_neutral_labels_and_separate_focus_from_metrics() {
    use clash_shell::{
        app::{Overlay, RuntimeForm},
        config::ColorScheme,
        ui,
    };
    use ratatui::{backend::TestBackend, buffer::Buffer, style::Color, Terminal};
    fn at<'a>(buffer: &'a Buffer, needle: &str, offset: usize) -> &'a ratatui::buffer::Cell {
        for y in 0..buffer.area.height {
            let line: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            if let Some(byte) = line.find(needle) {
                let x = line[..byte].chars().count() + offset;
                return &buffer[(x as u16, y)];
            }
        }
        panic!("visible label missing: {needle}");
    }
    let (fake, _dir, mut a) = setup().await;
    until(&mut a, |a| {
        a.memory.value.is_some()
            && a.traffic.value.is_some()
            && a.logs.source.state == SourceState::Live
    })
    .await;
    fake.data.log("error", "theme error example");
    fake.data.log("warning", "theme warning example");
    until(&mut a, |a| a.logs.entries.len() == 2).await;
    a.history.clear();
    for i in 0..120 {
        let wave = (i as f64 / 12.0).sin();
        a.history.push_back(clash_shell::app::Sample {
            at: a.now - Duration::from_secs(119 - i),
            memory: Some((24.0 + wave * 6.0) * 1024.0 * 1024.0),
            down: Some(2048.0 + wave.abs() * 4096.0),
            up: Some(512.0 + wave.abs() * 2048.0),
        });
    }
    a.routing.rules[1].extra = Some(json!({"disabled":true}));
    for (scheme, focus, text, download, error, name) in [
        (
            ColorScheme::Catppuccin,
            Color::Rgb(203, 166, 247),
            Color::Rgb(205, 214, 244),
            Color::Rgb(137, 220, 235),
            Color::Rgb(243, 139, 168),
            "catppuccin",
        ),
        (
            ColorScheme::Monokai,
            Color::Rgb(166, 226, 46),
            Color::Rgb(248, 248, 242),
            Color::Rgb(102, 217, 239),
            Color::Rgb(248, 80, 139),
            "monokai",
        ),
    ] {
        a.config.color_scheme = scheme;
        a.overlay = None;
        press(&mut a, K::Char('c'));
        a.routing.choose_group("main".into());
        press(&mut a, K::Char('p'));
        for (w, h) in [(80, 24), (120, 36)] {
            a.resize(w, h);
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut hits = Vec::new();
            t.draw(|f| {
                hits = ui::draw(f, &a);
            })
            .unwrap();
            let b = t.backend().buffer();
            assert_eq!(at(b, "↓", 0).fg, download);
            let (card, _) = hits
                .iter()
                .find(|(_, h)| *h == clash_shell::app::Hit::ProxyGroup("main".into()))
                .unwrap();
            assert_eq!(b[(card.x + 4, card.y)].fg, focus);
            assert_ne!(b[(card.x + 4, card.y)].fg, download);
            assert_eq!(at(b, "info", 1).fg, text);
            let u = at(b, "pause", 2);
            assert_eq!(
                u.fg,
                at(b, "proxy", 0).fg,
                "both shortcuts use the shortcut role"
            );
            assert_ne!(u.fg, text);
            support::preview(&a, &format!("roles-{name}"), w, h);
        }
        a.overlay = Some(Overlay::Runtime(RuntimeForm::default()));
        let mut t = Terminal::new(TestBackend::new(120, 36)).unwrap();
        t.draw(|f| {
            ui::draw(f, &a);
        })
        .unwrap();
        assert_eq!(
            at(t.backend().buffer(), "TUN", 0).fg,
            text,
            "unselected settings tabs are neutral"
        );
        assert_eq!(at(t.backend().buffer(), "Core", 0).bg, focus);
        a.overlay = None;
        press(&mut a, K::Char('o'));
        t.draw(|f| {
            ui::draw(f, &a);
        })
        .unwrap();
        assert_eq!(at(t.backend().buffer(), "error", 0).fg, error);
        press(&mut a, K::Char('r'));
        press(&mut a, K::Right);
        support::preview(&a, &format!("roles-rules-{name}"), 120, 36);
        press(&mut a, K::Char('o'));
        support::preview(&a, &format!("roles-logs-{name}"), 120, 36);
    }
}
