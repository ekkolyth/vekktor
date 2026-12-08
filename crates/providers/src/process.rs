use protocol::process::ProcessIdentity;

/// The identity of the process `pid` right now. `None` when it is gone or the OS has no reader.
/// A provider process leads its own group, so its pid is the group id.
pub fn identity(pid: i32) -> Option<ProcessIdentity> {
    Some(ProcessIdentity {
        pgid: pid,
        started: platform::start_token(u32::try_from(pid).ok()?)?,
    })
}

/// Kills the group a provider process leads (spawned through `platform::own_group`). A group that
/// is already gone is not an error.
pub fn kill_group(group: Option<u32>) {
    if let Some(group) = group {
        platform::kill_group(group).ok();
    }
}
