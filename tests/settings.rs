mod support;
use clash_shell::{app::Overlay, backend::settings as api};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use serde_json::json;
use std::sync::atomic::Ordering;
use support::{app, press, snapshot, until, Fake};

#[tokio::test]
async fn tabs_edit_readback_conflict_validation_and_tun_preservation() {
    let fake = Fake::start("settings-secret").await;
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&dir.path().join("settings.json"), &fake.backend);
    until(&mut a, |a| a.connected).await;
    press(&mut a, K::Char(','));
    until(&mut a, |a| !a.runtime.busy).await;
    assert_eq!(a.overlay.as_ref().and_then(Overlay::settings_tab), Some(0));
    support::preview(&a, "settings", 80, 24);
    support::preview(&a, "settings", 120, 36);
    let screen = snapshot(&a, 80, 24);
    for label in [
        "Core",
        "TUN",
        "Tests",
        "Logs",
        "Providers",
        "Backend",
        "Actions",
    ] {
        assert!(screen.contains(label), "{screen}");
    }
    press(&mut a, K::Enter); // Edit mode; h/l now edit the choice, not the tab.
    press(&mut a, K::Char('l'));
    press(&mut a, K::Enter);
    until(&mut a, |a| !a.runtime.busy).await;
    assert_eq!(a.core.as_ref().unwrap().mode.as_deref(), Some("global"));
    assert!(a.runtime.status.contains("verified"));
    press(&mut a, K::Char('l')); // TUN
    until(&mut a, |a| !a.runtime.busy).await;
    press(&mut a, K::Char('j')); // Stack
    press(&mut a, K::Enter);
    press(&mut a, K::Right);
    press(&mut a, K::Enter);
    until(&mut a, |a| !a.runtime.busy).await;
    assert_eq!(fake.data.core_config.lock().unwrap()["tun"]["enable"], true);
    assert_eq!(
        fake.data.core_writes.lock().unwrap().last().unwrap().1,
        json!({"tun":{"enable":true,"stack":"gvisor"}})
    );
    press(&mut a, K::Char('h'));
    until(&mut a, |a| !a.runtime.busy).await;
    press(&mut a, K::Enter);
    press(&mut a, K::Right);
    *fake.data.mode_text.lock().unwrap() = "rule".into();
    press(&mut a, K::Enter);
    until(&mut a, |a| !a.runtime.busy).await;
    assert!(a.runtime.status.contains("changed elsewhere"));
    assert_eq!(fake.data.core_writes.lock().unwrap().len(), 2);
    for _ in 0..8 {
        press(&mut a, K::Down);
    }
    press(&mut a, K::Enter);
    a.key(KeyEvent::new(K::Char('u'), M::CONTROL));
    support::text(&mut a, "65536");
    press(&mut a, K::Enter);
    assert!(matches!(&a.overlay,Some(Overlay::Runtime(f)) if f.editing));
    assert!(a.runtime.status.contains("0–65535"));
    press(&mut a, K::Esc);
    assert_eq!(fake.data.core_writes.lock().unwrap().len(), 2);
    assert!(!dir.path().join("settings.json").exists()); // Runtime settings are never persisted locally.
}

#[tokio::test]
async fn rejection_mismatch_and_maintenance_confirmation_are_truthful() {
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&dir.path().join("settings.json"), &fake.backend);
    until(&mut a, |a| a.connected).await;
    support::settings_tab(&mut a, 0);
    until(&mut a, |a| !a.runtime.busy).await;
    fake.data.ignore_patch.store(true, Ordering::Relaxed);
    press(&mut a, K::Enter);
    press(&mut a, K::Right);
    press(&mut a, K::Enter);
    until(&mut a, |a| !a.runtime.busy).await;
    assert!(a.runtime.status.contains("did not apply"));
    assert_eq!(a.runtime.data.as_ref().unwrap()["mode"], "rule");
    fake.data.patch_status.store(403, Ordering::Relaxed);
    press(&mut a, K::Enter);
    press(&mut a, K::Right);
    press(&mut a, K::Enter);
    until(&mut a, |a| !a.runtime.busy).await;
    assert!(a.runtime.status.contains("rejected"));
    fake.data.patch_status.store(204, Ordering::Relaxed);
    support::settings_tab(&mut a, 6);
    until(&mut a, |a| !a.runtime.busy).await;
    press(&mut a, K::Enter);
    press(&mut a, K::Enter); // No is the default.
    assert_eq!(fake.data.core_writes.lock().unwrap().len(), 2);
    press(&mut a, K::Enter);
    press(&mut a, K::Left);
    press(&mut a, K::Enter);
    until(&mut a, |a| !a.runtime.busy).await;
    assert_eq!(
        fake.data.core_writes.lock().unwrap().last().unwrap().0,
        "PUT /configs?force=true"
    );
    assert!(a.runtime.status.contains("accepted"));
    for i in 1..api::ACTIONS.len() {
        let message = api::action(&fake.backend, i).await;
        assert!(message.contains("accepted"), "{message}");
        assert_eq!(
            fake.data.core_writes.lock().unwrap().last().unwrap().0,
            format!("POST {}", api::ACTIONS[i].path)
        );
    }
}

#[tokio::test]
async fn maintenance_waits_for_inflight_write_and_refreshes_afterward() {
    let fake = Fake::start("").await;
    {
        let mut r = fake.data.routing.lock().unwrap();
        r.proxy_providers = json!({"file":{"name":"file","vehicleType":"File","proxies":[]}});
        r.stall_action = true;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&dir.path().join("c.json"), &fake.backend);
    until(&mut a, |a| {
        a.connected && a.routing.proxy_providers.state == clash_shell::app::SourceState::Live
    })
    .await;
    support::settings_tab(&mut a, 4);
    press(&mut a, K::Char(' '));
    fake.data.requested("PUT /providers/proxies/file").await;
    support::settings_tab(&mut a, 6);
    until(&mut a, |a| !a.runtime.busy).await;
    press(&mut a, K::Enter);
    press(&mut a, K::Left);
    press(&mut a, K::Enter);
    assert_eq!(a.runtime.pending_action, Some(0));
    assert!(a.runtime.writing);
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
    fake.data.action_release.notify_one();
    until(&mut a, |a| {
        !a.runtime.busy && a.routing.proxy_providers.state == clash_shell::app::SourceState::Live
    })
    .await;
    assert_eq!(fake.data.core_writes.lock().unwrap().len(), 1);
    assert!(a.runtime.status.contains("accepted"));
}
#[tokio::test]
async fn changing_backend_discards_pending_runtime_result_without_replay() {
    use clash_shell::config::{Change, Profile, Store};
    let first = Fake::start("first").await;
    let second = Fake::start("second").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.json");
    Store::new(path.clone())
        .save(Change::Upsert {
            original: None,
            updated: Box::new(Profile {
                id: "second".into(),
                label: "Second".into(),
                backend: second.backend.clone(),
            }),
            previous_last: None,
        })
        .unwrap();
    let mut a = app(&path, &first.backend);
    until(&mut a, |a| a.connected).await;
    support::settings_tab(&mut a, 0);
    until(&mut a, |a| !a.runtime.busy).await;
    first.data.stall_patch.store(true, Ordering::Relaxed);
    press(&mut a, K::Enter);
    press(&mut a, K::Right);
    press(&mut a, K::Enter);
    first.data.requested("PATCH /configs").await;
    support::settings_tab(&mut a, 5);
    press(&mut a, K::Down);
    press(&mut a, K::Down);
    press(&mut a, K::Enter);
    until(&mut a, |a| {
        a.connected && a.target.as_ref() == Some(&second.backend)
    })
    .await;
    assert!(!a.runtime.busy);
    assert!(a.runtime.data.is_none());
    support::settings_tab(&mut a, 0);
    until(&mut a, |a| !a.runtime.busy).await;
    assert_eq!(a.runtime.data.as_ref().unwrap()["mode"], "rule");
    assert!(second.data.core_writes.lock().unwrap().is_empty());
    assert_eq!(first.data.core_writes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn palette_previews_cancels_saves_and_reloads_without_changing_backend() {
    use clash_shell::{
        config::{ColorScheme, Store},
        ui,
    };
    use ratatui::{backend::TestBackend, style::Color, Terminal};
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("palette.json");
    let mut a = app(&path, &fake.backend);
    until(&mut a, |a| a.connected).await;
    support::settings_tab(&mut a, 7);
    assert!(matches!(a.overlay, Some(Overlay::Palette(_))));
    let session = a.session;
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    for (scheme, bg, name) in [
        (
            ColorScheme::Catppuccin,
            Color::Rgb(30, 30, 46),
            "catppuccin",
        ),
        (ColorScheme::Monokai, Color::Rgb(39, 40, 34), "monokai"),
    ] {
        assert_eq!(a.color_scheme(), scheme);
        for (w, h) in [(80, 24), (120, 36)] {
            support::preview(&a, name, w, h);
            let screen = snapshot(&a, w, h);
            assert!(screen.contains("Palette"));
            assert!(screen.contains("Catppuccin Mocha"));
            assert!(screen.contains("Monokai"));
            assert!(screen.contains("↵ save"));
            assert!(!screen.contains("Enter"));
        }
        terminal
            .draw(|f| {
                ui::draw(f, &a);
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)].bg, bg);
        press(&mut a, K::Down);
    }
    assert!(!path.exists(), "preview must not persist");
    press(&mut a, K::Esc);
    assert_eq!(a.color_scheme(), ColorScheme::Catppuccin);
    support::settings_tab(&mut a, 7);
    press(&mut a, K::Down);
    press(&mut a, K::Enter);
    until(
        &mut a,
        |a| matches!(&a.overlay, Some(Overlay::Palette(f)) if !f.busy),
    )
    .await;
    assert_eq!(a.config.color_scheme, ColorScheme::Monokai);
    assert_eq!(
        Store::new(path.clone()).load().unwrap().color_scheme,
        ColorScheme::Monokai
    );
    assert_eq!(a.session, session);
    assert!(fake.data.core_writes.lock().unwrap().is_empty());
    press(&mut a, K::Up); // Preview another scheme, then cancel.
    press(&mut a, K::Esc);
    assert_eq!(a.color_scheme(), ColorScheme::Monokai);
    let reloaded = app(&path, &fake.backend);
    assert_eq!(reloaded.color_scheme(), ColorScheme::Monokai);
}

#[tokio::test]
async fn palette_filter_and_failed_save_preserve_the_file_and_allow_cancel() {
    use clash_shell::config::ColorScheme;
    let fake = Fake::start("").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("palette.json");
    let mut a = app(&path, &fake.backend);
    support::settings_tab(&mut a, 7);
    press(&mut a, K::Char('/'));
    support::text(&mut a, "monokai");
    press(&mut a, K::Enter);
    assert_eq!(a.setting_indices(7), [1]);
    assert_eq!(a.color_scheme(), ColorScheme::Monokai);
    press(&mut a, K::Down);
    assert_eq!(a.color_scheme(), ColorScheme::Monokai);
    // A concurrent invalid edit is preserved rather than overwritten by the theme save.
    std::fs::write(&path, "invalid configuration").unwrap();
    press(&mut a, K::Enter);
    until(
        &mut a,
        |a| matches!(&a.overlay, Some(Overlay::Palette(f)) if !f.busy),
    )
    .await;
    assert!(matches!(&a.overlay, Some(Overlay::Palette(f)) if f.error.is_some()));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "invalid configuration"
    );
    press(&mut a, K::Esc);
    assert_eq!(a.color_scheme(), ColorScheme::Catppuccin);
}
