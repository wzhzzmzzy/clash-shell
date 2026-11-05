use super::{
    store::{self, Profile, State},
    Command, Endpoint, ManagedStore, Reply, Status,
};
use crate::{
    backend::settings::{CORE, TUN},
    config::Backend,
};
use axum::{
    extract::{DefaultBodyLimit, State as AxumState},
    http::{HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    process::{Child, Command as Process},
    sync::Mutex,
};

struct Manager {
    store: ManagedStore,
    state: State,
    child: Option<Child>,
    log: Option<super::log::Capture>,
    message: String,
}
impl Manager {
    fn backend(&self) -> Backend {
        Backend {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port: self.state.api_port,
            secret: self.state.secret.clone(),
        }
    }
    fn check_child(&mut self) {
        if self
            .child
            .as_mut()
            .is_some_and(|c| c.try_wait().ok().flatten().is_some())
        {
            self.child = None;
            self.message = "Managed core stopped unexpectedly; Start to retry".into();
        }
    }
    async fn status(&mut self, inspect_startup: bool) -> Status {
        self.check_child();
        let startup = if inspect_startup {
            let root = self.store.root.clone();
            Some(
                tokio::task::spawn_blocking(move || super::autostart::status(&root))
                    .await
                    .unwrap_or_else(|_| Err("Cannot inspect login startup".into())),
            )
        } else {
            None
        };
        Status {
            binary: self.state.binary.clone(),
            profiles: self.state.profiles.iter().map(Profile::info).collect(),
            current: self.state.current.clone(),
            backend: self.child.as_ref().map(|_| self.backend()),
            autostart: startup
                .as_ref()
                .and_then(|result| result.as_ref().ok().copied()),
            autostart_error: startup.and_then(Result::err),
            message: match self.log.as_ref().and_then(super::log::Capture::error) {
                Some(error) => format!("{}; core log unavailable: {error}", self.message),
                None => self.message.clone(),
            },
        }
    }
    async fn stop_child(&mut self) -> Result<(), String> {
        if let Some(mut child) = self.child.take() {
            child.kill().await.map_err(|_| "Cannot stop owned core")?;
            let _ = child.wait().await;
        }
        if let Some(log) = self.log.take() {
            log.finish().await;
        }
        Ok(())
    }
    async fn validate(&self, state: &State) -> Result<String, String> {
        let yaml = self.store.generate(state)?;
        let path = self.store.root.join("core/check.yaml");
        store::atomic(&path, yaml.as_bytes())?;
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            core_command(&self.store, state)
                .arg("-t")
                .arg("-f")
                .arg(&path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        let _ = std::fs::remove_file(&path);
        match result {
            Ok(Ok(status)) if status.success() => Ok(yaml),
            Ok(Ok(_)) => {
                Err("Mihomo rejected this configuration; previous configuration preserved".into())
            }
            Ok(Err(_)) => Err("Cannot run Mihomo; set its executable path in Backend".into()),
            Err(_) => Err("Mihomo validation timed out; previous configuration preserved".into()),
        }
    }
    async fn launch(&mut self, state: &State) -> Result<(), String> {
        for port in [
            state.api_port,
            state
                .overrides
                .get("mixed-port")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u16,
        ] {
            if port != 0 {
                let _listener = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|_| {
                    format!("Port {port} is occupied; no existing process was changed")
                })?;
            }
        }
        if let Some(log) = self.log.take() {
            log.finish().await;
        }
        let log = super::log::RollingLog::open(self.store.root.join("core.log"))?;
        let mut child = core_command(&self.store, state)
            .arg("-f")
            .arg(self.store.active())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "Cannot start managed Mihomo executable")?;
        self.log = Some(super::log::Capture::start(&mut child, log));
        self.child = Some(child);
        let backend = Backend {
            port: state.api_port,
            secret: state.secret.clone(),
            ..Backend::default()
        };
        for _ in 0..100 {
            if self
                .child
                .as_mut()
                .is_some_and(|c| c.try_wait().ok().flatten().is_some())
            {
                self.child = None;
                return Err("Managed Mihomo exited; inspect core.log".into());
            }
            if core_get(&backend, "/version").await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.stop_child().await?;
        Err("Managed Mihomo did not become ready; no external core was changed".into())
    }
    async fn commit(&mut self, mut next: State) -> Result<(), String> {
        if next.api_port == 0 {
            next.api_port = free_port()?;
        }
        let yaml = if next.current.is_some() {
            Some(self.validate(&next).await?)
        } else {
            None
        };
        let previous = std::fs::read(self.store.active()).ok();
        let was_running = self.child.is_some();
        if let Some(yaml) = &yaml {
            store::atomic(&self.store.active(), yaml.as_bytes())?;
        }
        let result = async {
            if next.desired_running {
                if was_running {
                    reload(&self.backend(), &self.store.active()).await?;
                } else {
                    self.launch(&next).await?;
                }
            }
            self.store.save(&next)?;
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = result {
            let restored = match previous {
                Some(bytes) => store::atomic(&self.store.active(), &bytes).is_ok(),
                None => {
                    let _ = std::fs::remove_file(self.store.active());
                    true
                }
            };
            let recovered = if was_running && next.desired_running {
                restored && reload(&self.backend(), &self.store.active()).await.is_ok()
            } else {
                if !was_running {
                    let _ = self.stop_child().await;
                }
                restored
            };
            return Err(format!(
                "{error}; {}",
                if recovered {
                    "previous configuration restored"
                } else {
                    "runtime recovery could not be verified; inspect the managed core"
                }
            ));
        }
        self.state = next;
        Ok(())
    }
    fn save_state(&mut self, next: State) -> Result<(), String> {
        self.store.save(&next)?;
        self.state = next;
        Ok(())
    }
    async fn command(&mut self, command: Command) -> Result<(), String> {
        self.check_child();
        let result = self.execute(command).await;
        self.store.cleanup_sources(&self.state);
        result
    }
    async fn execute(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Status | Command::Ready => return Ok(()),
            Command::Autostart { enabled } => {
                if enabled && self.child.is_none() {
                    return Err("Start the managed core before enabling login startup".into());
                }
                if enabled && !std::path::Path::new(&self.state.binary).is_absolute() {
                    return Err(
                        "Set an absolute core executable path before enabling login startup".into(),
                    );
                }
                let root = self.store.root.clone();
                tokio::task::spawn_blocking(move || super::autostart::set(&root, enabled))
                    .await
                    .map_err(|_| "Cannot change login startup")??;
                self.message = if enabled {
                    "Login startup enabled · quitting this TUI keeps the core running"
                } else {
                    "Login startup disabled · the current core keeps running"
                }
                .into();
            }
            Command::Binary { path } => {
                if path.trim() == self.state.binary {
                    return Ok(());
                }
                if self.child.is_some() {
                    return Err("Stop the managed core before changing its executable".into());
                }
                if path.trim().is_empty() || path.chars().any(char::is_control) {
                    return Err("Enter the Mihomo executable path".into());
                }
                let mut next = self.state.clone();
                next.binary = path.trim().into();
                self.save_state(next)?;
                self.message = "Executable saved; Start uses this binary".into();
            }
            Command::Import { name, source } => {
                let name = name.trim();
                if name.is_empty() || name.chars().any(char::is_control) {
                    return Err("Enter a configuration name".into());
                }
                let content = store::download(&source).await?;
                let file = self.store.stage(&content)?;
                let profile = Profile {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: name.into(),
                    source,
                    file,
                    updated: store::timestamp(),
                };
                let mut next = self.state.clone();
                next.profiles.push(profile.clone());
                let mut check = next.clone();
                check.current = Some(profile.id);
                self.validate(&check).await?;
                self.save_state(next)?;
                self.message = "Configuration imported; select it to activate".into();
            }
            Command::Refresh { id } => {
                let p = self
                    .state
                    .profiles
                    .iter()
                    .find(|p| p.id == id)
                    .ok_or("Configuration no longer exists")?;
                let content = store::download(&p.source).await?;
                let file = self.store.stage(&content)?;
                let mut next = self.state.clone();
                let p = next.profiles.iter_mut().find(|p| p.id == id).unwrap();
                p.file = file;
                p.updated = store::timestamp();
                if next.current.as_ref() == Some(&id) {
                    self.commit(next).await?;
                } else {
                    let mut check = next.clone();
                    check.current = Some(id);
                    self.validate(&check).await?;
                    self.save_state(next)?;
                }
                self.message = "Configuration updated; saved settings retained".into();
            }
            Command::Activate { id } => {
                if !self.state.profiles.iter().any(|p| p.id == id) {
                    return Err("Configuration no longer exists".into());
                }
                let mut next = self.state.clone();
                next.current = Some(id);
                next.desired_running = true;
                self.commit(next).await?;
                self.message = "Configuration active and saved for the next startup".into();
            }
            Command::Remove { id } => {
                if self.state.current.as_ref() == Some(&id) {
                    return Err(
                        "Switch to another configuration before removing the active one".into(),
                    );
                }
                let mut next = self.state.clone();
                next.profiles.retain(|p| p.id != id);
                self.save_state(next)?;
                self.message = "Configuration removed".into();
            }
            Command::Start => {
                if self.child.is_none() {
                    let mut next = self.state.clone();
                    next.desired_running = true;
                    self.commit(next).await?;
                }
                self.message = "Managed core running; quitting the TUI leaves it running".into();
            }
            Command::Stop => {
                let mut next = self.state.clone();
                next.desired_running = false;
                self.save_state(next)?;
                self.stop_child().await?;
                self.message = "Managed core stopped; external cores were not changed".into();
            }
            Command::Restart => {
                if self.state.current.is_none() {
                    return Err("Select a managed configuration first".into());
                }
                self.stop_child().await?;
                let mut next = self.state.clone();
                next.desired_running = true;
                self.commit(next).await?;
                self.message = "Managed core restarted from saved configuration".into();
            }
            Command::Reload => {
                self.commit(self.state.clone()).await?;
                self.message = "Saved managed configuration reloaded".into();
            }
            Command::Setting {
                path,
                expected,
                value,
            } => {
                let field = CORE
                    .iter()
                    .chain(TUN)
                    .find(|f| f.path == path)
                    .ok_or("Unsupported persistent setting")?;
                let parsed = field.parse(&crate::backend::settings::value_text(&value))?;
                if parsed != value {
                    return Err("Invalid persistent setting value".into());
                }
                if self.child.is_none() {
                    return Err("Start the managed core before editing runtime settings".into());
                }
                let current = core_get(&self.backend(), "/configs").await?;
                if !field.same(current.pointer(&path), &expected) {
                    return Err("Setting changed elsewhere; refresh before saving".into());
                }
                let mut next = self.state.clone();
                let yaml_path = if path == "/sniffing" {
                    "/sniffer/enable"
                } else {
                    &path
                };
                let parts: Vec<_> = yaml_path.trim_start_matches('/').split('/').collect();
                if parts.len() == 2 {
                    if !next.overrides[parts[0]].is_object() {
                        next.overrides[parts[0]] = json!({});
                    }
                    next.overrides[parts[0]][parts[1]] = value.clone();
                } else {
                    next.overrides[parts[0]] = value.clone();
                }
                self.commit(next).await?;
                let actual = core_get(&self.backend(), "/configs").await?;
                if !field.same(actual.pointer(&path), &value) {
                    return Err(
                        "Setting saved, but core readback differs; inspect the current value"
                            .into(),
                    );
                }
                self.message =
                    "Applied and saved · survives core restart and subscription updates".into();
            }
        }
        Ok(())
    }
}
fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|s| s.local_addr())
        .map(|a| a.port())
        .map_err(|_| "Cannot allocate a private port".into())
}
fn core_command(store: &ManagedStore, state: &State) -> Process {
    let mut c = Process::new(&state.binary);
    #[cfg(windows)]
    c.creation_flags(0x08000000); // CREATE_NO_WINDOW for the core and configuration validator.
    c.arg("-d")
        .arg(store.root.join("core"))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .env("SAFE_PATHS", store.root.join("core"));
    for key in [
        "CLASH_CONFIG_STRING",
        "CLASH_OVERRIDE_EXTERNAL_UI_DIR",
        "CLASH_OVERRIDE_EXTERNAL_CONTROLLER",
        "CLASH_OVERRIDE_EXTERNAL_CONTROLLER_TLS",
        "CLASH_OVERRIDE_EXTERNAL_CONTROLLER_UNIX",
        "CLASH_OVERRIDE_EXTERNAL_CONTROLLER_PIPE",
        "CLASH_OVERRIDE_SECRET",
        "CLASH_POST_UP",
        "CLASH_POST_DOWN",
    ] {
        c.env_remove(key);
    }
    c
}
async fn core_get(backend: &Backend, path: &str) -> Result<Value, String> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|_| "Cannot create core client")?
        .get(format!("{}{path}", backend.address()))
        .bearer_auth(&backend.secret)
        .send()
        .await
        .map_err(|_| "Managed core is unavailable")?
        .error_for_status()
        .map_err(|_| "Managed core rejected readback")?
        .json()
        .await
        .map_err(|_| "Invalid managed core response".into())
}
async fn reload(backend: &Backend, path: &std::path::Path) -> Result<(), String> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| "Cannot create core client")?
        .put(format!("{}/configs?force=true", backend.address()))
        .bearer_auth(&backend.secret)
        .json(&json!({"path":path}))
        .send()
        .await
        .map_err(|_| "Managed configuration apply outcome is unknown")?
        .error_for_status()
        .map_err(|_| "Managed core rejected configuration")?;
    Ok(())
}
#[derive(Clone)]
struct Service {
    manager: Arc<Mutex<Manager>>,
    token: String,
}
async fn handle(
    AxumState(service): AxumState<Service>,
    headers: HeaderMap,
    Json(command): Json<Command>,
) -> Result<Json<Reply>, StatusCode> {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some(&format!("Bearer {}", service.token))
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut manager = service.manager.lock().await;
    let inspect_startup = !matches!(command, Command::Ready);
    let error = manager.command(command).await.err();
    Ok(Json(Reply {
        status: manager.status(inspect_startup).await,
        error,
    }))
}
pub async fn serve(root: PathBuf) -> Result<(), String> {
    let root = ManagedStore::prepare(&root)?;
    let lock = store::private_file(&root.join("controller.lock"))?;
    lock.try_lock()
        .map_err(|_| "A managed controller already owns this directory")?;
    let (store, state) = ManagedStore::open(root.clone())?;
    let mut manager = Manager {
        store,
        state,
        child: None,
        log: None,
        message: "Choose an executable, then import a configuration".into(),
    };
    if manager.state.desired_running {
        if let Err(error) = manager.command(Command::Start).await {
            manager.message = error;
        }
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|_| "Cannot bind managed controller")?;
    let endpoint = Endpoint {
        port: listener
            .local_addr()
            .map_err(|_| "Cannot locate controller")?
            .port(),
        token: uuid::Uuid::new_v4().to_string(),
    };
    store::atomic(
        &root.join("controller.json"),
        &serde_json::to_vec(&endpoint).unwrap(),
    )?;
    let service = Service {
        manager: Arc::new(Mutex::new(manager)),
        token: endpoint.token,
    };
    let app = Router::new()
        .route("/command", post(handle))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(service.clone());
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    let _ = service.manager.lock().await.stop_child().await;
    let _ = std::fs::remove_file(root.join("controller.json"));
    drop(lock);
    result.map_err(|_| "Managed controller stopped unexpectedly".into())
}
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {_=signal.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn manager() -> (tempfile::TempDir, Manager, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = ManagedStore::prepare(&dir.path().join("managed")).unwrap();
        let (store, mut state) = ManagedStore::open(root.clone()).unwrap();
        let binary = root.join("validator");
        fs::write(&binary, "#!/bin/sh\n[ \"$3\" = '-t' ] || exit 1\nprintf 'check\\n' >> \"$(dirname \"$0\")/validations\"\ncase \"$(cat \"$5\")\" in *reject_me*) exit 1 ;; esac\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        state.binary = binary.to_string_lossy().into();
        state.api_port = free_port().unwrap();
        let source = dir.path().join("source.yaml");
        fs::write(&source, "mode: rule\nrules: ['MATCH,DIRECT']\n").unwrap();
        (
            dir,
            Manager {
                store,
                state,
                child: None,
                log: None,
                message: String::new(),
            },
            source,
        )
    }
    async fn import(m: &mut Manager, source: &std::path::Path, name: &str) -> String {
        m.command(Command::Import {
            name: name.into(),
            source: super::super::Source::File(source.to_owned()),
        })
        .await
        .unwrap();
        m.state.profiles.last().unwrap().id.clone()
    }
    fn checks(m: &Manager) -> usize {
        fs::read_to_string(m.store.root.join("validations"))
            .unwrap()
            .lines()
            .count()
    }
    #[tokio::test]
    async fn login_startup_rejects_shell_dependent_core_paths_without_stopping_core() {
        let (_dir, mut m, _) = manager();
        m.state.binary = "mihomo".into();
        m.child = Some(
            Process::new("/bin/sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        );
        let pid = m.child.as_ref().unwrap().id();
        let before = serde_json::to_value(&m.state).unwrap();
        assert!(m
            .execute(Command::Autostart { enabled: true })
            .await
            .unwrap_err()
            .contains("absolute"));
        assert_eq!(m.child.as_ref().unwrap().id(), pid);
        assert!(m.child.as_mut().unwrap().try_wait().unwrap().is_none());
        assert_eq!(serde_json::to_value(&m.state).unwrap(), before);
        m.stop_child().await.unwrap();
    }
    #[tokio::test]
    async fn refresh_validates_once_and_inactive_profile_never_rewrites_active_yaml() {
        let (_dir, mut m, source) = manager();
        let first = import(&mut m, &source, "active").await;
        let second = import(&mut m, &source, "inactive").await;
        m.state.current = Some(first.clone());
        m.commit(m.state.clone()).await.unwrap();
        let before = checks(&m);
        fs::write(&source, "mode: global\nrules: ['MATCH,DIRECT']\n").unwrap();
        m.command(Command::Refresh { id: first }).await.unwrap();
        assert_eq!(checks(&m) - before, 1);
        let active = fs::read(m.store.active()).unwrap();
        // Make the active source unreadable; an inactive refresh must not consult it.
        fs::remove_file(
            m.store
                .root
                .join("profiles")
                .join(&m.state.profiles[0].file),
        )
        .unwrap();
        fs::write(&source, "mode: direct\nrules: ['MATCH,DIRECT']\n").unwrap();
        let before = checks(&m);
        m.command(Command::Refresh { id: second }).await.unwrap();
        assert_eq!(checks(&m) - before, 1);
        assert_eq!(fs::read(m.store.active()).unwrap(), active);
    }
    #[tokio::test]
    async fn refresh_failures_keep_previous_profile_and_restore_active_configuration() {
        let (_dir, mut m, source) = manager();
        let id = import(&mut m, &source, "active").await;
        m.state.current = Some(id.clone());
        m.commit(m.state.clone()).await.unwrap();
        let active = fs::read(m.store.active()).unwrap();
        let original = m.state.profiles[0].file.clone();
        for content in ["a: [", "mode: rule\nreject_me: true\n"] {
            fs::write(&source, content).unwrap();
            assert!(m
                .command(Command::Refresh { id: id.clone() })
                .await
                .is_err());
            assert_eq!(m.state.profiles[0].file, original);
            assert_eq!(fs::read(m.store.active()).unwrap(), active);
            assert_eq!(
                fs::read_dir(m.store.root.join("profiles")).unwrap().count(),
                1
            );
        }
        fs::remove_file(&source).unwrap();
        assert!(m
            .command(Command::Refresh { id: id.clone() })
            .await
            .is_err());
        assert_eq!(m.state.profiles[0].file, original);
        fs::write(&source, "mode: global\nrules: ['MATCH,DIRECT']\n").unwrap();
        let state_path = m.store.root.join("state.json");
        let saved = fs::read(&state_path).unwrap();
        fs::remove_file(&state_path).unwrap();
        fs::create_dir(&state_path).unwrap();
        let error = m
            .command(Command::Refresh { id: id.clone() })
            .await
            .unwrap_err();
        assert!(error.contains("previous configuration restored"), "{error}");
        assert_eq!(m.state.profiles[0].file, original);
        assert_eq!(fs::read(m.store.active()).unwrap(), active);
        fs::remove_dir(&state_path).unwrap();
        fs::write(&state_path, saved).unwrap();
        // Validation succeeds, but this disposable executable refuses to start a core.
        m.state.desired_running = true;
        let error = m.command(Command::Refresh { id }).await.unwrap_err();
        assert!(error.contains("previous configuration restored"), "{error}");
        assert_eq!(m.state.profiles[0].file, original);
        assert_eq!(fs::read(m.store.active()).unwrap(), active);
        assert!(m.child.is_none());
    }
}
