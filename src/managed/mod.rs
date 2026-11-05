//! Optional ownership of a separate, local core. External backends never enter this module.
mod daemon;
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
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    Status,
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
            .timeout(Duration::from_secs(if matches!(command, Command::Status) {
                2
            } else {
                100
            }))
            .build()
            .map_err(|_| "Cannot create managed client")?
            .post(format!("http://127.0.0.1:{}/command", self.endpoint.port))
            .bearer_auth(&self.endpoint.token)
            .json(&command)
            .send()
            .await
            .map_err(|_| "Managed controller unavailable; reopen Managed to reconnect")?;
        if !response.status().is_success() {
            return Err("Managed controller rejected the request".into());
        }
        response
            .json()
            .await
            .map_err(|_| "Invalid managed controller response".into())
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
            if let Ok(reply) = client.request(Command::Status).await {
                return Ok((client, reply.status));
            }
        }
        let root = tokio::task::spawn_blocking(move || ManagedStore::prepare(&root))
            .await
            .map_err(|_| "Cannot prepare managed directory")??;
        let log = store::private_file(&root.join("controller.log"))?;
        let mut command = Process::new(executable);
        command
            .arg("--managed-daemon")
            .arg(&root)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|_| "Cannot open controller log")?)
            .stderr(log);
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
                if let Ok(reply) = client.request(Command::Status).await {
                    return Ok((client, reply.status));
                }
            }
            if process.try_wait().ok().flatten().is_some() {
                // A concurrent TUI may have won the directory lock; its endpoint can appear next.
                tokio::time::sleep(Duration::from_millis(200)).await;
                if let Ok(client) = Self::existing(&root) {
                    if let Ok(reply) = client.request(Command::Status).await {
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
