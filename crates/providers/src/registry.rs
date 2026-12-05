use crate::{Provider, Session, SessionConfig};
use protocol::ThreadId;
use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};
use tokio::task::AbortHandle;

/// What a stored session was opened with; a request with another key gets a new session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionKey {
    pub cwd: PathBuf,
    pub model: String,
    pub instructions: String,
    pub bearer: String,
}

impl SessionKey {
    fn of(config: &SessionConfig) -> Self {
        Self {
            cwd: config.cwd.clone(),
            model: config.model.clone(),
            instructions: config.instructions.clone(),
            bearer: config.mcp.bearer.clone(),
        }
    }
}

struct Entry {
    key: SessionKey,
    /// grows when the stored session is replaced, so a lease of an older session knows it was superseded
    generation: u64,
    /// `None` while leased
    session: Option<Box<dyn Session>>,
    idle: Option<AbortHandle>,
}

type Entries = Arc<Mutex<HashMap<ThreadId, Entry>>>;

/// One provider session per thread, kept warm between turns.
pub struct SessionRegistry {
    idle: Duration,
    entries: Entries,
}

impl SessionRegistry {
    pub const IDLE: Duration = Duration::from_secs(120);

    pub fn new(idle: Duration) -> Self {
        Self {
            idle,
            entries: Entries::default(),
        }
    }

    /// The thread's stored session when it was opened with the same settings and can take another
    /// turn; else a new one. A session that still has a turn attached is replaced, and closes when
    /// that turn's lease ends.
    pub async fn session(
        &self,
        thread: ThreadId,
        config: SessionConfig,
        provider: Arc<dyn Provider>,
    ) -> anyhow::Result<SessionLease> {
        let key = SessionKey::of(&config);
        let (stale, generation) = {
            let mut entries = lock(&self.entries);
            let entry = entries.entry(thread).or_insert_with(|| Entry {
                key: key.clone(),
                generation: 0,
                session: None,
                idle: None,
            });
            if let Some(idle) = entry.idle.take() {
                idle.abort();
            }
            let reusable = entry.key == key
                && entry
                    .session
                    .as_ref()
                    .is_some_and(|session| session.is_reusable());
            if reusable {
                let session = entry.session.take();
                return Ok(self.lease(thread, entry.generation, session));
            }
            entry.generation += 1;
            entry.key = key;
            (entry.session.take(), entry.generation)
        };
        if let Some(stale) = stale {
            stale.close().await;
        }
        let session = provider.open(config).await?;
        Ok(self.lease(thread, generation, Some(session)))
    }

    pub async fn close(&self, thread: ThreadId) {
        let stored = {
            let mut entries = lock(&self.entries);
            entries.get_mut(&thread).and_then(retire)
        };
        if let Some(session) = stored {
            session.close().await;
        }
    }

    pub async fn close_all(&self) {
        let stored: Vec<_> = lock(&self.entries)
            .values_mut()
            .filter_map(retire)
            .collect();
        for session in stored {
            session.close().await;
        }
    }

    fn lease(
        &self,
        thread: ThreadId,
        generation: u64,
        session: Option<Box<dyn Session>>,
    ) -> SessionLease {
        SessionLease {
            thread,
            generation,
            session,
            idle: self.idle,
            entries: Arc::downgrade(&self.entries),
        }
    }
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::new(Self::IDLE)
    }
}

/// Stops the idle timer and takes the stored session; an outstanding lease is now superseded.
fn retire(entry: &mut Entry) -> Option<Box<dyn Session>> {
    if let Some(idle) = entry.idle.take() {
        idle.abort();
    }
    entry.generation += 1;
    entry.session.take()
}

fn lock(entries: &Entries) -> MutexGuard<'_, HashMap<ThreadId, Entry>> {
    entries.lock().expect("session registry lock")
}

/// A session on loan for one turn. Dropping it returns the session to the registry and starts the
/// idle timer, or closes it when it can no longer take a turn or was superseded.
pub struct SessionLease {
    thread: ThreadId,
    generation: u64,
    session: Option<Box<dyn Session>>,
    idle: Duration,
    entries: Weak<Mutex<HashMap<ThreadId, Entry>>>,
}

impl Deref for SessionLease {
    type Target = Box<dyn Session>;

    fn deref(&self) -> &Self::Target {
        self.session
            .as_ref()
            .expect("a lease holds its session until it drops")
    }
}

impl DerefMut for SessionLease {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.session
            .as_mut()
            .expect("a lease holds its session until it drops")
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let Some(entries) = self.entries.upgrade() else {
            tokio::spawn(session.close());
            return;
        };
        let mut guard = lock(&entries);
        match guard.get_mut(&self.thread) {
            Some(entry) if entry.generation == self.generation && session.is_reusable() => {
                entry.session = Some(session);
                let (thread, generation, idle) = (self.thread, self.generation, self.idle);
                let timer_entries = Arc::clone(&entries);
                let timer = tokio::spawn(async move {
                    tokio::time::sleep(idle).await;
                    close_if_idle(&timer_entries, thread, generation).await;
                });
                entry.idle = Some(timer.abort_handle());
            }
            _ => {
                tokio::spawn(session.close());
            }
        }
    }
}

async fn close_if_idle(entries: &Entries, thread: ThreadId, generation: u64) {
    let session = {
        let mut guard = lock(entries);
        match guard.get_mut(&thread) {
            Some(entry) if entry.generation == generation => {
                entry.idle = None;
                entry.session.take()
            }
            _ => None,
        }
    };
    if let Some(session) = session {
        session.close().await;
    }
}
