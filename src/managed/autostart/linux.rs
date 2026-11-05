#[cfg(any(target_os = "linux", test))]
use crate::managed::store;
#[cfg(target_os = "linux")]
use std::process::{Command, Output};
use std::{
    fs,
    path::{Path, PathBuf},
};

const UNIT: &str = "clash-shell-managed.service";

struct Service {
    file: PathBuf,
    executable: PathBuf,
    root: PathBuf,
}

impl Service {
    #[cfg(target_os = "linux")]
    fn current(root: &Path) -> Result<Self, String> {
        let home = directories::BaseDirs::new().ok_or("Cannot locate the user home directory")?;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.home_dir().join(".config"));
        Ok(Self {
            file: config.join("systemd/user").join(UNIT),
            root: root
                .canonicalize()
                .map_err(|_| "Cannot locate the managed directory")?,
            executable: std::env::current_exe()
                .map_err(|_| "Cannot locate clash-shell executable")?,
        })
    }

    fn definition(&self) -> Result<String, String> {
        let executable = quote(&self.executable)?;
        let root = quote(&self.root)?;
        // env accepts executable names rejected by systemd; ':' and '%%' prevent path expansion.
        Ok(format!("# Managed by clash-shell\n[Unit]\nDescription=clash-shell managed core\n\n[Service]\nType=simple\nExecStart=:/usr/bin/env -- {executable} --managed-daemon {root}\nRestart=on-failure\nRestartSec=10\nKillMode=mixed\nTimeoutStopSec=30\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"))
    }

    fn read(&self) -> Result<Option<String>, String> {
        match fs::symlink_metadata(&self.file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.file_type().is_symlink() => {
                return Err("Login startup file is a symlink; original preserved".into())
            }
            Err(_) => return Err("Cannot read login startup file".into()),
            _ => {}
        }
        let text = fs::read_to_string(&self.file).map_err(|_| "Cannot read login startup file")?;
        if text != self.definition()? {
            return Err(
                "Login startup belongs to another configuration or was edited; original preserved"
                    .into(),
            );
        }
        Ok(Some(text))
    }

    #[cfg(target_os = "linux")]
    fn systemctl(&self, args: &[&str], unit: bool) -> Result<Output, String> {
        let mut command = Command::new("systemctl");
        command
            .args(["--user", "--no-pager"])
            .args(args)
            .env("LC_ALL", "C");
        if unit {
            command
                .arg("--")
                .arg(self.file.file_name().ok_or("Invalid login startup file")?);
        }
        command
            .output()
            .map_err(|_| "Login startup needs systemd and an active user session".into())
    }

    #[cfg(target_os = "linux")]
    fn status(&self) -> Result<bool, String> {
        let exists = self.read()?.is_some();
        let output = self.systemctl(
            &[
                "show",
                "--all",
                "--property=LoadState,FragmentPath,DropInPaths,UnitFileState",
            ],
            true,
        )?;
        let text = String::from_utf8_lossy(&output.stdout);
        unit_status(&text, output.status.success(), &self.file, exists)
    }

    #[cfg(target_os = "linux")]
    fn set(&self, enabled: bool) -> Result<(), String> {
        let parent = self.file.parent().ok_or("Invalid login startup file")?;
        fs::create_dir_all(parent).map_err(|_| "Cannot create login startup directory")?;
        let lock = store::private_file(&parent.join(".clash-shell-autostart.lock"))?;
        lock.try_lock()
            .map_err(|_| "Login startup is being changed; refresh and retry")?;
        self.status()?; // Check the manager and reject system-wide overrides before writing.
        let created = self.read()?.is_none();
        if created && !enabled {
            return Ok(());
        }
        if created {
            store::atomic(&self.file, self.definition()?.as_bytes())?;
        }
        let result = (|| {
            if !self.systemctl(&["daemon-reload"], false)?.status.success() {
                return Err("Cannot reload the systemd user configuration".into());
            }
            // No --now: changing login startup must not start/stop the current controller.
            if !self
                .systemctl(&[if enabled { "enable" } else { "disable" }], true)?
                .status
                .success()
            {
                return Err("Cannot change login startup in the systemd user manager".into());
            }
            if self.status()? != enabled {
                return Err("Login startup readback differs; refresh to inspect it".into());
            }
            Ok(())
        })();
        if result.is_err() && created && self.read()?.is_some() {
            let _ = self.systemctl(&["disable"], true);
            fs::remove_file(&self.file).map_err(|_| "Cannot restore login startup file")?;
            let _ = self.systemctl(&["daemon-reload"], false);
        }
        result
    }
}

fn quote(path: &Path) -> Result<String, String> {
    let value = path
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or("Login startup needs UTF-8 paths without control characters")?;
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    ))
}

fn unit_status(text: &str, success: bool, file: &Path, exists: bool) -> Result<bool, String> {
    let field = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
    if !success && field("LoadState=") != Some("not-found") {
        return Err("Login startup needs systemd and an active user session".into());
    }
    if field("LoadState=") == Some("not-found") && !exists {
        return Ok(false);
    }
    let fragment = field("FragmentPath=")
        .filter(|p| !p.is_empty())
        .map(Path::new);
    if !exists
        || fragment.and_then(|p| p.canonicalize().ok()) != file.canonicalize().ok()
        || !matches!(field("DropInPaths="), Some(""))
    {
        return Err(
            "Login startup is overridden or belongs to another configuration; original preserved"
                .into(),
        );
    }
    if field("LoadState=") != Some("loaded") {
        return Err("Systemd could not load the login startup service".into());
    }
    match field("UnitFileState=") {
        Some("enabled") => Ok(true),
        Some("disabled") => Ok(false),
        _ => Err("Login startup is masked or has an unsupported systemd state".into()),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn status(root: &Path) -> Result<bool, String> {
    Service::current(root)?.status()
}
#[cfg(target_os = "linux")]
pub(crate) fn set(root: &Path, enabled: bool) -> Result<(), String> {
    Service::current(root)?.set(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_paths_do_not_expand_variables_specifiers_or_quotes() {
        let service = Service {
            file: PathBuf::new(),
            executable: PathBuf::from("/opt/我的 $HOME %n \"app\"/clash-shell"),
            root: PathBuf::from("/tmp/config \\ root"),
        };
        let unit = service.definition().unwrap();
        assert!(unit.contains("ExecStart=:/usr/bin/env -- \"/opt/我的 $HOME %%n \\\"app\\\"/clash-shell\" --managed-daemon \"/tmp/config \\\\ root\""));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(quote(Path::new("/tmp/injected\nExecStart=/bin/false")).is_err());
    }

    #[test]
    fn service_readback_distinguishes_disabled_unavailable_and_foreign_units() {
        let temp = tempfile::tempdir().unwrap();
        let service = Service {
            file: temp.path().join(UNIT),
            executable: PathBuf::from("/opt/clash-shell"),
            root: temp.path().to_owned(),
        };
        assert!(service.read().unwrap().is_none());
        assert!(!unit_status("LoadState=not-found\n", false, &service.file, false).unwrap());
        assert!(unit_status("", false, &service.file, false).is_err());
        store::atomic(&service.file, service.definition().unwrap().as_bytes()).unwrap();
        assert!(service.read().unwrap().is_some());
        let output = format!(
            "LoadState=loaded\nFragmentPath={}\nDropInPaths=\nUnitFileState=enabled\n",
            service.file.display()
        );
        assert!(unit_status(&output, true, &service.file, true).unwrap());
        assert!(!unit_status(
            &output.replace("State=enabled", "State=disabled"),
            true,
            &service.file,
            true
        )
        .unwrap());
        assert!(unit_status(
            &output.replace(
                "DropInPaths=",
                "DropInPaths=/etc/systemd/user/override.conf"
            ),
            true,
            &service.file,
            true
        )
        .is_err());
        assert!(unit_status(
            &output.replace("State=enabled", "State=masked"),
            true,
            &service.file,
            true
        )
        .is_err());
        let foreign = Service {
            root: temp.path().join("another"),
            ..service
        };
        assert!(foreign.read().is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a live systemd user manager; creates and cleans up a unique user service"]
    fn native_login_startup_toggle() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("profile $HOME %n 中文 \"quoted\"");
        fs::create_dir(&root).unwrap();
        let mut service = Service::current(&root).unwrap();
        service.executable = temp.path().join("shell $HOME %n 中文 \"quoted\"");
        fs::write(&service.executable, "#!/bin/sh\n[ \"$1\" = '--managed-daemon' ] || exit 1\nprintf '%s' \"$2\" > \"$2/argument.txt\"\nexec sleep 60\n").unwrap();
        fs::set_permissions(&service.executable, fs::Permissions::from_mode(0o700)).unwrap();
        service
            .file
            .set_file_name(format!("clash-shell-test-{}.service", uuid::Uuid::new_v4()));
        struct Cleanup<'a>(&'a Service);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = self.0.systemctl(&["stop"], true);
                let _ = self.0.systemctl(&["disable"], true);
                let _ = fs::remove_file(&self.0.file);
                let _ = self.0.systemctl(&["daemon-reload"], false);
            }
        }
        let _cleanup = Cleanup(&service);
        fs::create_dir_all(service.file.parent().unwrap()).unwrap();
        store::atomic(&service.file, service.definition().unwrap().as_bytes()).unwrap();
        let syntax = Command::new("systemd-analyze")
            .args(["--user", "verify"])
            .arg(&service.file)
            .output()
            .unwrap();
        assert!(
            syntax.status.success(),
            "{}",
            String::from_utf8_lossy(&syntax.stderr)
        );
        fs::remove_file(&service.file).unwrap();
        assert!(!service.status().unwrap());
        service.set(true).unwrap();
        assert!(service.status().unwrap());
        assert!(!service
            .systemctl(&["is-active", "--quiet"], true)
            .unwrap()
            .status
            .success());
        assert!(service
            .systemctl(&["start"], true)
            .unwrap()
            .status
            .success());
        for _ in 0..30 {
            if root.join("argument.txt").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(
            fs::read_to_string(root.join("argument.txt")).unwrap(),
            root.to_str().unwrap()
        );
        let pid = service
            .systemctl(&["show", "--property=MainPID", "--value"], true)
            .unwrap()
            .stdout;
        assert_ne!(String::from_utf8_lossy(&pid).trim(), "0");
        service.set(false).unwrap();
        assert!(!service.status().unwrap());
        assert_eq!(
            service
                .systemctl(&["show", "--property=MainPID", "--value"], true)
                .unwrap()
                .stdout,
            pid
        );
        service.set(true).unwrap();
        assert!(service.status().unwrap());
        assert_eq!(
            service
                .systemctl(&["show", "--property=MainPID", "--value"], true)
                .unwrap()
                .stdout,
            pid
        );
    }
}
