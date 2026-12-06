//! `launch`, `pair`, `status` and `stop`: adopt a running `vekktord run`, or start one.

use std::fmt;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use protocol::PairingToken;
use protocol::cli::LaunchOutput;
use protocol::home::{PID_FILE, PORT_FILE};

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
    home.join("bin").join("vekktord")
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
    let log = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&log_path)?;
    let mut child = process::in_own_group(vekktord)
        .arg("--home")
        .arg(home)
        .arg("run")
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
    // SAFETY: a negative pid signals the process group the child leads; nothing else is touched.
    unsafe { libc::kill(-group, libc::SIGTERM) };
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
pub fn stop(home: &Path) -> anyhow::Result<bool> {
    let Some(pid) = read_pid(home).filter(|pid| is_vekktord(home, *pid)) else {
        remove_run_files(home)?;
        return Ok(false);
    };
    // SAFETY: plain SIGTERM to the pid `vekktord run` recorded for itself.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let deadline = Instant::now() + STOP_WAIT;
    while alive(pid) {
        if Instant::now() >= deadline {
            anyhow::bail!("vekktord didn't stop.");
        }
        std::thread::sleep(POLL);
    }
    remove_run_files(home)?;
    Ok(true)
}

pub fn status(home: &Path) -> Status {
    if !installed(home).is_file() {
        return Status::NotInstalled;
    }
    match (read_pid(home), read_port(home)) {
        (Some(pid), Some(port)) if is_vekktord(home, pid) => Status::Running { pid, port },
        _ => Status::Stopped,
    }
}

/// The pid file outlives a crash, a SIGKILL or a reboot, and its pid can then belong to another
/// process of this user, so a live pid counts as the daemon only when it runs the installed binary.
fn is_vekktord(home: &Path, pid: i32) -> bool {
    alive(pid)
        && match (executable(pid), std::fs::canonicalize(installed(home))) {
            (Some(running), Ok(installed)) => running == installed,
            _ => false,
        }
}

#[cfg(target_os = "linux")]
fn executable(pid: i32) -> Option<PathBuf> {
    let link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    // `vktr install` renames a new binary over a running daemon's; the kernel then reports the
    // old one's path with this suffix.
    let path = link.to_str()?;
    Some(PathBuf::from(
        path.strip_suffix(" (deleted)").unwrap_or(path),
    ))
}

#[cfg(target_os = "macos")]
fn executable(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable for the length passed, and the call writes at most that many
    // bytes and returns how many it wrote.
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
    buffer.truncate(length);
    std::fs::canonicalize(std::ffi::OsStr::from_bytes(&buffer)).ok()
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

fn remove_run_files(home: &Path) -> std::io::Result<()> {
    for file in [PID_FILE, PORT_FILE] {
        remove_file(&home.join(file))?;
    }
    Ok(())
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
