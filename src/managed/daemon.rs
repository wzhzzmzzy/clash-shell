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
    fn status(&mut self) -> Status {
        if self
            .child
            .as_mut()
            .is_some_and(|c| c.try_wait().ok().flatten().is_some())
        {
            self.child = None;
            self.message = "Managed core stopped unexpectedly; Start to retry".into();
        }
        Status {
            binary: self.state.binary.clone(),
            profiles: self.state.profiles.iter().map(Profile::info).collect(),
            current: self.state.current.clone(),
            backend: self.child.as_ref().map(|_| self.backend()),
            message: self.message.clone(),
        }
    }
    async fn stop_child(&mut self) -> Result<(), String> {
        if let Some(mut child) = self.child.take() {
            child.kill().await.map_err(|_| "Cannot stop owned core")?;
            let _ = child.wait().await;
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
            Ok(Err(_)) => Err("Cannot run Mihomo; set its executable path in Managed".into()),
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
        let log = store::private_file(&self.store.root.join("core.log"))?;
        let child = core_command(&self.store, state)
            .arg("-f")
            .arg(self.store.active())
            .stdout(log.try_clone().map_err(|_| "Cannot open core log")?)
            .stderr(log)
            .spawn()
            .map_err(|_| "Cannot start managed Mihomo executable")?;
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
    async fn commit(&mut self, mut next: State, apply: bool) -> Result<(), String> {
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
            if apply && next.desired_running {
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
            let recovered = if was_running && apply {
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
        self.store.cleanup_sources(&self.state);
        Ok(())
    }
    async fn command(&mut self, command: Command) -> Result<(), String> {
        self.status();
        match command {
            Command::Status => return Ok(()),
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
                self.store.save(&next)?;
                self.state = next;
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
                self.store.save(&next)?;
                self.state = next;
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
                let mut check = next.clone();
                check.current = Some(id.clone());
                self.validate(&check).await?;
                let active = next.current.as_ref() == Some(&id);
                self.commit(next, active).await?;
                self.message = "Configuration updated; saved settings retained".into();
            }
            Command::Activate { id } => {
                if !self.state.profiles.iter().any(|p| p.id == id) {
                    return Err("Configuration no longer exists".into());
                }
                let mut next = self.state.clone();
                next.current = Some(id);
                next.desired_running = true;
                self.commit(next, true).await?;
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
                self.store.save(&next)?;
                self.state = next;
                self.store.cleanup_sources(&self.state);
                self.message = "Configuration removed".into();
            }
            Command::Start => {
                if self.child.is_none() {
                    let mut next = self.state.clone();
                    next.desired_running = true;
                    self.commit(next, true).await?;
                }
                self.message = "Managed core running; quitting the TUI leaves it running".into();
            }
            Command::Stop => {
                let mut next = self.state.clone();
                next.desired_running = false;
                self.store.save(&next)?;
                self.state = next;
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
                self.commit(next, true).await?;
                self.message = "Managed core restarted from saved configuration".into();
            }
            Command::Reload => {
                self.commit(self.state.clone(), true).await?;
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
                self.commit(next, true).await?;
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
    let error = manager.command(command).await.err();
    Ok(Json(Reply {
        status: manager.status(),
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
