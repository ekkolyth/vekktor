//! `launch`, `pair`, `status` and `stop`: adopt a running `vekktord run`, or start one.

use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use protocol::PairingToken;
use protocol::cli::LaunchOutput;
use protocol::home::{DAEMON_ENV, HOME_ENV, PID_FILE, PORT_FILE};

use crate::lock::LaunchLock;
use crate::probe::ready;
use crate::process::{self, Command, Stdio, alive, private_dir};

const POLL: Duration = Duration::from_millis(100);
const START_WAIT: Duration = Duration::from_secs(30);
/// `vekktord run` gives each of its children 10 s to stop.
const STOP_WAIT: Duration = Duration::from_secs(25);
const LOG_TAIL_LINES: usize = 80;
const NOT_INSTALLED: &str = "vekktord isn't installed. Run vktr install.";

pub enum Status {
    NotInstalled,
    Stopped,
    Running { pid: i32, port: u16 },
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Status::NotInstalled => f.write_str(NOT_INSTALLED),
            Status::Stopped => f.write_str("vekktord isn't running."),
            Status::Running { pid, port } => {
                write!(f, "vekktord is running on 127.0.0.1:{port} (pid {pid}).")
            }
        }
    }
}

/// Where `vktr install` puts the daemon.
pub fn installed(home: &Path) -> PathBuf {
    home.join("bin").join(platform::exe_name("vekktord"))
}

/// The daemon `launch` and `pair` run: the one `VKTR_DAEMON` names, which the desktop app sets
/// to the daemon packaged with it, or else the installed one. With nothing installed, a daemon
/// packaged beside this `vktr` is used, so the app's own `vktr` works from a terminal too.
pub fn chosen(home: &Path) -> PathBuf {
    if let Some(named) = std::env::var_os(DAEMON_ENV).filter(|path| !path.is_empty()) {
        return PathBuf::from(named);
    }
    let installed = installed(home);
    if installed.is_file() {
        return installed;
    }
    packaged()
        .filter(|path| path.is_file())
        .unwrap_or(installed)
}

/// A `vekktord` beside this `vktr`, as in the desktop app's bundle.
fn packaged() -> Option<PathBuf> {
    let vktr = std::env::current_exe().ok()?;
    Some(vktr.parent()?.join(platform::exe_name("vekktord")))
}

pub fn launch(home: &Path, vekktord: &Path) -> anyhow::Result<LaunchOutput> {
    if !vekktord.is_file() {
        anyhow::bail!(NOT_INSTALLED);
    }
    let _lock = LaunchLock::acquire(home)?;
    launch_locked(home, vekktord)
}

/// `launch` for a caller already holding the `LaunchLock`; taking it again here would wait on
/// itself.
pub fn launch_locked(home: &Path, vekktord: &Path) -> anyhow::Result<LaunchOutput> {
    // A live daemon can be slow to answer while it is busy or restarting `serve`. Replacing it
    // would start a second runner on the same database, so it is only ever waited for.
    if let Some(pid) = read_pid(home).filter(|pid| is_vekktord(home, *pid)) {
        let deadline = Instant::now() + START_WAIT;
        while Instant::now() < deadline && alive(pid) {
            if let Some(port) = read_port(home)
                && ready(port)
            {
                return Ok(LaunchOutput {
                    port,
                    adopted: true,
                });
            }
            std::thread::sleep(POLL);
        }
        anyhow::bail!("vekktord didn't start.");
    }
    // The port file stays: vekktord reuses the recorded port so tunnels to it survive a restart.
    remove_file(&home.join(PID_FILE))?;

    let logs = home.join("logs");
    private_dir(&logs)?;
    let log_path = logs.join("vekktord-run.log");
    let log = platform::private_file()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&log_path)?;
    // the daemon outlives `vktr`, so it must not hold the pipe our caller reads to its end
    platform::keep_std_handles_private();
    // the home goes in `VKTR_HOME`, not `--home`: the flag makes vekktord start a fresh copy of
    // itself, which on Windows (no `exec`) would be a second process under a different pid
    let mut child = process::in_own_group(vekktord)
        .arg("run")
        .env(HOME_ENV, home)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .env("VKTR_BIN", std::env::current_exe()?)
        .spawn()?;
    let group = i32::try_from(child.id())?;

    // The child is never waited on: dropping it neither kills nor reaps it, and `vktr` exits
    // once the daemon answers.
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline && matches!(child.try_status(), Ok(None)) {
        // vekktord writes its pid file before its port file, so for a moment after the pid file
        // names the child the port file can still hold the previous daemon's port.
        if read_pid(home) == Some(group)
            && let Some(port) = read_port(home)
            && ready(port)
        {
            return Ok(LaunchOutput {
                port,
                adopted: false,
            });
        }
        std::thread::sleep(POLL);
    }

    let text = std::fs::read_to_string(&log_path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    for line in &lines[lines.len().saturating_sub(LOG_TAIL_LINES)..] {
        eprintln!("{line}");
    }
    // the child leads its own group (`process::in_own_group`); nothing else is touched
    platform::terminate_group(child.id()).ok();
    anyhow::bail!(
        "vekktord didn't start. Its log is at {}.",
        log_path.display()
    )
}

/// `vekktord pair:create --json`'s token.
pub fn pair(home: &Path, vekktord: &Path) -> anyhow::Result<PairingToken> {
    if !vekktord.is_file() {
        anyhow::bail!(NOT_INSTALLED);
    }
    let result = process::checked(
        Command::new(vekktord)
            .arg("--home")
            .arg(home)
            .args(["pair:create", "--json"]),
        "vekktord pair:create",
    )?;
    let stdout = String::from_utf8(result.stdout)?;
    let line = stdout
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default();
    Ok(serde_json::from_str(line)?)
}

/// `Ok(false)` when nothing was running.
/// Leaves the port file, which the next start reuses.
pub fn stop(home: &Path) -> anyhow::Result<bool> {
    let Some(pid) = read_pid(home).filter(|pid| is_vekktord(home, *pid)) else {
        remove_file(&home.join(PID_FILE))?;
        return Ok(false);
    };
    shut_down(pid)?;
    let deadline = Instant::now() + STOP_WAIT;
    while alive(pid) {
        if Instant::now() >= deadline {
            anyhow::bail!("vekktord didn't stop.");
        }
        std::thread::sleep(POLL);
    }
    remove_file(&home.join(PID_FILE))?;
    Ok(true)
}

pub fn status(home: &Path) -> Status {
    if !chosen(home).is_file() {
        return Status::NotInstalled;
    }
    match (read_pid(home), read_port(home)) {
        (Some(pid), Some(port)) if is_vekktord(home, pid) => Status::Running { pid, port },
        _ => Status::Stopped,
    }
}

/// The pid file outlives a crash, a SIGKILL or a reboot, and its pid can then belong to another
/// process of this user, so a live pid counts as the daemon only when it runs a binary this
/// `vktr` would start: the installed one, the one `VKTR_DAEMON` names, or the one packaged
/// beside this `vktr`. The last two matter for the desktop app's daemon: unrecognized, it would
/// be started a second time on the same database, and `stop` would drop its pid file.
fn is_vekktord(home: &Path, pid: i32) -> bool {
    if !alive(pid) {
        return false;
    }
    let Some(running) = executable(pid) else {
        return false;
    };
    [Some(installed(home)), Some(chosen(home)), packaged()]
        .into_iter()
        .flatten()
        .filter_map(|path| platform::canonicalize(path).ok())
        .any(|known| known == running)
}

/// `vktr install` renames a new binary over a running daemon's; Linux then still reports the old
/// path (`platform::executable` drops the " (deleted)" suffix), so the daemon is still recognized.
fn executable(pid: i32) -> Option<PathBuf> {
    platform::executable(u32::try_from(pid).ok()?)
}

/// Asks `vekktord run` to stop. On Unix that is SIGTERM to its pid, after which it gives each of
/// its children time to stop. Windows has no signal for a windowless process, so there the daemon
/// and everything it started are ended at once; its SQLite database is WAL-journaled and survives
/// that.
fn shut_down(pid: i32) -> anyhow::Result<()> {
    let pid = u32::try_from(pid)?;
    if cfg!(windows) {
        platform::kill_group(pid)?;
    } else {
        platform::terminate(pid)?;
    }
    Ok(())
}

fn read_pid(home: &Path) -> Option<i32> {
    read_number(&home.join(PID_FILE))
}

fn read_port(home: &Path) -> Option<u16> {
    read_number(&home.join(PORT_FILE)).filter(|port| *port != 0)
}

fn read_number<T: std::str::FromStr>(path: &Path) -> Option<T> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
