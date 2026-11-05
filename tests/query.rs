mod support;
use clash_shell::{
    app::{Application, Hit, Overlay, SourceState},
    ui,
};
use crossterm::event::{
    KeyCode as K, KeyEvent, KeyModifiers as M, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{backend::TestBackend, Terminal};
use serde_json::json;
use support::{app, press, snapshot, text, until, Fake};

async fn setup() -> (Fake, tempfile::TempDir, Application) {
    let fake = Fake::start("").await;
    {
        let mut r = fake.data.routing.lock().unwrap();
        r.proxies = json!({
            "HK east":{"name":"HK east","type":"Selector","all":["SG-only","HK-1"],"now":"SG-only"},
            "HK west":{"name":"HK west","type":"Selector","all":["HK-3"],"now":"HK-3"},
            "US":{"name":"US","type":"Selector","all":["HK-2"],"now":"HK-2"},
            "HK-1":{"name":"HK-1","type":"Direct"},"HK-2":{"name":"HK-2","type":"Direct"},"HK-3":{"name":"HK-3","type":"Direct"},"SG-only":{"name":"SG-only","type":"Direct"}
        });
        r.rules = json!([{"index":0,"type":"Domain","payload":"us.example","proxy":"US","extra":{"disabled":false}},{"index":1,"type":"Domain","payload":"hk.example","proxy":"HK east","extra":{"disabled":false}}]);
        r.rule_providers = json!({"HK rules":{"name":"HK rules","vehicleType":"Inline"},"US rules":{"name":"US rules","vehicleType":"Inline"}});
        r.proxy_providers = json!({"HK subscription":{"name":"HK subscription","vehicleType":"File","proxies":[]},"US subscription":{"name":"US subscription","vehicleType":"File","proxies":[]}});
    }
    fake.data.set_connections(vec![
        json!({"id":"hk","metadata":{"host":"hk.example"},"upload":0,"download":0}),
        json!({"id":"us","metadata":{"host":"us.example"},"upload":0,"download":0}),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&dir.path().join("query.json"), &fake.backend);
    until(&mut a, |a| {
        a.connected
            && a.routing.rules_source.state == SourceState::Live
            && a.connections.live.len() == 2
            && a.logs.source.state == SourceState::Live
    })
    .await;
    fake.data.log("info", "HK connected");
    fake.data.log("info", "US connected");
    until(&mut a, |a| a.logs.entries.len() == 2).await;
    (fake, dir, a)
}
fn query(a: &mut Application, key: char, value: &str) {
    press(a, K::Char(key));
    text(a, value);
}
fn click(a: &mut Application, predicate: impl Fn(&Hit) -> bool) {
    let mut t = Terminal::new(TestBackend::new(120, 36)).unwrap();
    let mut hits = Vec::new();
    t.draw(|f| hits = ui::draw(f, a)).unwrap();
    let (r, _) = hits.iter().find(|(_, h)| predicate(h)).unwrap();
    a.mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.x,
            row: r.y,
            modifiers: M::NONE,
        },
        &hits,
    );
}
#[tokio::test]
async fn filter_is_global_group_name_only_and_actions_use_visible_identities() {
    let (fake, _dir, mut a) = setup().await;
    query(&mut a, '/', "HK");
    assert_eq!(
        a.proxy_groups()
            .iter()
            .map(|g| g.name.as_str())
            .collect::<Vec<_>>(),
        ["HK east", "HK west"]
    );
    assert_eq!(a.connection_rows().len(), 1);
    assert_eq!(a.log_rows().len(), 1);
    assert_eq!(a.rule_indices(), [1]);
    assert_eq!(a.provider_names(false), ["HK rules"]);
    assert!(snapshot(&a, 120, 36)
        .lines()
        .nth(34)
        .unwrap()
        .contains("Filter: HK"));
    press(&mut a, K::Enter);
    assert_eq!(a.routing.group.as_deref(), Some("HK east"));
    press(&mut a, K::Right);
    assert_eq!(a.routing.group.as_deref(), Some("HK west"));
    press(&mut a, K::Char('c'));
    assert_eq!(a.query.filter, "HK");
    press(&mut a, K::Char(' '));
    assert!(matches!(&a.overlay,Some(Overlay::Connection(d)) if d.row.data.id=="hk"));
    press(&mut a, K::Esc);
    press(&mut a, K::Char('r'));
    assert_eq!(a.query.filter, "HK");
    click(&mut a, |h| *h == Hit::RuleRow(1));
    press(&mut a, K::Char(' '));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(
        fake.data.routing.lock().unwrap().writes.last().unwrap().2,
        json!({"1":true})
    );
    // Both render and action retain the original rule index after filtering.
    assert!(a.routing.rules[1].disabled().unwrap());
    assert!(!a.routing.rules[0].disabled().unwrap());
    press(&mut a, K::Esc);
    assert!(a.query.filter.is_empty());
    assert!(!a.quit);
    assert_eq!(a.connection_rows().len(), 2);
    assert_eq!(a.proxy_groups().len(), 3);
    query(&mut a, '/', "not-present");
    press(&mut a, K::Enter);
    press(&mut a, K::Char(' '));
    assert!(a.routing.busy.is_none());
    press(&mut a, K::Char('c'));
    press(&mut a, K::Enter);
    assert!(a.overlay.is_none());
    press(&mut a, K::Esc);
    assert!(!a.quit);
}
#[tokio::test]
async fn help_reclaims_question_mark_and_preserves_filter() {
    let (_fake, _dir, mut a) = setup().await;
    query(&mut a, '/', "HK");
    press(&mut a, K::Enter);
    press(&mut a, K::Char('？'));
    assert!(matches!(a.overlay, Some(Overlay::Help)));
    assert_eq!(a.query.filter, "HK");
    let screen = snapshot(&a, 120, 36);
    assert!(!screen.contains("Search"));
    assert!(screen.contains("?  Keyboard help"));
    press(&mut a, K::Esc);
    assert!(a.overlay.is_none());
    assert_eq!(a.query.filter, "HK");
    press(&mut a, K::Esc);
    assert!(a.query.filter.is_empty());
    assert!(!a.quit);
}

#[tokio::test]
async fn escape_and_q_close_overlays_before_filter_or_quit() {
    let (fake, _dir, mut a) = setup().await;
    query(&mut a, '/', "HK");
    press(&mut a, K::Enter);
    for close in [K::Esc, K::Char('q'), K::Char('ｑ')] {
        for size in [(120, 36), (79, 24)] {
            for tab in 0..8 {
                a.resize(120, 36);
                support::settings_tab(&mut a, tab);
                assert_eq!(
                    a.overlay.as_ref().and_then(Overlay::settings_tab),
                    Some(tab)
                );
                a.resize(size.0, size.1);
                press(&mut a, close);
                assert!(a.overlay.is_none(), "{close:?}, {size:?}, tab {tab}");
                assert!(!a.quit, "{close:?}, {size:?}, tab {tab}");
                assert_eq!(a.query.filter, "HK");
            }
        }
        a.resize(120, 36);
        for keys in [
            vec![K::Char('?')],
            vec![K::Char('c'), K::Char(' ')],
            vec![K::Char('o'), K::Char('i')],
            vec![K::Char('p'), K::Char('i')],
        ] {
            for key in keys {
                press(&mut a, key);
            }
            assert!(a.overlay.is_some());
            press(&mut a, close);
            assert!(a.overlay.is_none());
            assert!(!a.quit);
            assert_eq!(a.query.filter, "HK");
        }
        support::settings_tab(&mut a, 5);
        press(&mut a, K::Char('n'));
        assert!(matches!(a.overlay, Some(Overlay::Form(_))));
        press(&mut a, close);
        assert!(a.overlay.is_none());
        assert!(!a.quit);
        support::settings_tab(&mut a, 4);
        press(&mut a, K::Char('i'));
        assert!(matches!(a.overlay, Some(Overlay::RoutingDetail(_))));
        press(&mut a, close);
        assert!(matches!(a.overlay, Some(Overlay::ProxyProviders)));
        press(&mut a, close);
        assert!(a.overlay.is_none());
        assert!(!a.quit);
    }
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    press(&mut a, K::Esc);
    assert!(a.query.filter.is_empty());
    assert!(!a.quit);
    press(&mut a, K::Char('q'));
    assert!(a.quit);
}

#[tokio::test]
async fn q_cancels_confirmation_and_palette_preview_without_applying_them() {
    use clash_shell::config::ColorScheme;
    let (fake, dir, mut a) = setup().await;
    support::settings_tab(&mut a, 6);
    until(&mut a, |a| !a.runtime.busy).await;
    press(&mut a, K::Enter);
    press(&mut a, K::Left);
    assert!(matches!(&a.overlay, Some(Overlay::Runtime(f)) if f.confirm && f.yes));
    press(&mut a, K::Char('q'));
    assert!(matches!(&a.overlay, Some(Overlay::Runtime(f)) if !f.confirm));
    assert!(!a.quit);
    press(&mut a, K::Char('q'));
    assert!(a.overlay.is_none());
    support::settings_tab(&mut a, 7);
    press(&mut a, K::Down);
    assert_eq!(a.color_scheme(), ColorScheme::Monokai);
    press(&mut a, K::Char('q'));
    assert!(a.overlay.is_none());
    assert!(!a.quit);
    assert_eq!(a.color_scheme(), ColorScheme::Catppuccin);
    assert!(!dir.path().join("query.json").exists());
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
}
#[tokio::test]
async fn query_editing_is_text_and_settings_share_filter() {
    let (fake, _dir, mut a) = setup().await;
    query(&mut a, '/', "q，?中文");
    assert!(!a.quit);
    a.key(KeyEvent::new(K::Char('u'), M::CONTROL));
    text(&mut a, "HK");
    press(&mut a, K::Enter);
    support::settings_tab(&mut a, 4);
    assert_eq!(a.query.filter, "HK");
    assert_eq!(a.provider_names(true), ["HK subscription"]);
    press(&mut a, K::Char('U'));
    until(&mut a, |a| a.routing.busy.is_none()).await;
    assert_eq!(fake.data.routing.lock().unwrap().writes.len(), 1);
    press(&mut a, K::Right);
    assert_eq!(a.query.filter, "HK");
    press(&mut a, K::Enter);
    assert!(matches!(a.overlay, Some(Overlay::Profiles(_)))); // No invisible profile action.
    press(&mut a, K::Esc);
    assert!(a.overlay.is_none());
    assert_eq!(a.query.filter, "HK");
    press(&mut a, K::Esc);
    assert!(a.query.filter.is_empty());
    support::settings_tab(&mut a, 0);
    until(&mut a, |a| !a.runtime.busy).await;
    query(&mut a, '/', "port");
    press(&mut a, K::Enter);
    assert!(a.setting_indices(0).contains(&8));
    assert!(matches!(&a.overlay,Some(Overlay::Runtime(f)) if f.field==8));
    press(&mut a, K::Down);
    assert!(matches!(&a.overlay,Some(Overlay::Runtime(f)) if f.field==9));
    press(&mut a, K::Right);
    assert_eq!(a.query.filter, "port");
    assert!(a.setting_indices(1).is_empty());
    press(&mut a, K::Enter);
    assert!(matches!(&a.overlay,Some(Overlay::Runtime(f)) if !f.editing));
    press(&mut a, K::Esc);
    assert!(a.overlay.is_none());
    assert_eq!(a.query.filter, "port");
    press(&mut a, K::Esc);
    assert!(a.query.filter.is_empty());
}

#[tokio::test]
async fn pause_proxy_and_control_page_keys_follow_the_new_bindings() {
    let (fake, _dir, mut a) = setup().await;
    fake.data.set_connections((0..40).map(|n| json!({"id":format!("{n:02}"),"metadata":{"host":format!("node{n}")},"upload":0,"download":0})).collect());
    until(&mut a, |a| a.connections.live.len() == 40).await;
    press(&mut a, K::Char('c'));
    let first = a.connections.selected.clone();
    press(&mut a, K::PageDown);
    assert_eq!(a.connections.selected, first);
    a.key(KeyEvent::new(K::Char('d'), M::CONTROL));
    assert_ne!(a.connections.selected, first);
    a.key(KeyEvent::new(K::Char('u'), M::CONTROL));
    assert_eq!(a.connections.selected, first);
    press(&mut a, K::Char('u'));
    assert!(a.connections.frozen.is_some());
    assert_eq!(a.focus, 2);
    press(&mut a, K::Char('s'));
    assert!(a.connections.frozen.is_some());
    press(&mut a, K::Char('u'));
    assert!(a.connections.frozen.is_none());
    press(&mut a, K::Char('p'));
    assert_eq!(a.focus, 3);
    assert_eq!(a.right_tab, clash_shell::app::Tab::Proxy);
    press(&mut a, K::Char('?'));
    a.key(KeyEvent::new(K::Char('d'), M::CONTROL));
    assert_eq!(a.help_scroll, 10);
    a.key(KeyEvent::new(K::Char('u'), M::CONTROL));
    assert_eq!(a.help_scroll, 0);
}
