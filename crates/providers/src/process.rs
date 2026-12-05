use protocol::process::ProcessIdentity;

/// The identity of the process `pid` right now. `None` when it is gone or the OS has no reader.
/// A provider process leads its own group, so its pid is the group id.
pub fn identity(pid: i32) -> Option<ProcessIdentity> {
    Some(ProcessIdentity {
        pgid: pid,
        started: start_token(pid)?,
    })
}

#[cfg(target_os = "linux")]
fn start_token(pid: i32) -> Option<String> {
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
fn start_token(pid: i32) -> Option<String> {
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
fn start_token(_pid: i32) -> Option<String> {
    None
}

pub fn kill_group(group: Option<u32>) {
    let Some(group) = group.and_then(|group| i32::try_from(group).ok()) else {
        return;
    };
    // SAFETY: killpg only sends a signal. The group id is the provider process's pid, because it was
    // spawned with process_group(0); once every member is gone the call fails with ESRCH, which is ignored.
    unsafe {
        libc::killpg(group, libc::SIGKILL);
    }
}
