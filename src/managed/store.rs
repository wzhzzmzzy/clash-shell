use super::{ProfileInfo, Source};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 8 * 1024 * 1024;
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Profile {
    pub id: String,
    pub name: String,
    pub source: Source,
    pub file: String,
    pub updated: u64,
}
impl Profile {
    pub fn info(&self) -> ProfileInfo {
        ProfileInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            subscription: matches!(self.source, Source::Url(_)),
            updated: self.updated,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub version: u32,
    pub binary: String,
    pub profiles: Vec<Profile>,
    pub current: Option<String>,
    pub overrides: Value,
    pub desired_running: bool,
    pub secret: String,
    pub api_port: u16,
}
impl Default for State {
    fn default() -> Self {
        Self {
            version: 1,
            binary: "mihomo".into(),
            profiles: Vec::new(),
            current: None,
            overrides: json!({"mixed-port":std::net::TcpListener::bind(("127.0.0.1",0)).and_then(|s|s.local_addr()).map(|a|a.port()).unwrap_or(17890),"port":0,"socks-port":0,"redir-port":0,"tproxy-port":0,"allow-lan":false,"bind-address":"127.0.0.1","tun":{"enable":false}}),
            desired_running: false,
            secret: uuid::Uuid::new_v4().to_string(),
            api_port: 0,
        }
    }
}
pub struct ManagedStore {
    pub root: PathBuf,
}
pub fn default_root() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(path.join("clash-shell/managed"));
    }
    directories::BaseDirs::new()
        .map(|d| d.home_dir().join(".config/clash-shell/managed"))
        .ok_or_else(|| "Cannot locate home directory; pass --managed-dir".into())
}
fn directory(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("Managed directories must not be symlinks".into());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|_| "Cannot create managed directory")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Cannot protect managed directory")?;
    }
    Ok(())
}
pub(super) fn private_file(path: &Path) -> Result<File, String> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("Managed files must not be symlinks".into());
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|_| "Cannot open managed file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| "Cannot protect managed file")?;
    }
    Ok(file)
}
pub(super) fn atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing managed directory")?)
            .map_err(|_| "Cannot create managed draft")?;
    temp.write_all(bytes)
        .map_err(|_| "Cannot write managed draft")?;
    temp.as_file()
        .sync_all()
        .map_err(|_| "Cannot sync managed draft")?;
    temp.persist(path)
        .map_err(|_| "Cannot save managed configuration; previous file preserved")?;
    Ok(())
}
impl ManagedStore {
    pub fn prepare(root: &Path) -> Result<PathBuf, String> {
        if root.exists() && !root.join("state.json").exists() {
            for entry in fs::read_dir(root).map_err(|_| "Cannot read managed directory")? {
                let name = entry
                    .map_err(|_| "Cannot read managed directory")?
                    .file_name();
                if !["controller.log", "controller.log.1", "controller.lock"]
                    .iter()
                    .any(|s| name == *s)
                {
                    return Err(
                        "Choose an empty dedicated directory; existing files were not changed"
                            .into(),
                    );
                }
            }
        }
        directory(root)?;
        root.canonicalize()
            .map_err(|_| "Cannot resolve managed directory".into())
    }
    pub(super) fn open(root: PathBuf) -> Result<(Self, State), String> {
        directory(&root.join("profiles"))?;
        directory(&root.join("core"))?;
        let store = Self { root };
        let state = match fs::read(store.root.join("state.json")) {
            Ok(bytes) => {
                if bytes.len() > LIMIT {
                    return Err("Managed state is too large".into());
                }
                let s: State = serde_json::from_slice(&bytes)
                    .map_err(|_| "Invalid managed state; original preserved")?;
                if s.version != 1
                    || !s.overrides.is_object()
                    || s.profiles
                        .iter()
                        .any(|p| uuid::Uuid::parse_str(&p.id).is_err() || !safe_filename(&p.file))
                    || s.current
                        .as_ref()
                        .is_some_and(|id| !s.profiles.iter().any(|p| &p.id == id))
                {
                    return Err("Invalid managed state; original preserved".into());
                }
                s
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let s = State::default();
                store.save(&s)?;
                s
            }
            Err(_) => return Err("Cannot read managed state".into()),
        };
        Ok((store, state))
    }
    pub(super) fn save(&self, state: &State) -> Result<(), String> {
        atomic(
            &self.root.join("state.json"),
            &serde_json::to_vec_pretty(state).map_err(|_| "Cannot encode managed state")?,
        )
    }
    pub(super) fn active(&self) -> PathBuf {
        self.root.join("core/active.yaml")
    }
    pub(super) fn stage(&self, content: &str) -> Result<String, String> {
        parse(content)?;
        let file = format!("{}.yaml", uuid::Uuid::new_v4());
        atomic(&self.root.join("profiles").join(&file), content.as_bytes())?;
        Ok(file)
    }
    pub(super) fn generate(&self, state: &State) -> Result<String, String> {
        let profile = state
            .profiles
            .iter()
            .find(|p| Some(&p.id) == state.current.as_ref())
            .ok_or("Import and select a configuration first")?;
        let content = fs::read_to_string(self.root.join("profiles").join(&profile.file))
            .map_err(|_| "Cannot read managed profile")?;
        let mut config = parse(&content)?;
        merge(&mut config, &state.overrides);
        // Controller ownership cannot be changed by a subscription or by an override.
        for key in [
            "external-controller-tls",
            "external-controller-unix",
            "external-controller-pipe",
            "external-ui",
            "external-ui-url",
            "external-ui-name",
            "tls",
        ] {
            config.as_object_mut().unwrap().remove(key);
        }
        config["external-controller"] = json!(format!("127.0.0.1:{}", state.api_port));
        config["secret"] = json!(state.secret);
        // All provider cache writes belong to this core's home, never the original profile's home.
        for section in ["proxy-providers", "rule-providers"] {
            if let Some(providers) = config.get_mut(section).and_then(Value::as_object_mut) {
                for (i, provider) in providers.values_mut().enumerate() {
                    if provider.get("type").and_then(Value::as_str) == Some("http") {
                        provider["path"] =
                            json!(format!("./providers/{}/{section}-{i}.yaml", profile.id));
                    } else if let Some(path) = provider.get("path").and_then(Value::as_str) {
                        if !safe_relative(path) {
                            return Err(
                                "File provider paths must stay inside the managed core directory"
                                    .into(),
                            );
                        }
                    }
                }
            }
        }
        // Side-effectful routes are opt-in through our saved TUN setting, not a downloaded profile.
        if config.pointer("/tun/enable").and_then(Value::as_bool) != Some(true) {
            config["tun"]["enable"] = json!(false);
        }
        serde_yaml_ng::to_string(&config).map_err(|_| "Cannot generate managed YAML".into())
    }
    pub(super) fn cleanup_sources(&self, state: &State) {
        if let Ok(entries) = fs::read_dir(self.root.join("profiles")) {
            for entry in entries.flatten() {
                let filename = entry.file_name().to_string_lossy().to_string();
                if safe_filename(&filename) && !state.profiles.iter().any(|p| p.file == filename) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
}
fn safe_filename(value: &str) -> bool {
    value
        .strip_suffix(".yaml")
        .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
}
fn safe_relative(value: &str) -> bool {
    !value.is_empty()
        && Path::new(value)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}
pub(super) fn parse(content: &str) -> Result<Value, String> {
    if content.len() > LIMIT {
        return Err("Configuration exceeds 8 MiB".into());
    }
    let mut yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(content)
        .map_err(|_| "Invalid YAML; previous configuration preserved")?;
    yaml.apply_merge().map_err(|_| "Invalid YAML merge")?;
    let value =
        serde_json::to_value(yaml).map_err(|_| "Configuration must use string mapping keys")?;
    if !value.is_object()
        || !["proxies", "proxy-providers", "rules", "rule-providers"]
            .iter()
            .any(|k| value.get(k).is_some())
    {
        return Err(
            "Expected a complete Mihomo configuration, not a node subscription or HTML page".into(),
        );
    }
    Ok(value)
}
pub(super) fn merge(target: &mut Value, patch: &Value) {
    if let Some(fields) = patch.as_object() {
        if !target.is_object() {
            *target = json!({});
        }
        for (k, v) in fields {
            merge(&mut target[k], v);
        }
    } else {
        *target = patch.clone();
    }
}
pub(super) fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub(super) async fn download(source: &Source) -> Result<String, String> {
    match source {
        Source::File(path) => {
            let path = path.clone();
            tokio::task::spawn_blocking(move || {
                use std::io::Read;
                let file =
                    File::open(path).map_err(|_| "Cannot read selected configuration file")?;
                let mut bytes = Vec::new();
                file.take(LIMIT as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "Cannot read selected configuration file")?;
                if bytes.len() > LIMIT {
                    return Err("Configuration exceeds 8 MiB".into());
                }
                String::from_utf8(bytes).map_err(|_| "Configuration must be UTF-8".into())
            })
            .await
            .map_err(|_| "File import failed")?
        }
        Source::Url(value) => {
            let url =
                reqwest::Url::parse(value).map_err(|_| "Enter an HTTP(S) subscription URL")?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err("Use an HTTP(S) subscription URL without user-info credentials".into());
            }
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::custom(|attempt| {
                    if attempt.previous().len() > 5
                        || (attempt
                            .previous()
                            .last()
                            .is_some_and(|u| u.scheme() == "https")
                            && attempt.url().scheme() != "https")
                    {
                        attempt.stop()
                    } else {
                        attempt.follow()
                    }
                }))
                .build()
                .map_err(|_| "Cannot create subscription client")?;
            let mut response = client
                .get(url)
                .header(reqwest::header::USER_AGENT, "clash-shell/0.1")
                .send()
                .await
                .map_err(|_| "Subscription download failed")?;
            if !response.status().is_success() {
                return Err(format!(
                    "Subscription returned HTTP {}",
                    response.status().as_u16()
                ));
            }
            if response.content_length().is_some_and(|n| n > LIMIT as u64) {
                return Err("Subscription exceeds 8 MiB".into());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| "Subscription download interrupted")?
            {
                if bytes.len() + chunk.len() > LIMIT {
                    return Err("Subscription exceeds 8 MiB".into());
                }
                bytes.extend_from_slice(&chunk);
            }
            String::from_utf8(bytes).map_err(|_| "Subscription must be UTF-8".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn managed_generation_preserves_source_and_confines_controller_and_provider_paths() {
        let dir = tempfile::tempdir().unwrap();
        let (store, mut state) = ManagedStore::open(dir.path().to_owned()).unwrap();
        let raw="mode: rule\nexternal-controller: 0.0.0.0:9090\nexternal-controller-unix: /tmp/external.sock\nsecret: downloaded-secret\ntun:\n  enable: true\nproxy-providers:\n  remote:\n    type: http\n    url: https://example.test/config\n    path: /tmp/external-provider.yaml\nrules: [MATCH,DIRECT]\n";
        let file = store.stage(raw).unwrap();
        state.profiles.push(Profile {
            id: uuid::Uuid::new_v4().to_string(),
            name: "One".into(),
            source: Source::Url("https://example.test/config".into()),
            file: file.clone(),
            updated: 0,
        });
        state.current = Some(state.profiles[0].id.clone());
        state.api_port = 45123;
        state.overrides["mode"] = json!("global");
        let result = parse(&store.generate(&state).unwrap()).unwrap();
        assert_eq!(result["mode"], "global");
        assert_eq!(result["tun"]["enable"], false);
        assert_eq!(result["external-controller"], "127.0.0.1:45123");
        assert_eq!(result["secret"], state.secret);
        assert!(result.get("external-controller-unix").is_none());
        assert!(result["proxy-providers"]["remote"]["path"]
            .as_str()
            .unwrap()
            .starts_with("./providers/"));
        assert_eq!(
            fs::read_to_string(store.root.join("profiles").join(file)).unwrap(),
            raw
        );
    }
    #[test]
    fn rejects_existing_unowned_directory_invalid_yaml_and_escaping_file_provider() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("config.yaml"), "unrelated").unwrap();
        assert!(ManagedStore::prepare(dir.path()).is_err());
        assert_eq!(
            fs::read_to_string(dir.path().join("config.yaml")).unwrap(),
            "unrelated"
        );
        for value in ["<html>login</html>", "a: [", "proxies: []\nproxies: []"] {
            assert!(parse(value).is_err());
        }
        assert!(!safe_relative("../other/config.yaml"));
        assert!(!safe_relative("/etc/config.yaml"));
        assert!(safe_relative("providers/local.yaml"));
    }
}
