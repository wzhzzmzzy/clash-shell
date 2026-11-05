//! Optional ownership of a separate, local core. External backends never enter this module.
mod autostart;
mod daemon;
mod log;
mod store;

use crate::config::Backend;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
    time::Duration,
};

pub use daemon::serve;
pub use store::{default_root, ManagedStore};

pub async fn run_daemon(root: PathBuf) -> Result<(), String> {
    let root = ManagedStore::prepare(&root)?;
    let log_path = root.join("controller.log");
    let panic_log = log_path.clone();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(mut log) = log::RollingLog::open(panic_log.clone()) {
            let _ = log.write(format!("{info}\n").as_bytes());
        }
    }));
    let result = serve(root).await;
    if let Err(error) = &result {
        if let Ok(mut log) = log::RollingLog::open(log_path) {
            let _ = log.write(format!("{error}\n").as_bytes());
        }
    }
    result
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Source {
    File(PathBuf),
    Url(String),
}
#[derive(Clone, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub id: String,
    pub name: String,
    pub subscription: bool,
    pub updated: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Status {
    pub binary: String,
    pub profiles: Vec<ProfileInfo>,
    pub current: Option<String>,
    pub backend: Option<Backend>,
    pub message: String,
    #[serde(default)]
    pub autostart: Option<bool>,
    #[serde(default)]
    pub autostart_error: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    Status,
    Ready,
    Autostart {
        enabled: bool,
    },
    Binary {
        path: String,
    },
    Import {
        name: String,
        source: Source,
    },
    Refresh {
        id: String,
    },
    Activate {
        id: String,
    },
    Remove {
        id: String,
    },
    Start,
    Stop,
    Restart,
    Reload,
    Setting {
        path: String,
        expected: Value,
        value: Value,
    },
}
#[derive(Serialize, Deserialize)]
pub struct Reply {
    pub status: Status,
    pub error: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    token: String,
}
#[derive(Clone)]
pub struct Client {
    root: PathBuf,
    endpoint: Endpoint,
}
impl Client {
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub async fn request(&self, command: Command) -> Result<Reply, String> {
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(match command {
                Command::Ready => 2,
                Command::Status if !cfg!(windows) => 2,
                // Windows native startup inspection can be slow, especially on ARM64.
                _ => 100,
            }))
            .build()
            .map_err(|_| "Cannot create managed client")?
            .post(format!("http://127.0.0.1:{}/command", self.endpoint.port))
            .bearer_auth(&self.endpoint.token)
            .json(&command)
            .send()
            .await
            .map_err(|_| "Managed controller unavailable; reopen Backend to reconnect")?;
        if !response.status().is_success() {
            return Err("Managed controller rejected the request".into());
        }
        response
            .json()
            .await
            .map_err(|_| "Invalid managed controller response".into())
    }
    async fn ready(&self) -> Result<Reply, String> {
        match self.request(Command::Ready).await {
            Ok(reply) => Ok(reply),
            // Older controllers do not know the lightweight readiness request.
            Err(_) => self.request(Command::Status).await,
        }
    }
    pub fn existing(root: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(root.join("controller.json"))
            .map_err(|_| "Managed controller not running")?;
        let endpoint: Endpoint =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid managed controller record")?;
        if endpoint.port == 0 || uuid::Uuid::parse_str(&endpoint.token).is_err() {
            return Err("Invalid managed controller identity".into());
        }
        Ok(Self {
            root: root.to_owned(),
            endpoint,
        })
    }
    /// Called only after the user chooses managed mode. Never examines external processes.
    pub async fn connect(root: PathBuf, executable: &Path) -> Result<(Self, Status), String> {
        if let Ok(client) = Self::existing(&root) {
            if let Ok(reply) = client.ready().await {
                return Ok((client, reply.status));
            }
        }
        let root = tokio::task::spawn_blocking(move || ManagedStore::prepare(&root))
            .await
            .map_err(|_| "Cannot prepare managed directory")??;
        let mut command = Process::new(executable);
        command
            .arg("--managed-daemon")
            .arg(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // setsid is async-signal-safe; no allocation or locks run in the forked child.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x00000008 | 0x00000200);
        }
        let mut process = command
            .spawn()
            .map_err(|_| "Cannot start managed controller")?;
        for _ in 0..350 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Ok(client) = Self::existing(&root) {
                if let Ok(reply) = client.ready().await {
                    return Ok((client, reply.status));
                }
            }
            if process.try_wait().ok().flatten().is_some() {
                // A concurrent TUI may have won the directory lock; its endpoint can appear next.
                tokio::time::sleep(Duration::from_millis(200)).await;
                if let Ok(client) = Self::existing(&root) {
                    if let Ok(reply) = client.ready().await {
                        return Ok((client, reply.status));
                    }
                }
                return Err(
                    "Managed controller could not start; inspect controller.log in its directory"
                        .into(),
                );
            }
        }
        Err("Managed controller startup timed out; no external core was changed".into())
    }
}
