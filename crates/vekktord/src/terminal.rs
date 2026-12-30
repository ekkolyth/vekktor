use crate::{
    errors::ApiError,
    git,
    models::{SetupStatus, Worktree},
    threads,
};
use laravel::{
    http::{Json, Request},
    routing::Params,
    str::Ulid,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use protocol::{TerminalAction, TerminalOutput};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

const MAX_BYTES: usize = 8 * 1024 * 1024;
#[derive(Default)]
struct Replay {
    buffer: VecDeque<u8>,
    offset: u64,
    exited: bool,
}
impl Replay {
    fn append(&mut self, bytes: &[u8]) {
        self.offset += bytes.len() as u64;
        self.buffer.extend(bytes);
        self.buffer
            .drain(..self.buffer.len().saturating_sub(MAX_BYTES));
    }
    fn read(&self, from: u64) -> TerminalOutput {
        let start = self.offset - self.buffer.len() as u64;
        let at = from.clamp(start, self.offset);
        let bytes: Vec<_> = self
            .buffer
            .iter()
            .skip((at - start) as usize)
            .take(65536)
            .copied()
            .collect();
        let offset = at + bytes.len() as u64;
        TerminalOutput {
            bytes,
            offset,
            exited: self.exited && offset == self.offset,
        }
    }
}

struct Shell {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    writer: std::sync::mpsc::SyncSender<Vec<u8>>,
    replay: Arc<Mutex<Replay>>,
    last: Instant,
    temp: Option<PathBuf>,
}
impl Drop for Shell {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(dir) = self.temp.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
type Sessions = HashMap<(Ulid, u8), Shell>;
static SESSIONS: LazyLock<Mutex<Sessions>> = LazyLock::new(Default::default);
fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols: cols.clamp(20, 300),
        rows: rows.clamp(4, 120),
        ..Default::default()
    }
}

fn start(path: PathBuf, git_dir: PathBuf, runner_home: PathBuf) -> anyhow::Result<Shell> {
    #[cfg(target_os = "linux")]
    platform::check_provider_isolation()?;
    let home = platform::user_home().ok_or_else(|| anyhow::anyhow!("Missing home directory"))?;
    let policy = sandbox::Policy {
        writable: vec![path.clone()],
        readable: vec![git_dir, path.join(".git")],
        hidden: vec![git::resolved(&home), runner_home],
        memory_max_bytes: Some(512 * 1024 * 1024),
        allow_network: false,
    };
    let shell = std::env::var_os("VKTR_SHELL")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(windows) {
                PathBuf::from(r"C:\Windows\System32\cmd.exe")
            } else {
                PathBuf::from("/bin/bash")
            }
        });
    anyhow::ensure!(shell.is_absolute(), "Expected absolute shell path");
    let wrapped = sandbox::native().wrap(&shell, &[], &path, &policy)?;
    let mut command = CommandBuilder::new(&wrapped.program);
    #[cfg(target_os = "linux")]
    {
        anyhow::ensure!(
            wrapped.program == std::path::Path::new("systemd-run"),
            "Terminal requires a systemd scope"
        );
        command.args(["-p", "TasksMax=128"]);
    }
    command.args(wrapped.args);
    command.cwd(&path);
    command.env_clear();
    for key in [
        "SystemRoot",
        "WINDIR",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(unix)]
    command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    command.env("TERM", "xterm-256color");
    command.env("LANG", "C.UTF-8");
    for key in wrapped.env_remove {
        command.env_remove(key);
    }
    let pair = portable_pty::native_pty_system().openpty(size(92, 16))?;
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let child = pair.slave.spawn_command(command)?;
    let replay = Arc::new(Mutex::new(Replay::default()));
    let sink = replay.clone();
    std::thread::spawn(move || {
        let mut buf = [0; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().append(&buf[..n]);
        }
        sink.lock().unwrap().exited = true;
    });
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(32);
    std::thread::spawn(move || {
        while let Ok(input) = rx.recv() {
            if writer.write_all(&input).is_err() {
                break;
            }
        }
    });
    Ok(Shell {
        master: pair.master,
        child,
        writer: tx,
        replay,
        last: Instant::now(),
        temp: wrapped.temp_dir,
    })
}

fn idle_timeout(setting: Option<&str>) -> Duration {
    let minutes = setting
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|minutes| (1..=1440).contains(minutes))
        .unwrap_or(30);
    Duration::from_secs(minutes * 60)
}

pub async fn sweep() -> laravel::Result<()> {
    let timeout = idle_timeout(std::env::var("VKTR_TERMINAL_IDLE_MINUTES").ok().as_deref());
    tokio::task::spawn_blocking(move || {
        SESSIONS
            .lock()
            .unwrap()
            .retain(|_, shell| shell.last.elapsed() < timeout)
    })
    .await?;
    Ok(())
}

pub async fn close(id: Ulid) -> laravel::Result<()> {
    tokio::task::spawn_blocking(move || {
        SESSIONS
            .lock()
            .unwrap()
            .retain(|(thread, _), _| *thread != id)
    })
    .await?;
    Ok(())
}

pub async fn handle(
    Params((id, tab)): Params<(Ulid, u8)>,
    request: Request,
) -> laravel::Result<Json<TerminalOutput>> {
    let action: TerminalAction = crate::http::input::body(&request)?;
    let unavailable = || ApiError::Conflict("No terminal available for this checkout.".into());
    let thread = threads::live_thread(id).await?;
    if tab >= 16 || thread.archived_at.is_some() {
        return Err(unavailable().into());
    }
    let tree = Worktree::find_or_fail(thread.worktree_id.ok_or_else(unavailable)?).await?;
    if tree.setup_status != SetupStatus::Ready || tree.removed_at.is_some() {
        return Err(unavailable().into());
    }
    let path = git::resolved(std::path::Path::new(
        tree.path.as_deref().ok_or_else(unavailable)?,
    ));
    let common = if matches!(action, TerminalAction::Open) {
        Some(git::common_dir(&path).await.map_err(|_| unavailable())?)
    } else {
        None
    };
    let runner_home = git::runner_home();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<TerminalOutput> {
        let mut sessions = SESSIONS.lock().unwrap();
        let key = (id, tab);
        if matches!(action, TerminalAction::Close) {
            sessions.remove(&key);
            return Ok(TerminalOutput {
                offset: 0,
                bytes: vec![],
                exited: true,
            });
        }
        if common.is_some()
            && sessions
                .get(&key)
                .is_some_and(|shell| shell.replay.lock().unwrap().exited)
        {
            sessions.remove(&key);
        }
        if let Some(dir) = common
            && !sessions.contains_key(&key)
        {
            anyhow::ensure!(sessions.len() < 16, "Terminal limit reached");
            sessions.insert(key, start(path, dir, runner_home)?);
        }
        let shell = sessions
            .get_mut(&key)
            .ok_or_else(|| anyhow::anyhow!("Terminal closed"))?;
        shell.last = Instant::now();
        match action {
            TerminalAction::Input(bytes) => {
                anyhow::ensure!(bytes.len() <= 65536, "Input too long");
                shell.writer.try_send(bytes)?;
            }
            TerminalAction::Resize { cols, rows } => shell.master.resize(size(cols, rows))?,
            TerminalAction::Read { offset } => {
                return Ok(shell.replay.lock().unwrap().read(offset));
            }
            _ => {}
        }
        Ok(TerminalOutput {
            bytes: vec![],
            offset: 0,
            exited: false,
        })
    })
    .await?;
    result.map(Json).map_err(|error| {
        tracing::warn!(%error,"terminal unavailable");
        unavailable().into()
    })
}

#[test]
fn replay_resumes_without_duplicates() {
    let mut log = Replay::default();
    log.append(b"first");
    let first = log.read(0);
    log.append(b"second");
    assert_eq!(log.read(first.offset).bytes, b"second");
}

#[test]
fn terminal_idle_timeout_accepts_one_minute_to_one_day() {
    assert_eq!(idle_timeout(Some("1")).as_secs(), 60);
    assert_eq!(idle_timeout(Some("1440")).as_secs(), 86400);
    for invalid in [None, Some(""), Some("0"), Some("1441"), Some("-1")] {
        assert_eq!(idle_timeout(invalid).as_secs(), 1800);
    }
}
