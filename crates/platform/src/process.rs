use std::io;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

/// stored on a turn for daemon recovery
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pgid: i32,
    pub started: String,
}

/// shared by the SDK and provider for the lifetime of a single child
pub struct ProcessGroup {
    leader: AtomicU32,
    started: Option<String>,
}

impl ProcessIdentity {
    /// recovery cannot establish ownership after the original leader exits
    pub fn kill_if_current(&self) -> io::Result<()> {
        if let Ok(pid) = u32::try_from(self.pgid) {
            kill_checked(pid, Some(&self.started), false)?;
        }
        Ok(())
    }
}

impl ProcessGroup {
    pub fn new(pid: u32) -> Self {
        Self {
            leader: AtomicU32::new(pid),
            started: crate::start_token(pid),
        }
    }

    pub fn identity(&self) -> Option<ProcessIdentity> {
        let pid = self.leader.load(Ordering::SeqCst);
        if pid <= 1 {
            return None;
        }
        Some(ProcessIdentity {
            pgid: i32::try_from(pid).ok()?,
            started: self.started.clone()?,
        })
    }

    pub fn kill(&self) -> io::Result<()> {
        let pid = self.leader.swap(0, Ordering::SeqCst);
        kill_checked(pid, self.started.as_deref(), cfg!(unix))
    }
}

fn kill_checked(pid: u32, expected: Option<&str>, allow_orphans: bool) -> io::Result<()> {
    if pid <= 1 {
        return Ok(());
    }
    // unix keeps a group id reserved while descendants survive their leader
    match crate::start_token(pid) {
        Some(current) if Some(current.as_str()) == expected => crate::kill_group(pid),
        None if allow_orphans && !crate::alive(pid) => crate::kill_group(pid),
        _ => Ok(()),
    }
}
