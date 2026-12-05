use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::process::{alive, private_dir};

const POLL: Duration = Duration::from_millis(100);
const WAIT: Duration = Duration::from_secs(30);

/// `<home>/run/launch.lock`, holding the pid of the `vktr` that owns it. Removed on drop.
pub struct LaunchLock {
    path: PathBuf,
}

impl LaunchLock {
    pub fn acquire(home: &Path) -> anyhow::Result<Self> {
        let dir = home.join("run");
        private_dir(&dir)?;
        let path = dir.join("launch.lock");
        let deadline = Instant::now() + WAIT;
        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(mut file) => {
                    let lock = Self { path };
                    writeln!(file, "{}", std::process::id())?;
                    return Ok(lock);
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let holder = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| text.trim().parse::<i32>().ok());
                    match holder {
                        Some(pid) if alive(pid) => {
                            if Instant::now() >= deadline {
                                anyhow::bail!("Another vktr launch is still running.");
                            }
                            std::thread::sleep(POLL);
                        }
                        // a dead holder or an empty file: the lock is stale
                        _ => match std::fs::remove_file(&path) {
                            Ok(()) => {}
                            Err(error) if error.kind() == ErrorKind::NotFound => {}
                            Err(error) => return Err(error.into()),
                        },
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for LaunchLock {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}
