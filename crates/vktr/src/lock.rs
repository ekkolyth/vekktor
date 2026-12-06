use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::process::private_dir;

const POLL: Duration = Duration::from_millis(100);
const WAIT: Duration = Duration::from_secs(30);

/// An exclusive `flock` on `<home>/run/launch.lock`, released when this value drops or the process
/// dies. The file itself is never removed: deleting it would let a later caller lock a new file
/// while an earlier one still holds the old one.
pub struct LaunchLock {
    _file: File,
}

impl LaunchLock {
    pub fn acquire(home: &Path) -> anyhow::Result<Self> {
        Self::acquire_within(home, WAIT)
    }

    fn acquire_within(home: &Path, wait: Duration) -> anyhow::Result<Self> {
        let dir = home.join("run");
        private_dir(&dir)?;
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("launch.lock"))?;
        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        anyhow::bail!("Another vktr launch is still running.");
                    }
                    std::thread::sleep(POLL);
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_is_not_taken_whatever_its_file_holds() {
        // "" is the moment between creating the file and writing a pid; a dead pid is what a
        // second caller can read just before the first replaces a stale lock
        for contents in ["", "999999999\n"] {
            let home = tempfile::tempdir().unwrap();
            let held = LaunchLock::acquire(home.path()).unwrap();
            std::fs::write(home.path().join("run/launch.lock"), contents).unwrap();

            let second = LaunchLock::acquire_within(home.path(), Duration::from_millis(300));

            assert!(second.is_err(), "taken while held, file was {contents:?}");
            drop(held);
            assert!(LaunchLock::acquire_within(home.path(), Duration::ZERO).is_ok());
        }
    }
}
