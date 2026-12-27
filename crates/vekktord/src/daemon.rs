use std::ffi::OsString;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use laravel::process::{Process, RunningProcess};
use laravel::time::ToSpan;
use protocol::home::{PID_FILE, PORT_FILE};

/// Worker slots, not a product limit: each running reply holds one for its whole length, so the
/// value only has to sit well above the replies one person runs at once.
pub const WORKER_CONCURRENCY: usize = 64;

const HOST: &str = "127.0.0.1";
const CHECK_EVERY: Duration = Duration::from_millis(100);
const WORKER_READY_AFTER: Duration = Duration::from_secs(10);
const STOP_GRACE_SECONDS: i64 = 10;
const MIGRATE_MINUTES: i64 = 5;

pub fn pid_file(home: &Path) -> PathBuf {
    home.join(PID_FILE)
}

pub fn port_file(home: &Path) -> PathBuf {
    home.join(PORT_FILE)
}

/// The recorded port while it is free, so tunnels to the runner stay stable; else any free port.
pub fn pick_port(home: &Path) -> std::io::Result<u16> {
    let recorded = std::fs::read_to_string(port_file(home))
        .ok()
        .and_then(|text| text.trim().parse::<u16>().ok())
        .filter(|port| *port != 0);
    if let Some(port) = recorded
        && TcpListener::bind((HOST, port)).is_ok()
    {
        return Ok(port);
    }
    Ok(TcpListener::bind((HOST, 0))?.local_addr()?.port())
}

/// Restart delay: 0.5 s doubling to 10 s, reset once the child is ready.
pub struct Backoff {
    attempt: u32,
}

impl Backoff {
    const INITIAL: Duration = Duration::from_millis(500);
    const MAX: Duration = Duration::from_secs(10);
    const STARTUP_FAILURE_ATTEMPTS: u32 = 3;

    pub fn new() -> Self {
        Self { attempt: 0 }
    }

    pub fn next_delay(&mut self) -> Duration {
        let delay = Self::INITIAL
            .checked_mul(2u32.saturating_pow(self.attempt))
            .map_or(Self::MAX, |delay| delay.min(Self::MAX));
        self.attempt = self.attempt.saturating_add(1);
        delay
    }

    pub fn ready(&mut self) {
        self.attempt = 0;
    }

    /// Reported only; restarts go on.
    pub fn startup_failed(&self) -> bool {
        self.attempt >= Self::STARTUP_FAILURE_ATTEMPTS
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Serve,
    Worker,
}

struct Child {
    kind: Kind,
    name: &'static str,
    arguments: Vec<OsString>,
    process: Option<RunningProcess>,
    started_at: Instant,
    ready: bool,
    restart_at: Option<Instant>,
    backoff: Backoff,
}

struct Supervisor {
    exe: PathBuf,
    home: PathBuf,
    port: u16,
    vktr_bin: OsString,
}

impl Supervisor {
    fn command(&self, subcommand: &[OsString]) -> Vec<OsString> {
        let mut arguments = vec![
            self.exe.clone().into_os_string(),
            OsString::from("--home"),
            self.home.clone().into_os_string(),
        ];
        arguments.extend(subcommand.iter().cloned());
        arguments
    }

    fn start(&self, child: &mut Child) -> laravel::Result<()> {
        let port = self.port.to_string();
        let mut process = Process::new(self.command(&child.arguments))
            .env("SERVER_HOST", HOST)
            .env("SERVER_PORT", &port)
            .env("VKTR_BIN", &self.vktr_bin)
            .forever()
            .quietly()
            .start()?;
        // nothing reads the output, and unread chunks would queue in memory
        drop(process.chunks());
        child.process = Some(process);
        child.started_at = Instant::now();
        child.ready = false;
        child.restart_at = None;
        Ok(())
    }

    async fn is_ready(&self, child: &Child) -> bool {
        match child.kind {
            Kind::Serve => {
                let url = format!("http://{HOST}:{}/up", self.port);
                laravel::http::client::get(url)
                    .timeout(1.seconds())
                    .await
                    .is_ok_and(|response| response.successful())
            }
            Kind::Worker => child.started_at.elapsed() >= WORKER_READY_AFTER,
        }
    }

    async fn check(&self, child: &mut Child) -> laravel::Result<()> {
        if let Some(process) = &child.process {
            if process.running() {
                if !child.ready && self.is_ready(child).await {
                    child.ready = true;
                    child.backoff.ready();
                }
                return Ok(());
            }
            child.process = None;
            if child.kind == Kind::Worker {
                // fail the replies the dead worker was driving now, not when their jobs' leases lapse
                let recovered = crate::turns::recover().await?;
                tracing::warn!(
                    recovered,
                    "queue:work exited; failed the replies it was running"
                );
            }
            let delay = child.backoff.next_delay();
            tracing::error!(
                child = child.name,
                delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                "child exited unexpectedly; restart scheduled"
            );
            if child.backoff.startup_failed() {
                let reason = format!("{} kept exiting before it was ready", child.name);
                tracing::error!("The server could not start ({reason}).");
            }
            child.restart_at = Some(Instant::now() + delay);
            return Ok(());
        }
        if child
            .restart_at
            .is_some_and(|restart_at| Instant::now() >= restart_at)
        {
            self.start(child)?;
        }
        Ok(())
    }
}

/// The boot steps that follow the migration. Recovery ends turns, which clears secret files, so
/// the legacy files are imported as redactions first.
pub async fn start_up(home: &Path) -> laravel::Result<()> {
    crate::worktrees::finish_removals().await?;
    crate::secrets::reset_files_at_start(home).await?;
    crate::turns::recover().await?;
    Ok(())
}

/// Migrates, recovers what a dead runner left, then runs `serve` and `queue:work` until `stop`,
/// restarting either when it dies. Returns the process exit code.
pub async fn run(home: &Path, exe: &Path, stop: impl Future<Output = ()>) -> laravel::Result<u8> {
    // the launcher holds launch.lock until readiness, so the daemon needs its own lock
    let dir = home.join("run");
    platform::private_dir(&dir)?;
    let lock = platform::private_file()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("vekktord.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            tracing::error!("runner already running");
            return Ok(1);
        }
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    if let Some(pid) = protocol::home::live_daemon_pid(home, exe) {
        tracing::error!(pid, "runner already running");
        return Ok(1);
    }
    let supervisor = Supervisor {
        exe: exe.to_path_buf(),
        home: home.to_path_buf(),
        port: 0,
        vktr_bin: std::env::var_os("VKTR_BIN").unwrap_or_else(|| OsString::from("vktr")),
    };
    Process::new(supervisor.command(&["migrate".into(), "--force".into()]))
        .timeout(MIGRATE_MINUTES.minutes())
        .run()
        .await?
        .ensure_successful()?;
    start_up(home).await?;
    install_codex(home).await?;

    let supervisor = Supervisor {
        port: pick_port(home)?,
        ..supervisor
    };
    write_atomically(&pid_file(home), &std::process::id().to_string())?;
    write_atomically(&port_file(home), &supervisor.port.to_string())?;

    let port = supervisor.port.to_string();
    let mut children = [
        child(
            Kind::Serve,
            "serve",
            &["serve", "--host", HOST, "--port", &port],
        ),
        child(
            Kind::Worker,
            "queue:work",
            &["queue:work", &format!("--concurrency={WORKER_CONCURRENCY}")],
        ),
    ];
    let supervised = async {
        for child in &mut children {
            supervisor.start(child)?;
        }
        loop {
            laravel::task::sleep(CHECK_EVERY).await;
            for child in &mut children {
                supervisor.check(child).await?;
            }
        }
    };
    let outcome: laravel::Result<()> = laravel::task::select! {
        () = stop => Ok(()),
        result = supervised => result,
    };

    for child in &mut children {
        if let Some(process) = child.process.take()
            && let Err(error) = process.stop(STOP_GRACE_SECONDS.seconds()).await
        {
            tracing::warn!(child = child.name, error = %error, "failed to stop child");
        }
    }
    // the port file stays so the next start reuses the port and tunnels to it survive
    std::fs::remove_file(pid_file(home)).ok();
    outcome.map(|()| 0)
}

/// Queues the first install of the pinned Codex; it runs once `queue:work` starts.
async fn install_codex(home: &Path) -> laravel::Result<()> {
    if crate::codex_install::executable(home).is_some()
        || crate::provider_tasks::active(crate::models::Provider::Codex)
            .await?
            .is_some()
    {
        return Ok(());
    }
    crate::provider_tasks::start(
        protocol::Provider::Codex,
        protocol::ProviderTaskKind::Update,
        protocol::CommandId(laravel::str::Ulid::new()),
    )
    .await
}

fn child(kind: Kind, name: &'static str, arguments: &[&str]) -> Child {
    Child {
        kind,
        name,
        arguments: arguments.iter().map(OsString::from).collect(),
        process: None,
        started_at: Instant::now(),
        ready: false,
        restart_at: None,
        backoff: Backoff::new(),
    }
}

fn write_atomically(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, path)
}
