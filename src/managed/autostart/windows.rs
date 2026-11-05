// Pass paths as JSON data, never as PowerShell source or shell-expanded arguments.
fn quoted_argument(value: &str) -> String {
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for c in value.chars() {
        if c == '\\' {
            slashes += 1;
        } else {
            quoted.extend(std::iter::repeat_n(
                '\\',
                if c == '"' { slashes * 2 + 1 } else { slashes },
            ));
            quoted.push(c);
            slashes = 0;
        }
    }
    quoted.extend(std::iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}

#[cfg(windows)]
mod native {
    use super::quoted_argument;
    use crate::managed::store;
    use serde::Deserialize;
    use serde_json::json;
    use std::{
        io::Write,
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        process::{Command, Stdio},
    };

    const SCRIPT: &str = include_str!("windows.ps1");

    struct Task {
        root: String,
        executable: String,
        name: String,
    }
    impl Task {
        fn current(root: &Path) -> Result<Self, String> {
            Ok(Self {
                root: path_text(
                    root.canonicalize()
                        .map_err(|_| "Cannot locate the managed directory")?,
                )?,
                executable: path_text(
                    std::env::current_exe().map_err(|_| "Cannot locate clash-shell executable")?,
                )?,
                name: "ClashShell.Managed".into(),
            })
        }
        fn request(&self, action: &str) -> Result<bool, String> {
            let reply = powershell(
                SCRIPT,
                &json!({
                    "action": action, "name": self.name,
                    "root": self.root, "executable": self.executable,
                    "arguments": format!("--managed-daemon {}", quoted_argument(&self.root)),
                }),
            )?;
            #[derive(Deserialize)]
            struct Reply {
                enabled: Option<bool>,
                error: Option<String>,
            }
            let reply: Reply =
                serde_json::from_slice(&reply).map_err(|_| "Cannot read login startup response")?;
            if let Some(error) = reply.error {
                return Err(error);
            }
            reply
                .enabled
                .ok_or_else(|| "Cannot read login startup state".into())
        }
    }
    fn path_text(path: PathBuf) -> Result<String, String> {
        let value = path
            .to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or("Login startup needs Unicode paths without control characters")?;
        // Task Scheduler uses Win32 paths; canonicalize() returns verbatim Rust paths.
        Ok(if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            value.strip_prefix(r"\\?\").unwrap_or(value).to_owned()
        })
    }
    fn powershell(script: &str, input: &serde_json::Value) -> Result<Vec<u8>, String> {
        let system = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or("Cannot locate Windows PowerShell")?;
        let mut child = Command::new(system.join("System32/WindowsPowerShell/v1.0/powershell.exe"))
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW; querying startup must not open a console.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Login startup needs Windows PowerShell and Task Scheduler")?;
        let input =
            serde_json::to_vec(input).map_err(|_| "Cannot prepare login startup request")?;
        if child
            .stdin
            .take()
            .ok_or("Cannot send login startup request")?
            .write_all(&input)
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Cannot send login startup request".into());
        }
        let output = child
            .wait_with_output()
            .map_err(|_| "Cannot inspect Windows login startup")?;
        if output.stdout.is_empty() {
            return Err("Login startup needs Windows PowerShell and Task Scheduler".into());
        }
        Ok(output.stdout)
    }

    pub(crate) fn status(root: &Path) -> Result<bool, String> {
        Task::current(root)?.request("status")
    }
    pub(crate) fn set(root: &Path, enabled: bool) -> Result<(), String> {
        let base =
            directories::BaseDirs::new().ok_or("Cannot locate the user configuration directory")?;
        let folder = base.data_local_dir().join("clash-shell");
        std::fs::create_dir_all(&folder).map_err(|_| "Cannot create login startup directory")?;
        let lock = store::private_file(&folder.join("autostart.lock"))?;
        lock.try_lock()
            .map_err(|_| "Login startup is being changed; refresh and retry")?;
        let actual = Task::current(root)?.request(if enabled { "enable" } else { "disable" })?;
        if actual != enabled {
            return Err("Login startup readback differs; refresh to inspect it".into());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn task_scheduler_paths_preserve_unicode_and_unc_shares() {
            assert_eq!(
                path_text(PathBuf::from(r"\\?\C:\用户\core")).unwrap(),
                r"C:\用户\core"
            );
            assert_eq!(
                path_text(PathBuf::from(r"\\?\UNC\server\share\core")).unwrap(),
                r"\\server\share\core"
            );
        }
        #[tokio::test]
        #[ignore = "creates and cleans up a unique Task Scheduler login task for the current user"]
        async fn native_login_startup_toggle() {
            let temp = tempfile::Builder::new()
                .prefix("clash-shell 登录 $ test-")
                .tempdir()
                .unwrap();
            let mut task = Task::current(temp.path()).unwrap();
            task.executable =
                path_text(
                    PathBuf::from(std::env::var_os("CLASH_SHELL_TEST_BINARY").expect(
                        "Build clash-shell and set CLASH_SHELL_TEST_BINARY to its executable",
                    ))
                    .canonicalize()
                    .unwrap(),
                )
                .unwrap();
            task.name = format!("ClashShell.Test.{}", uuid::Uuid::new_v4());
            struct Cleanup<'a>(&'a Task);
            impl Drop for Cleanup<'_> {
                fn drop(&mut self) {
                    let _ = powershell(
                        r#"
                        $ErrorActionPreference = 'Stop'
                        [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
                        $r = [Console]::In.ReadToEnd() | ConvertFrom-Json
                        $s = New-Object -ComObject Schedule.Service
                        $s.Connect()
                        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
                        $folder = $s.GetFolder('\')
                        $task = $folder.GetTask($r.name + '.' + $sid)
                        $task.Stop(0)
                        $folder.DeleteTask(($r.name + '.' + $sid), 0)
                        [Console]::Write('{}')
                    "#,
                        &json!({"name":self.0.name}),
                    );
                }
            }
            let _cleanup = Cleanup(&task);
            assert!(!task.request("status").unwrap());
            assert!(task.request("enable").unwrap());
            assert!(task.request("status").unwrap());
            assert!(!temp.path().join("controller.json").exists());
            // Exercise the registered logon action, without needing a real user logout.
            powershell(
                r#"
                $ErrorActionPreference = 'Stop'
                [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
                $r = [Console]::In.ReadToEnd() | ConvertFrom-Json
                $s = New-Object -ComObject Schedule.Service
                $s.Connect()
                $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
                $null = $s.GetFolder('\').GetTask($r.name + '.' + $sid).Run($null)
                [Console]::Write('{}')
            "#,
                &json!({"name":task.name}),
            )
            .unwrap();
            let client = tokio::time::timeout(std::time::Duration::from_secs(20), async {
                loop {
                    if let Ok(client) = crate::managed::Client::existing(temp.path()) {
                        if client
                            .request(crate::managed::Command::Status)
                            .await
                            .is_ok()
                        {
                            break client;
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap();
            let foreign = Task {
                root: task.root.clone() + "-another",
                executable: task.executable.clone(),
                name: task.name.clone(),
            };
            assert!(foreign.request("disable").is_err());
            assert!(task.request("status").unwrap());
            assert!(!task.request("disable").unwrap());
            assert!(!task.request("status").unwrap());
            client
                .request(crate::managed::Command::Status)
                .await
                .unwrap();
            assert!(task.request("enable").unwrap());
            // This client retains the original endpoint/token; a restart would invalidate it.
            client
                .request(crate::managed::Command::Status)
                .await
                .unwrap();
        }
    }
}

#[cfg(windows)]
pub(crate) use native::{set, status};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arguments_keep_spaces_unicode_quotes_and_trailing_backslashes() {
        assert_eq!(
            quoted_argument(r"C:\Users\我的 $ data\core"),
            "\"C:\\Users\\我的 $ data\\core\""
        );
        assert_eq!(quoted_argument("C:\\"), "\"C:\\\\\"");
        assert_eq!(quoted_argument("a\\\"b"), "\"a\\\\\\\"b\"");
    }
}
