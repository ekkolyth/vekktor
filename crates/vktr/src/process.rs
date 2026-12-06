//! Every child process `vktr` starts goes through here: the workspace denies std's blocking
//! `Command` methods, so commands are smol's, driven to completion with `smol::block_on`.

use std::ffi::OsStr;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

pub use smol::process::{Command, ExitStatus, Output, Stdio};

pub fn output(command: &mut Command) -> io::Result<Output> {
    smol::block_on(command.output())
}

pub fn status(command: &mut Command) -> io::Result<ExitStatus> {
    smol::block_on(command.status())
}

/// A command whose child leads its own process group, so `kill(-pid, ..)` reaches everything it
/// starts. async-process has no `process_group`; its `From<std::process::Command>` keeps every
/// setting of the std command except stdio, which the caller sets on the returned command.
pub fn in_own_group(program: impl AsRef<OsStr>) -> Command {
    let mut command = std::process::Command::new(program);
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    Command::from(command)
}

/// Runs `command` and fails with its last error line (else its last line) when it exits non-zero.
pub fn checked(command: &mut Command, name: &str) -> anyhow::Result<Output> {
    let result = output(command).map_err(|error| anyhow::anyhow!("{name}: {error}"))?;
    if result.status.success() {
        return Ok(result);
    }
    let stderr = String::from_utf8_lossy(&result.stderr);
    Err(anyhow::anyhow!(
        protocol::cli::failure_line(&stderr)
            .unwrap_or_else(|| format!("{name} exited with {}", result.status))
    ))
}

/// `kill(pid, 0)`: the process exists and this user may signal it. Zero and negative pids name
/// process groups, never one process.
pub fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists; nothing is delivered.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// Creates `path` and its missing parents, readable only by this user.
pub fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}
