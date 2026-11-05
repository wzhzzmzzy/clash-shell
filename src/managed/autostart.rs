//! Login startup is OS state, not a second copy of the managed configuration.
#[cfg(not(any(target_os = "linux", windows)))]
use std::path::Path;

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) fn status(_root: &Path) -> Result<bool, String> {
    Err("Login startup is supported on macOS, Linux and Windows".into())
}
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) fn set(_root: &Path, _enabled: bool) -> Result<(), String> {
    Err("Login startup is supported on macOS, Linux and Windows".into())
}

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "linux")]
pub(super) use linux::{set, status};

#[cfg(any(windows, test))]
mod windows;
#[cfg(windows)]
pub(super) use windows::{set, status};

#[cfg(target_os = "macos")]
pub(super) use macos::{set, status};

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::managed::store;
    use serde_json::{json, Value};
    use std::{fs, path::PathBuf, process::Command};

    const LABEL: &str = "local.clash-shell.managed";

    struct Agent {
        file: PathBuf,
        root: PathBuf,
        executable: PathBuf,
    }
    impl Agent {
        fn current(root: &Path) -> Result<Self, String> {
            let home =
                directories::BaseDirs::new().ok_or("Cannot locate the user home directory")?;
            Ok(Self {
                file: home
                    .home_dir()
                    .join("Library/LaunchAgents")
                    .join(format!("{LABEL}.plist")),
                root: root
                    .canonicalize()
                    .map_err(|_| "Cannot locate the managed directory")?,
                executable: std::env::current_exe()
                    .map_err(|_| "Cannot locate clash-shell executable")?,
            })
        }
        fn read(&self) -> Result<Option<Value>, String> {
            match fs::symlink_metadata(&self.file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Ok(m) if m.file_type().is_symlink() => {
                    return Err("Login startup file is a symlink; original preserved".into())
                }
                Err(_) => return Err("Cannot read login startup file".into()),
                _ => {}
            }
            let output = Command::new("/usr/bin/plutil")
                .args(["-convert", "json", "-o", "-"])
                .arg(&self.file)
                .output()
                .map_err(|_| "Cannot inspect login startup file")?;
            let data: Value = serde_json::from_slice(&output.stdout)
                .map_err(|_| "Invalid login startup file; original preserved")?;
            let args = data["ProgramArguments"]
                .as_array()
                .ok_or("Invalid login startup command")?;
            if !output.status.success()
                || data["Label"] != LABEL
                || args.len() != 3
                || args[0].as_str().map(Path::new) != Some(self.executable.as_path())
                || args[1] != "--managed-daemon"
                || args[2].as_str().map(Path::new) != Some(self.root.as_path())
            {
                return Err(
                    "Login startup belongs to another configuration; original preserved".into(),
                );
            }
            Ok(Some(data))
        }
        fn write(&self, previous: Option<Value>) -> Result<(), String> {
            let mut data = previous.unwrap_or_else(|| {
                json!({
                    "Label": LABEL, "KeepAlive": true, "ThrottleInterval": 10,
                    "ProcessType": "Background", "Umask": 63,
                    "StandardOutPath": self.root.join("launchd.stdout.log"),
                    "StandardErrorPath": self.root.join("launchd.stderr.log"),
                })
            });
            data["ProgramArguments"] = json!([self.executable, "--managed-daemon", self.root]);
            data["WorkingDirectory"] = json!(self.root);
            data["RunAtLoad"] = json!(true);
            let draft = tempfile::NamedTempFile::new_in(self.file.parent().unwrap())
                .map_err(|_| "Cannot prepare login startup file")?;
            fs::write(draft.path(), serde_json::to_vec(&data).unwrap())
                .map_err(|_| "Cannot write login startup file")?;
            let result = Command::new("/usr/bin/plutil")
                .args(["-convert", "xml1"])
                .arg(draft.path())
                .output()
                .map_err(|_| "Cannot generate login startup file")?;
            if !result.status.success() {
                return Err("Cannot generate login startup file".into());
            }
            draft
                .as_file()
                .sync_all()
                .map_err(|_| "Cannot sync login startup file")?;
            draft
                .persist(&self.file)
                .map_err(|_| "Cannot save login startup file")?;
            Ok(())
        }
    }

    pub(crate) fn status(root: &Path) -> Result<bool, String> {
        let agent = Agent::current(root)?;
        let Some(data) = agent.read()? else {
            return Ok(false);
        };
        let output = Command::new("/bin/launchctl")
            .args(["print-disabled", &domain()])
            .output()
            .map_err(|_| "Cannot read login startup status")?;
        if !output.status.success() {
            return Err("Cannot read login startup status".into());
        }
        Ok(data["RunAtLoad"] == true && !job_disabled(&String::from_utf8_lossy(&output.stdout))?)
    }
    fn job_disabled(output: &str) -> Result<bool, String> {
        let name = format!("\"{LABEL}\"");
        for line in output.lines() {
            if let Some((key, value)) = line.split_once("=>") {
                if key.trim() == name {
                    return match value.trim().trim_end_matches(',') {
                        "true" | "disabled" => Ok(true),
                        "false" | "enabled" => Ok(false),
                        _ => Err("Unrecognized login startup status".into()),
                    };
                }
            }
        }
        Ok(false)
    }
    fn domain() -> String {
        format!("gui/{}", unsafe { libc::getuid() })
    }

    pub(crate) fn set(root: &Path, enabled: bool) -> Result<(), String> {
        let agent = Agent::current(root)?;
        let parent = agent.file.parent().unwrap();
        fs::create_dir_all(parent).map_err(|_| "Cannot create login startup directory")?;
        let lock = store::private_file(&parent.join(".clash-shell-autostart.lock"))?;
        lock.try_lock()
            .map_err(|_| "Login startup is being changed; refresh and retry")?;
        let previous = agent.read()?;
        if enabled {
            let original = fs::read(&agent.file).ok();
            agent.write(previous)?;
            // Enabling this job does not launch a duplicate of the currently running controller.
            let output = Command::new("/bin/launchctl")
                .args(["enable", &format!("{}/{LABEL}", domain())])
                .output();
            if !output.is_ok_and(|o| o.status.success()) {
                match original {
                    Some(bytes) => store::atomic(&agent.file, &bytes)?,
                    None => fs::remove_file(&agent.file)
                        .map_err(|_| "Cannot restore login startup file")?,
                }
                return Err("Cannot enable login startup; previous file restored".into());
            }
        } else if previous.is_some() {
            // Disable the next login without booting out the running controller or losing its plist.
            let output = Command::new("/bin/launchctl")
                .args(["disable", &format!("{}/{LABEL}", domain())])
                .output()
                .map_err(|_| "Cannot disable login startup")?;
            if !output.status.success() {
                return Err("Cannot disable login startup".into());
            }
        }
        if status(root)? != enabled {
            return Err("Login startup readback differs; refresh to inspect it".into());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn reads_boolean_and_named_launchctl_overrides() {
            for value in ["true", "disabled"] {
                assert!(job_disabled(&format!("{{\n  \"{LABEL}\" => {value}\n}}")).unwrap());
            }
            for value in ["false", "enabled"] {
                assert!(!job_disabled(&format!("\"{LABEL}\" => {value}")).unwrap());
            }
            assert!(!job_disabled("{\"another.job\" => disabled}").unwrap());
            assert!(job_disabled(&format!("\"{LABEL}\" => unknown")).is_err());
        }
        #[test]
        fn plist_handles_special_paths_preserves_custom_settings_and_rejects_another_root() {
            let temp = tempfile::tempdir().unwrap();
            let a = Agent {
                file: temp.path().join("startup.plist"),
                root: temp.path().join("core & <one>"),
                executable: temp.path().join("shell & <two>"),
            };
            assert!(a.read().unwrap().is_none());
            a.write(Some(json!({"Label":LABEL,"ThrottleInterval":17})))
                .unwrap();
            let data = a.read().unwrap().unwrap();
            assert_eq!(data["ThrottleInterval"], 17);
            assert_eq!(data["ProgramArguments"][0], a.executable.to_str().unwrap());
            assert_eq!(data["RunAtLoad"], true);
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&a.file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let b = Agent {
                root: temp.path().join("different"),
                ..a
            };
            let before = fs::read(&b.file).unwrap();
            assert!(b.read().is_err());
            assert_eq!(fs::read(&b.file).unwrap(), before);
        }
    }
}
