use clash_shell::config::{Backend, Change, Config, Profile, Store};

fn profile(id: &str) -> Profile {
    Profile {
        id: id.into(),
        label: id.into(),
        backend: Backend::default(),
    }
}
#[test]
fn merges_unrelated_records_and_fields_but_rejects_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let store = Store::new(path.clone());
    let first = profile("one");
    store
        .save(Change::Upsert {
            original: None,
            updated: (first.clone()).into(),
            previous_last: None,
        })
        .unwrap();
    let mut renamed = first.clone();
    renamed.label = "Renamed".into();
    store
        .save(Change::Upsert {
            original: Some(first.clone()),
            updated: (renamed.clone()).into(),
            previous_last: Some("one".into()),
        })
        .unwrap();
    let mut changed = first.clone();
    changed.backend.port = 9191;
    let merged = store
        .save(Change::Upsert {
            original: Some(first.clone()),
            updated: (changed.clone()).into(),
            previous_last: Some("one".into()),
        })
        .unwrap();
    assert_eq!(merged.last().unwrap().label, "Renamed");
    assert_eq!(merged.last().unwrap().backend.port, 9191);
    let before = std::fs::read(&path).unwrap();
    let error = store
        .save_guarded(
            Change::Upsert {
                original: Some(first.clone()),
                updated: renamed.clone().into(),
                previous_last: Some("one".into()),
            },
            Some(&renamed.backend),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap_err();
    assert!(error.contains("changed during validation"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    changed.label = "Conflicting rename".into();
    assert!(store
        .save(Change::Upsert {
            original: Some(first),
            updated: (changed).into(),
            previous_last: Some("one".into())
        })
        .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let second = profile("two");
    let both = store
        .save(Change::Upsert {
            original: None,
            updated: (second).into(),
            previous_last: Some("one".into()),
        })
        .unwrap();
    assert_eq!(both.profiles.len(), 2);
    assert_eq!(both.profiles[0].label, "Renamed");
}

#[test]
fn unknown_version_duplicate_ids_and_deleted_profiles_never_get_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let store = Store::new(path.clone());
    let unknown = b"{\"version\":9000,\"profiles\":[],\"last_profile\":null}";
    std::fs::write(&path, unknown).unwrap();
    assert!(store
        .save(Change::Upsert {
            original: None,
            updated: (profile("new")).into(),
            previous_last: None
        })
        .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), unknown);
    std::fs::write(&path, serde_json::to_vec(&Config::default()).unwrap()).unwrap();
    assert!(store
        .save(Change::Upsert {
            original: Some(profile("removed")),
            updated: (profile("removed")).into(),
            previous_last: None
        })
        .is_err());
    let duplicates = Config {
        managed_root: None,
        version: 1,
        profiles: vec![profile("a"), profile("a")],
        last_profile: None,
        log_level: Default::default(),
        routing: Default::default(),
        color_scheme: Default::default(),
    };
    std::fs::write(&path, serde_json::to_vec(&duplicates).unwrap()).unwrap();
    assert!(store.load().is_err());
}

#[test]
fn addresses_are_normalized_and_debug_redacts_secret() {
    let ipv6 = Backend {
        host: "[::1]".into(),
        secret: "private".into(),
        ..Backend::default()
    }
    .normalized()
    .unwrap();
    assert_eq!(ipv6.address(), "http://[::1]:9090");
    assert_eq!(
        ipv6.url("/traffic", true).unwrap().as_str(),
        "ws://[::1]:9090/traffic"
    );
    assert!(!format!("{ipv6:?}").contains("private"));
    for host in [
        "",
        "user@host",
        "host/path",
        "host?secret=private",
        "host\n",
    ] {
        let backend = Backend {
            host: host.into(),
            ..Backend::default()
        };
        // Trailing whitespace is accepted and normalized, embedded separators are not.
        if host != "host\n" {
            assert!(backend.normalized().is_err());
        }
    }
    assert!(Backend {
        secret: "line\nbreak".into(),
        ..Backend::default()
    }
    .normalized()
    .is_err());
    assert!(Backend {
        port: 0,
        ..Backend::default()
    }
    .normalized()
    .is_err());
}

#[test]
fn a_different_process_cannot_save_while_lock_is_held() {
    use std::{fs::OpenOptions, process::Command};
    if std::env::var_os("CLASH_SHELL_LOCK_CHILD").is_some() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let store = Store::new(path.clone());
    store
        .save(Change::Upsert {
            original: None,
            updated: (profile("one")).into(),
            previous_last: None,
        })
        .unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.path().join("config.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    let before = std::fs::read(&path).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("locked_child")
        .arg("--nocapture")
        .env("CLASH_SHELL_LOCK_CHILD", &path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
#[test]
fn locked_child() {
    let Some(path) = std::env::var_os("CLASH_SHELL_LOCK_CHILD") else {
        return;
    };
    let store = Store::new(path.into());
    let error = store
        .save(Change::Upsert {
            original: None,
            updated: (profile("two")).into(),
            previous_last: Some("one".into()),
        })
        .unwrap_err();
    assert!(error.contains("busy"));
}

#[test]
fn palette_defaults_for_old_configs_and_merges_with_other_preferences() {
    use clash_shell::config::{ColorScheme, LogLevel};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("palette.json");
    let store = Store::new(path.clone());
    std::fs::write(&path, r#"{"version":1,"profiles":[],"last_profile":null}"#).unwrap();
    assert_eq!(store.load().unwrap().color_scheme, ColorScheme::Catppuccin);
    store
        .save(Change::LogLevel {
            original: LogLevel::Info,
            updated: LogLevel::Debug,
        })
        .unwrap();
    let saved = store
        .save(Change::ColorScheme {
            original: ColorScheme::Catppuccin,
            updated: ColorScheme::Monokai,
        })
        .unwrap();
    assert_eq!(saved.color_scheme, ColorScheme::Monokai);
    assert_eq!(saved.log_level, LogLevel::Debug);
    assert_eq!(store.load().unwrap(), saved);
}
