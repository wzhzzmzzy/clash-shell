use reqwest::{header::HeaderValue, Url};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    #[default]
    Info,
    Warning,
    Error,
    Silent,
}
impl LogLevel {
    pub const ALL: [Self; 5] = [
        Self::Debug,
        Self::Info,
        Self::Warning,
        Self::Error,
        Self::Silent,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Silent => "silent",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backend {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub secret: String,
}

impl Default for Backend {
    fn default() -> Self {
        Self {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port: 9090,
            secret: String::new(),
        }
    }
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Backend")
            .field("address", &self.address())
            .field("secret", &"[redacted]")
            .finish()
    }
}

impl Backend {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.scheme = self.scheme.trim().to_ascii_lowercase();
        if !matches!(self.scheme.as_str(), "http" | "https") {
            return Err("Scheme must be http or https".into());
        }
        if self.port == 0 {
            return Err("Port must be between 1 and 65535".into());
        }
        self.host = self
            .host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        if self.host.is_empty()
            || self
                .host
                .chars()
                .any(|c| c.is_whitespace() || "/@?#\\".contains(c))
        {
            return Err("Enter a hostname or IP address without a URL path".into());
        }
        let url = Url::parse(&self.address()).map_err(|_| "Invalid hostname or IP address")?;
        self.host = url
            .host_str()
            .ok_or("Host is required")?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        self.authorization()?;
        Ok(self)
    }

    pub fn address(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{}://{}:{}", self.scheme, host, self.port)
    }

    pub fn same_target(&self, other: &Self) -> bool {
        self.scheme == other.scheme && self.host == other.host && self.port == other.port
    }

    pub fn url(&self, path: &str, websocket: bool) -> Result<Url, String> {
        let mut url = Url::parse(&self.address()).map_err(|_| "Invalid backend address")?;
        url.set_path(path);
        if websocket {
            url.set_scheme(if self.scheme == "https" { "wss" } else { "ws" })
                .map_err(|_| "Invalid scheme")?;
        }
        Ok(url)
    }

    pub fn authorization(&self) -> Result<Option<HeaderValue>, String> {
        if self.secret.is_empty() {
            return Ok(None);
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {}", self.secret))
            .map_err(|_| "Secret contains invalid header characters")?;
        value.set_sensitive(true);
        Ok(Some(value))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub label: String,
    pub backend: Backend,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingPreferences {
    pub test_url: String,
    pub timeout_ms: u32,
    pub close_related: bool,
}
impl Default for RoutingPreferences {
    fn default() -> Self {
        Self {
            test_url: "https://www.gstatic.com/generate_204".into(),
            timeout_ms: 5000,
            close_related: true,
        }
    }
}
impl RoutingPreferences {
    pub fn validate(&self) -> Result<(), String> {
        let url = Url::parse(&self.test_url).map_err(|_| "Invalid test URL")?;
        if self.test_url.chars().any(char::is_control)
            || !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || !(1..=32767).contains(&self.timeout_ms)
        {
            return Err(
                "Use an HTTP(S) test URL without credentials and a timeout of 1–32767 ms".into(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorScheme {
    #[default]
    Catppuccin,
    Monokai,
}
impl ColorScheme {
    pub const ALL: [Self; 2] = [Self::Catppuccin, Self::Monokai];
    pub fn label(self) -> &'static str {
        match self {
            Self::Catppuccin => "Catppuccin Mocha",
            Self::Monokai => "Monokai",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub managed_root: Option<PathBuf>,
    pub profiles: Vec<Profile>,
    pub last_profile: Option<String>,
    #[serde(default)]
    pub log_level: LogLevel,
    #[serde(default)]
    pub routing: RoutingPreferences,
    #[serde(default)]
    pub color_scheme: ColorScheme,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            managed_root: None,
            profiles: Vec::new(),
            last_profile: None,
            log_level: LogLevel::default(),
            routing: RoutingPreferences::default(),
            color_scheme: ColorScheme::default(),
        }
    }
}
impl Config {
    pub fn last(&self) -> Option<&Profile> {
        self.last_profile
            .as_ref()
            .and_then(|id| self.profiles.iter().find(|p| &p.id == id))
    }
    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("Unsupported configuration version; original file preserved".into());
        }
        self.routing.validate()?;
        let mut ids = std::collections::HashSet::new();
        for p in &self.profiles {
            if p.id.is_empty()
                || !ids.insert(&p.id)
                || p.label.trim().is_empty()
                || p.label.chars().any(char::is_control)
            {
                return Err("Invalid or duplicate backend profile; original file preserved".into());
            }
            if p.backend.clone().normalized()? != p.backend {
                return Err("Invalid backend profile address; original file preserved".into());
            }
        }
        if self.last_profile.is_some() && self.last().is_none() {
            return Err("Last backend profile is missing; original file preserved".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub enum Change {
    Managed {
        original: Option<PathBuf>,
        updated: Option<PathBuf>,
    },
    ColorScheme {
        original: ColorScheme,
        updated: ColorScheme,
    },
    Routing {
        original: RoutingPreferences,
        updated: RoutingPreferences,
    },
    LogLevel {
        original: LogLevel,
        updated: LogLevel,
    },
    Upsert {
        original: Option<Profile>,
        updated: Box<Profile>,
        previous_last: Option<String>,
    },
    Select {
        original: Option<String>,
        id: String,
    },
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
    pub fn default_path() -> Result<PathBuf, String> {
        directories::ProjectDirs::from("", "", "clash-shell")
            .map(|p| p.config_dir().join("config.json"))
            .ok_or_else(|| "Cannot find the user configuration directory; pass --config".into())
    }
    pub fn load(&self) -> Result<Config, String> {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(format!("Cannot read configuration ({})", e.kind())),
        };
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Cannot read configuration")?;
        if bytes.len() > 1024 * 1024 {
            return Err("Configuration is too large; original file preserved".into());
        }
        let config: Config = serde_json::from_slice(&bytes)
            .map_err(|_| "Invalid configuration JSON; original file preserved")?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, change: Change) -> Result<Config, String> {
        self.save_guarded(change, None, &AtomicBool::new(false))
    }

    pub fn save_guarded(
        &self,
        change: Change,
        validated: Option<&Backend>,
        cancelled: &AtomicBool,
    ) -> Result<Config, String> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dirs.mode(0o700);
        }
        dirs.create(parent)
            .map_err(|_| "Cannot create configuration directory")?;
        let mut lock_path = self.path.as_os_str().to_os_string();
        lock_path.push(".lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options
            .open(PathBuf::from(lock_path))
            .map_err(|_| "Cannot open configuration lock")?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err("Connection cancelled; draft preserved".into());
            }
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(
                        "Configuration is busy; retry after the other instance finishes".into(),
                    )
                }
                Err(TryLockError::Error(_)) => return Err("Cannot lock configuration".into()),
            }
        }
        let mut latest = self.load()?;
        match change {
            Change::Managed { original, updated } => {
                merge(&mut latest.managed_root, &original, &updated)?
            }
            Change::ColorScheme { original, updated } => {
                merge(&mut latest.color_scheme, &original, &updated)?
            }
            Change::Routing { original, updated } => {
                merge(
                    &mut latest.routing.test_url,
                    &original.test_url,
                    &updated.test_url,
                )?;
                merge(
                    &mut latest.routing.timeout_ms,
                    &original.timeout_ms,
                    &updated.timeout_ms,
                )?;
                merge(
                    &mut latest.routing.close_related,
                    &original.close_related,
                    &updated.close_related,
                )?;
            }
            Change::LogLevel { original, updated } => {
                merge(&mut latest.log_level, &original, &updated)?
            }
            Change::Upsert {
                original,
                updated,
                previous_last,
            } => {
                let current = latest.profiles.iter_mut().find(|p| p.id == updated.id);
                match (original, current) {
                    (Some(base), Some(current)) => {
                        merge(&mut current.label, &base.label, &updated.label)?;
                        merge(
                            &mut current.backend.scheme,
                            &base.backend.scheme,
                            &updated.backend.scheme,
                        )?;
                        merge(
                            &mut current.backend.host,
                            &base.backend.host,
                            &updated.backend.host,
                        )?;
                        merge(
                            &mut current.backend.port,
                            &base.backend.port,
                            &updated.backend.port,
                        )?;
                        merge(
                            &mut current.backend.secret,
                            &base.backend.secret,
                            &updated.backend.secret,
                        )?;
                    }
                    (Some(_), None) => {
                        return Err(
                            "This profile was removed by another instance; draft preserved".into(),
                        )
                    }
                    (None, Some(_)) => return Err("Profile ID conflict; draft preserved".into()),
                    (None, None) => latest.profiles.push((*updated).clone()),
                }
                merge(&mut latest.last_profile, &previous_last, &Some(updated.id))?;
                latest.managed_root = None;
            }
            Change::Select { original, id } => {
                if !latest.profiles.iter().any(|p| p.id == id) {
                    return Err("Selected profile was removed by another instance".into());
                }
                merge(&mut latest.last_profile, &original, &Some(id))?;
                latest.managed_root = None;
            }
        }
        latest.validate()?;
        if validated.is_some_and(|backend| latest.last().is_none_or(|p| &p.backend != backend)) {
            return Err("Backend address or credentials changed during validation; reopen the profile before retrying".into());
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|_| "Cannot create temporary configuration")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| "Cannot protect configuration permissions")?;
        }
        serde_json::to_writer_pretty(&mut temp, &latest)
            .map_err(|_| "Cannot encode configuration")?;
        temp.write_all(b"\n")
            .map_err(|_| "Cannot write configuration")?;
        temp.as_file()
            .sync_all()
            .map_err(|_| "Cannot sync configuration")?;
        if cancelled.load(Ordering::Acquire) {
            return Err("Connection cancelled; draft preserved".into());
        }
        temp.persist(&self.path)
            .map_err(|_| "Cannot replace configuration; previous file preserved")?;
        Ok(latest)
    }
}

fn merge<T: Clone + PartialEq>(current: &mut T, original: &T, updated: &T) -> Result<(), String> {
    if original == updated {
        return Ok(());
    }
    if current != original && current != updated {
        return Err("Configuration changed in another instance; draft preserved. Reopen the profile before retrying".into());
    }
    *current = updated.clone();
    Ok(())
}
