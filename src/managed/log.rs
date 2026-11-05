use super::store;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tokio::{io::AsyncReadExt, process::Child, sync::watch, task::JoinHandle};

const LIMIT: u64 = 4 * 1024 * 1024;

pub(super) struct RollingLog {
    path: PathBuf,
    file: Option<File>,
    len: u64,
    limit: u64,
}
impl RollingLog {
    pub fn open(path: PathBuf) -> Result<Self, String> {
        Self::with_limit(path, LIMIT)
    }
    fn with_limit(path: PathBuf, limit: u64) -> Result<Self, String> {
        fn trim(path: &Path, limit: u64) -> Result<File, String> {
            let mut file = store::private_file(path)?;
            if file.metadata().map_err(|_| "Cannot read log size")?.len() > limit {
                file.seek(SeekFrom::End(-(limit as i64)))
                    .map_err(|_| "Cannot read log tail")?;
                let mut tail = Vec::with_capacity(limit as usize);
                file.read_to_end(&mut tail)
                    .map_err(|_| "Cannot read log tail")?;
                drop(file);
                store::atomic(path, &tail)?;
                file = store::private_file(path)?;
            }
            Ok(file)
        }
        let backup = path.with_extension("log.1");
        if backup.exists() {
            trim(&backup, limit)?;
        }
        let file = trim(&path, limit)?;
        let len = file.metadata().map_err(|_| "Cannot read log size")?.len();
        Ok(Self {
            path,
            file: Some(file),
            len,
            limit,
        })
    }
    pub fn write(&mut self, mut bytes: &[u8]) -> Result<(), String> {
        while !bytes.is_empty() {
            if self.len == self.limit {
                // The controller owns the only writer; the core writes to pipes, never this file.
                self.file.take();
                let backup = self.path.with_extension("log.1");
                match std::fs::remove_file(&backup) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err("Cannot rotate log backup".into()),
                }
                std::fs::rename(&self.path, backup).map_err(|_| "Cannot rotate log")?;
                self.file = Some(store::private_file(&self.path)?);
                self.len = 0;
            }
            let count = bytes.len().min((self.limit - self.len) as usize);
            self.file
                .as_mut()
                .ok_or("Log unavailable")?
                .write_all(&bytes[..count])
                .map_err(|_| "Cannot write log")?;
            self.len += count as u64;
            bytes = &bytes[count..];
        }
        Ok(())
    }
}

pub(super) struct Capture {
    task: JoinHandle<()>,
    error: watch::Receiver<Option<String>>,
}
impl Capture {
    pub fn start(child: &mut Child, mut log: RollingLog) -> Self {
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let (tx, error) = watch::channel(None);
        let task = tokio::spawn(async move {
            let (mut out, mut err) = ([0; 8192], [0; 8192]);
            let (mut out_open, mut err_open) = (true, true);
            while out_open || err_open {
                let (result, bytes, open) = tokio::select! {
                    r = stdout.read(&mut out), if out_open => (r, &out[..], &mut out_open),
                    r = stderr.read(&mut err), if err_open => (r, &err[..], &mut err_open),
                };
                match result {
                    Ok(0) => *open = false,
                    Ok(n) => {
                        if tx.borrow().is_none() {
                            if let Err(e) = log.write(&bytes[..n]) {
                                tx.send_replace(Some(e));
                            }
                        }
                        // Drain even after a disk failure so a full pipe cannot stall the core.
                    }
                    Err(_) => {
                        *open = false;
                        tx.send_replace(Some("Cannot read core log pipe".into()));
                    }
                }
            }
        });
        Self { task, error }
    }
    pub fn error(&self) -> Option<String> {
        self.error.borrow().clone()
    }
    pub async fn finish(mut self) {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), &mut self.task).await;
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_logs_keep_recent_output_across_rotation_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.log");
        std::fs::write(&path, vec![b'x'; 256]).unwrap();
        let mut log = RollingLog::with_limit(path.clone(), 64).unwrap();
        for i in 0..100u8 {
            log.write(&[i; 17]).unwrap();
            assert!(std::fs::metadata(&path).unwrap().len() <= 64);
            assert!(
                std::fs::metadata(path.with_extension("log.1"))
                    .unwrap()
                    .len()
                    <= 64
            );
        }
        drop(log);
        let mut log = RollingLog::with_limit(path.clone(), 64).unwrap();
        log.write(b"last output").unwrap();
        assert!(std::fs::read(&path).unwrap().ends_with(b"last output"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&path, &path.with_extension("log.1")] {
                assert_eq!(
                    std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn drains_owned_child_stdout_and_stderr_beyond_the_limit() {
        use std::process::Stdio;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.log");
        let log = RollingLog::with_limit(path.clone(), 128).unwrap();
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", "i=0; while [ $i -lt 2000 ]; do printf 'stdout message\\n'; printf 'stderr message\\n' >&2; i=$((i+1)); done; printf 'end out\\n'; printf 'end err\\n' >&2"])
            .stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let capture = Capture::start(&mut child, log);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        capture.finish().await;
        let bytes = [
            std::fs::read(path.with_extension("log.1")).unwrap(),
            std::fs::read(&path).unwrap(),
        ]
        .concat();
        assert!(bytes.len() <= 256);
        assert!(String::from_utf8_lossy(&bytes).contains("end "));
    }
}
