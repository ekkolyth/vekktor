use std::fs::{DirBuilder, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};

pub fn own_group(command: &mut std::process::Command) -> &mut std::process::Command {
    command.process_group(0)
}

pub fn no_window(command: &mut std::process::Command) -> &mut std::process::Command {
    command
}

pub fn keep_std_handles_private() {}

fn signal_group(leader: u32, signal: libc::c_int) -> io::Result<()> {
    let group = libc::pid_t::try_from(leader).map_err(io::Error::other)?;
    // SAFETY: killpg only sends a signal. The group id is the leader's pid because it was spawned
    // with process_group(0); the kernel keeps that number reserved while any member is alive.
    // Once every member is gone the call fails with ESRCH, which is not an error here.
    if unsafe { libc::killpg(group, signal) } == 0 {
        return Ok(());
    }
    ignore_missing(io::Error::last_os_error())
}

pub fn kill_group(leader: u32) -> io::Result<()> {
    signal_group(leader, libc::SIGKILL)
}

pub fn terminate_group(leader: u32) -> io::Result<()> {
    signal_group(leader, libc::SIGTERM)
}

pub fn terminate(pid: u32) -> io::Result<()> {
    let pid = libc::pid_t::try_from(pid).map_err(io::Error::other)?;
    // SAFETY: kill only sends a signal; pid > 1 names one process.
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        return Ok(());
    }
    ignore_missing(io::Error::last_os_error())
}

fn ignore_missing(error: io::Error) -> io::Result<()> {
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

pub fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists; nothing is delivered.
    let exists = unsafe { libc::kill(pid, 0) } == 0;
    exists || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(target_os = "linux")]
pub fn start_token(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // the command name (field 2) may hold spaces and parentheses, so count fields after the last ')'
    let after_command = &stat[stat.rfind(')')? + 1..];
    // field 22 `starttime` is the 20th field from field 3 on; it counts clock ticks since boot
    let start_ticks = after_command.split_whitespace().nth(19)?;
    // ticks repeat across reboots, so the boot id goes first
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{}:{start_ticks}", boot_id.trim()))
}

#[cfg(target_os = "macos")]
pub fn start_token(pid: u32) -> Option<String> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is a zeroed proc_bsdinfo of exactly `size` bytes, and proc_pidinfo writes
    // at most `size` bytes into it.
    let (filled, info) = unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let filled =
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size);
        (filled, info)
    };
    (filled == size).then(|| format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn start_token(_pid: u32) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub fn executable(pid: u32) -> Option<PathBuf> {
    let link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    // a binary renamed over while running is reported with this suffix
    let path = link.to_str()?;
    Some(PathBuf::from(
        path.strip_suffix(" (deleted)").unwrap_or(path),
    ))
}

#[cfg(target_os = "macos")]
pub fn executable(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable for the length passed, and the call writes at most that many
    // bytes and returns how many it wrote.
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
    buffer.truncate(length);
    crate::canonicalize(std::ffi::OsStr::from_bytes(&buffer)).ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn executable(_pid: u32) -> Option<PathBuf> {
    None
}

pub fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

pub fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.mode(0o600);
    options
}

pub fn set_executable(path: &Path) -> io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

pub fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

pub fn candidates(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

pub fn sync_dir(path: &Path) -> io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}
