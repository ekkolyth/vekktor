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
    pub model_options: protocol::ModelOptions,
    pub interaction_mode: protocol::InteractionMode,
    pub thread_id: protocol::ThreadId,
    pub permission_revision: i64,
    pub permission_mode: protocol::PermissionMode,
    pub cwd: PathBuf,
    pub model: String,
    pub instructions: String,
    pub bearer: String,
    pub servers: Vec<String>,
}

impl SessionKey {
    fn of(config: &SessionConfig) -> Self {
        Self {
            model_options: config.model_options.clone(),
            interaction_mode: config.interaction_mode,
            thread_id: config.thread_id,
            permission_revision: config.permission_revision,
            permission_mode: config.permission_mode,
            cwd: config.cwd.clone(),
            model: config.model.clone(),
            instructions: config.instructions.clone(),
            bearer: config.mcp.bearer.clone(),
            servers: config.mcp.servers.clone(),
        }
    }
}

struct Entry {
    listeners: tokio::sync::watch::Sender<()>,
    key: SessionKey,
    // a thread may be removed and recreated while a previous lease still exists
    generation: Arc<()>,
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
        let generation = Arc::new(());
        let previous = {
            let mut entries = lock(&self.entries);
            let listeners = entries
                .get(&thread)
                .filter(|e| e.key == key && e.session.as_ref().is_some_and(|s| s.is_reusable()))
                .map(|e| e.listeners.clone())
                .unwrap_or_else(|| tokio::sync::watch::channel(()).0);
            entries.insert(
                thread,
                Entry {
                    listeners,
                    key: key.clone(),
                    generation: generation.clone(),
                    session: None,
                    idle: None,
                },
            )
        };
        let mut lease = SessionLease {
            thread,
            generation,
            session: None,
            idle: self.idle,
            entries: Arc::downgrade(&self.entries),
        };
        if let Some(mut entry) = previous
            && let Some(stored) = retire(&mut entry)
        {
            if entry.key == key && stored.is_reusable() {
                lease.session = Some(stored);
                return Ok(lease);
            }
            stored.close().await;
        }
        lease.session = Some(provider.open(config).await?);
        Ok(lease)
    }

    pub async fn close(&self, thread: ThreadId) {
        let stored = {
            let mut entries = lock(&self.entries);
            entries
                .remove(&thread)
                .and_then(|mut entry| retire(&mut entry))
        };
        if let Some(session) = stored {
            session.close().await;
        }
    }

    pub async fn close_all(&self) {
        let stored: Vec<_> = lock(&self.entries)
            .drain()
            .filter_map(|(_, mut entry)| retire(&mut entry))
            .collect();
        for session in stored {
            session.close().await;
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
    entry.session.take()
}

fn lock(entries: &Entries) -> MutexGuard<'_, HashMap<ThreadId, Entry>> {
    entries.lock().expect("session registry lock")
}

/// A session on loan for one turn. Dropping it returns the session to the registry and starts the
/// idle timer, or closes it when it can no longer take a turn or was superseded.
pub struct SessionLease {
    thread: ThreadId,
    generation: Arc<()>,
    session: Option<Box<dyn Session>>,
    idle: Duration,
    entries: Weak<Mutex<HashMap<ThreadId, Entry>>>,
}

/// Keeps the registry entry alive while the foreground can borrow it again.
pub struct BackgroundLease {
    listener: tokio::sync::watch::Receiver<()>,
    stop: crate::StopTasks,
}

impl BackgroundLease {
    pub fn closed(&self) -> bool {
        self.listener.has_changed().is_err()
    }
    pub async fn stop_background(&self, ids: Vec<String>) -> anyhow::Result<()> {
        (self.stop)(ids).await
    }
}

impl SessionLease {
    pub fn park(self) -> Option<BackgroundLease> {
        let entries = self.entries.upgrade()?;
        let listener = lock(&entries)
            .get(&self.thread)
            .filter(|entry| Arc::ptr_eq(&entry.generation, &self.generation))?
            .listeners
            .subscribe();
        Some(BackgroundLease {
            listener,
            stop: self.task_control(),
        })
    }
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
        let Some(entries) = self.entries.upgrade() else {
            if let Some(session) = self.session.take() {
                tokio::spawn(session.close());
            }
            return;
        };
        let mut guard = lock(&entries);
        if let Some(entry) = guard.get_mut(&self.thread)
            && Arc::ptr_eq(&entry.generation, &self.generation)
        {
            if self
                .session
                .as_ref()
                .is_some_and(|session| session.is_reusable())
            {
                entry.session = self.session.take();
                let (thread, generation, idle) = (self.thread, self.generation.clone(), self.idle);
                let timer_entries = Arc::clone(&entries);
                let listeners = entry.listeners.clone();
                let timer = tokio::spawn(async move {
                    listeners.closed().await;
                    tokio::time::sleep(idle).await;
                    close_if_idle(&timer_entries, thread, generation).await;
                });
                entry.idle = Some(timer.abort_handle());
                return;
            }
            guard.remove(&self.thread);
        }
        drop(guard);
        if let Some(session) = self.session.take() {
            tokio::spawn(session.close());
        }
    }
}

async fn close_if_idle(entries: &Entries, thread: ThreadId, generation: Arc<()>) {
    let session = {
        let mut guard = lock(entries);
        if !guard
            .get(&thread)
            .is_some_and(|entry| Arc::ptr_eq(&entry.generation, &generation))
        {
            return;
        }
        guard.remove(&thread).and_then(|entry| entry.session)
    };
    if let Some(session) = session {
        session.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{McpConfig, fake::FakeProvider};

    fn config() -> SessionConfig {
        SessionConfig {
            thread_id: "01JF0000000000000000000003".parse().unwrap(),
            permission_revision: 0,
            model_options: Default::default(),
            interaction_mode: Default::default(),
            permission_mode: Default::default(),
            cwd: std::env::temp_dir(),
            sandbox: sandbox::native().into(),
            policy: sandbox::Policy::default(),
            model: "model".into(),
            resume: None,
            fork: None,
            instructions: String::new(),
            mcp: McpConfig {
                servers: vec![],
                url: String::new(),
                bearer: String::new(),
            },
        }
    }

    #[tokio::test(start_paused = true)]
    async fn expiring_a_replacement_does_not_revive_the_old_lease() {
        let registry = SessionRegistry::default();
        let fake = FakeProvider::new(protocol::Provider::Claude);
        let thread = ThreadId::new();
        let first = registry
            .session(thread, config(), fake.clone())
            .await
            .unwrap();
        drop(
            registry
                .session(thread, config(), fake.clone())
                .await
                .unwrap(),
        );
        tokio::time::sleep(SessionRegistry::IDLE + Duration::from_secs(1)).await;
        assert!(lock(&registry.entries).is_empty());
        let current = registry
            .session(thread, config(), fake.clone())
            .await
            .unwrap();
        drop(first);
        assert_eq!(fake.closed(), 2);
        drop(current);
        registry.close(thread).await;
        assert!(lock(&registry.entries).is_empty());
        assert_eq!(fake.closed(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn background_listener_prevents_expiry_across_foreground_turns() {
        let registry = SessionRegistry::default();
        let fake = FakeProvider::new(protocol::Provider::Claude);
        let thread = ThreadId::new();
        let listener = registry
            .session(thread, config(), fake.clone())
            .await
            .unwrap()
            .park()
            .unwrap();
        for _ in 0..2 {
            tokio::time::sleep(SessionRegistry::IDLE + Duration::from_secs(1)).await;
            drop(
                registry
                    .session(thread, config(), fake.clone())
                    .await
                    .unwrap(),
            );
            assert!(!listener.closed());
            assert_eq!(fake.opened().len(), 1);
        }
        drop(listener);
        tokio::time::sleep(SessionRegistry::IDLE + Duration::from_secs(1)).await;
        assert_eq!(fake.closed(), 1);
    }

    #[tokio::test]
    async fn an_open_failure_releases_the_registry_entry() {
        let registry = SessionRegistry::default();
        let fake = FakeProvider::new(protocol::Provider::Claude);
        fake.fail_open("sandbox refused");
        assert!(
            registry
                .session(ThreadId::new(), config(), fake)
                .await
                .is_err()
        );
        assert!(lock(&registry.entries).is_empty());
    }
}
