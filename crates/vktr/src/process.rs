//! Every child process `vktr` starts goes through here: the workspace denies std's blocking
//! `Command` methods, so commands are smol's, driven to completion with `smol::block_on`.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

pub use smol::process::{Command, ExitStatus, Output, Stdio};

pub fn output(command: &mut Command) -> io::Result<Output> {
    smol::block_on(command.output())
}

pub fn status(command: &mut Command) -> io::Result<ExitStatus> {
    smol::block_on(command.status())
}

/// A command whose child leads its own process group (`platform::own_group`), so killing the
/// group reaches everything it starts. async-process has no such option; its
/// `From<std::process::Command>` keeps every setting of the std command except stdio, which the caller sets on the returned command.
pub fn in_own_group(program: impl AsRef<OsStr>) -> Command {
    let mut command = std::process::Command::new(program);
    platform::own_group(&mut command);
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

/// The process `pid` exists. Zero and negative pids never name one process.
pub fn alive(pid: i32) -> bool {
    u32::try_from(pid).is_ok_and(platform::alive)
}

/// Creates `path` and its missing parents, readable only by this user.
pub fn private_dir(path: &Path) -> io::Result<()> {
    platform::private_dir(path)
}
