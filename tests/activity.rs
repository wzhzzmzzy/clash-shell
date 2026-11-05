mod support;
use clash_shell::{
    app::{Application, Hit, Overlay, SourceState},
    config::{LogLevel, Store},
    ui,
};
use crossterm::event::{KeyCode as K, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{backend::TestBackend, Terminal};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use support::*;

fn connection(id: &str, second: u8, down: u64) -> Value {
    json!({"id":id,"metadata":{"host":format!("{id}.example"),"network":"tcp","type":"HTTP","sourceIP":"127.0.0.1","sourcePort":"12345","destinationIP":"203.0.113.1","destinationPort":"443","processPath":"/test/application"},"upload":10,"download":down,"start":format!("2026-11-05T00:00:{second:02}Z"),"chains":["DIRECT"],"rule":"Match","rulePayload":""})
}
async fn ready(app: &mut Application) {
    until(app, |a| {
        a.connections.source.state == SourceState::Live && a.logs.source.state == SourceState::Live
    })
    .await;
}
fn click(app: &mut Application, target: impl Fn(&Hit) -> bool) {
    let mut terminal = Terminal::new(TestBackend::new(app.size.0, app.size.1)).unwrap();
    let mut hits = Vec::new();
    terminal.draw(|f| hits = ui::draw(f, app)).unwrap();
    let area = hits
        .iter()
        .find(|(_, hit)| target(hit))
        .expect("visible hit")
        .0;
    app.mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        },
        &hits,
    );
}

#[tokio::test]
async fn connections_keep_identity_rates_and_frozen_view_while_live_data_changes() {
    let fake = Fake::start("").await;
    fake.data
        .set_connections(vec![connection("b", 2, 200), connection("a", 1, 100)]);
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    ready(&mut app).await;
    press(&mut app, K::Char('c'));
    assert_eq!(app.connections.rows()[0].data.id, "a");
    assert!(app.connections.rows()[0].down.is_none());
    press(&mut app, K::Char('j'));
    assert_eq!(app.connections.selected.as_deref(), Some("b"));
    let before = app.connections.source.received.unwrap();
    fake.data.set_connections(vec![
        connection("c", 3, 10),
        connection("a", 1, 200),
        connection("b", 2, 400),
    ]);
    until(&mut app, |a| a.connections.live.len() == 3).await;
    assert_eq!(
        app.connections
            .rows()
            .iter()
            .map(|r| r.data.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    assert_eq!(app.connections.selected.as_deref(), Some("b"));
    let elapsed = app
        .connections
        .source
        .received
        .unwrap()
        .duration_since(before)
        .as_secs_f64();
    assert!((app.connections.rows()[1].down.unwrap() - 200.0 / elapsed).abs() < 0.001);
    assert!(snapshot(&app, 120, 36).contains("Download/s"));
    press(&mut app, K::Char('u'));
    assert!(snapshot(&app, 120, 36).contains("connections [PAUSE]"));
    fake.data.set_connections(vec![connection("c", 3, 1)]);
    until(&mut app, |a| a.connections.live.len() == 1).await;
    assert_eq!(app.connections.rows().len(), 3);
    assert!(app.connections.live[0].down.is_none()); // counter rollback resets the baseline
    press(&mut app, K::Char(' '));
    assert!(snapshot(&app, 120, 36).contains("Closed"));
    press(&mut app, K::Left);
    press(&mut app, K::Enter);
    assert!(snapshot(&app, 120, 36).contains("Already closed"));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    press(&mut app, K::Esc);
    press(&mut app, K::Char('u'));
    assert_eq!(app.connections.selected.as_deref(), Some("c"));
    assert_eq!(app.connections.rows().len(), 1);
}

#[tokio::test]
async fn close_requires_yes_revalidates_id_and_encodes_one_path_segment() {
    let fake = Fake::start("controller-\"secret\"").await;
    let id = "target/中文 ?#";
    let mut target = connection(id, 1, 0);
    target["metadata"]["processPath"] = json!(fake.backend.secret);
    fake.data
        .set_connections(vec![target, connection("neighbor", 2, 0)]);
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    ready(&mut app).await;
    press(&mut app, K::Char('c'));
    press(&mut app, K::Char(' '));
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    assert!(matches!(&app.overlay,Some(Overlay::Connection(d)) if !d.yes));
    assert!(snapshot(&app, 120, 36).contains("[redacted]"));
    assert!(!snapshot(&app, 120, 36).contains("controller-"));
    press(&mut app, K::Char(' '));
    assert!(app.overlay.is_none());
    press(&mut app, K::Enter);
    press(&mut app, K::Left);
    app.resize(79, 24);
    press(&mut app, K::Enter);
    assert!(fake.data.deleted.lock().unwrap().is_empty());
    app.resize(120, 36);
    click(&mut app, |h| *h == Hit::CloseChoice(true));
    press(&mut app, K::Left);
    press(&mut app, K::Enter); // duplicate while busy
    until(&mut app, |a| {
        a.closing_id.is_none() && a.notice == "Connection closed"
    })
    .await;
    assert_eq!(*fake.data.deleted.lock().unwrap(), [id]);
    assert_eq!(app.connections.live[0].data.id, "neighbor");
    assert!(snapshot(&app, 120, 36).contains("Connection closed"));
    let requests = fake.data.requests.lock().unwrap();
    let delete = requests
        .iter()
        .find(|(path, _)| path.starts_with("DELETE "))
        .unwrap();
    assert!(delete.0.contains("target%2F"));
    assert_eq!(delete.1.as_deref(), Some("Bearer controller-\"secret\""));
    assert!(!snapshot(&app, 120, 36).contains("controller-"));
}

#[tokio::test]
async fn close_preflight_detects_disappeared_target_without_delete() {
    let fake = Fake::start("").await;
    fake.data.set_connections(vec![connection("gone", 1, 0)]);
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    ready(&mut app).await;
    press(&mut app, K::Char('c'));
    press(&mut app, K::Enter);
    // HTTP current state changed while the rendered WS snapshot is still unchanged.
    *fake.data.snapshot.lock().unwrap() = json!({"connections":[]});
    press(&mut app, K::Left);
    press(&mut app, K::Enter);
    until(&mut app, |a| a.notice == "Already closed").await;
    assert!(fake.data.deleted.lock().unwrap().is_empty());
}

#[tokio::test]
async fn close_timeout_is_unknown_and_never_replayed() {
    let fake = Fake::start("").await;
    fake.data.set_connections(vec![connection("slow", 1, 0)]);
    fake.data.stall_close.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    ready(&mut app).await;
    press(&mut app, K::Char('c'));
    press(&mut app, K::Enter);
    press(&mut app, K::Left);
    press(&mut app, K::Enter);
    until(&mut app, |a| a.connections.live.is_empty()).await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    until(&mut app, |a| a.closing_id.is_none()).await;
    assert!(snapshot(&app, 120, 36).contains("outcome unknown"));
    assert_eq!(fake.data.deleted.lock().unwrap().len(), 1);
    press(&mut app, K::Left);
    press(&mut app, K::Enter);
    assert_eq!(fake.data.deleted.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn logs_pause_discard_follow_and_eviction_keep_detail_snapshot() {
    let fake = Fake::start("private-secret").await;
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    ready(&mut app).await;
    press(&mut app, K::Char('o'));
    let message = format!(
        "private-secret \u{1b}]52;c;test\u{7}\n{}\nTAIL_MARKER",
        "中文 long log\n".repeat(70)
    );
    fake.data.log("info", &message);
    fake.data.log("warning", "second");
    until(&mut app, |a| a.logs.entries.len() == 2).await;
    assert!(app.logs.follow);
    press(&mut app, K::Up);
    assert!(!app.logs.follow);
    press(&mut app, K::Char('u'));
    assert!(snapshot(&app, 120, 36).contains("logs [PAUSE]"));
    let received = app.logs.source.received;
    fake.data.log("error", "dropped while paused");
    until(&mut app, |a| a.logs.source.received != received).await;
    assert_eq!(app.logs.entries.len(), 2);
    press(&mut app, K::Char('G'));
    assert!(app.logs.paused && app.logs.follow);
    press(&mut app, K::Char('u'));
    press(&mut app, K::Char('g'));
    press(&mut app, K::Char('g'));
    press(&mut app, K::Char(' '));
    let frame = snapshot(&app, 120, 36);
    assert!(frame.contains("[redacted]"));
    assert!(!frame.contains("private-secret") && !frame.contains('\u{1b}'));
    press(&mut app, K::End);
    assert!(snapshot(&app, 120, 36).contains("TAIL_MARKER"));
    for n in 0..1005 {
        fake.data.log("info", &format!("new-{n}"));
    }
    until(&mut app, |a| {
        a.logs
            .entries
            .back()
            .is_some_and(|r| r.record.message == "new-1004")
    })
    .await;
    assert_eq!(app.logs.entries.len(), 1000);
    assert!(!app.logs.follow);
    assert_eq!(app.logs.selected, app.logs.entries.front().map(|r| r.id));
    assert!(snapshot(&app, 120, 36).contains("TAIL_MARKER"));
    press(&mut app, K::Esc);
    assert!(snapshot(&app, 120, 36).contains("Older logs expired"));
    assert_eq!(app.logs.entries.front().unwrap().record.message, "new-5");
    press(&mut app, K::Enter);
    assert!(app.overlay.is_none());
    press(&mut app, K::Char('G'));
    assert!(app.logs.follow);
    assert!(snapshot(&app, 120, 36).contains("new-1004"));
}

#[tokio::test]
async fn log_subscription_is_saved_locally_and_quiet_stream_does_not_reconnect() {
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut app = app(&path, &fake.backend);
    ready(&mut app).await;
    assert_eq!(*fake.data.log_levels.lock().unwrap(), ["info"]);
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(6)).await;
    fake.data.log("info", "after quiet interval");
    until(&mut app, |a| !a.logs.entries.is_empty()).await;
    assert_eq!(*fake.data.log_levels.lock().unwrap(), ["info"]);
    tokio::time::resume();
    press(&mut app, K::Char(','));
    click(&mut app, |h| *h == Hit::Setting(3));
    press(&mut app, K::Up); // info -> debug
    press(&mut app, K::Enter);
    until(&mut app, |a| {
        a.config.log_level == LogLevel::Debug && a.logs.source.state == SourceState::Live
    })
    .await;
    assert_eq!(Store::new(path).load().unwrap().log_level, LogLevel::Debug);
    fake.data.log("debug", "debug received");
    until(&mut app, |a| {
        a.logs
            .entries
            .back()
            .is_some_and(|r| r.record.message == "debug received")
    })
    .await;
    assert_eq!(*fake.data.log_levels.lock().unwrap(), ["info", "debug"]);
    assert!(fake
        .data
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(p, _)| !p.starts_with("PATCH")));
}

#[tokio::test]
async fn failed_logs_do_not_block_connections_or_overview() {
    let fake = Fake::start("").await;
    fake.data.logs_status.store(404, Ordering::SeqCst);
    fake.data.set_connections(vec![connection("ok", 1, 0)]);
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    until(&mut app, |a| {
        a.logs.source.state == SourceState::Unsupported
            && a.connections.source.state == SourceState::Live
            && a.traffic.state == SourceState::Live
    })
    .await;
    assert!(app.connected);
    press(&mut app, K::Char('o'));
    assert!(snapshot(&app, 120, 36).contains("Unsupported"));
    press(&mut app, K::Char('c'));
    assert!(snapshot(&app, 120, 36).contains("ok.example"));
    assert!(snapshot(&app, 120, 36).contains("4.00 KiB/s"));
}

#[tokio::test]
async fn permission_failure_keeps_connection_and_allows_explicit_retry() {
    let fake = Fake::start("").await;
    fake.data
        .set_connections(vec![connection("protected", 1, 0)]);
    fake.data.close_status.store(403, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir.path().join("config.json"), &fake.backend);
    ready(&mut app).await;
    for key in [K::Char('c'), K::Enter, K::Left, K::Enter] {
        press(&mut app, key);
    }
    until(&mut app, |a| a.notice.contains("Permission denied")).await;
    let frame = snapshot(&app, 120, 36);
    assert!(frame.contains("Close failed"));
    assert!(!frame.contains("untrusted server body"));
    assert_eq!(app.connections.live.len(), 1);
    fake.data.close_status.store(204, Ordering::SeqCst);
    press(&mut app, K::Left);
    press(&mut app, K::Enter);
    until(&mut app, |a| a.notice == "Connection closed").await;
    assert_eq!(
        *fake.data.deleted.lock().unwrap(),
        ["protected", "protected"]
    );
}
