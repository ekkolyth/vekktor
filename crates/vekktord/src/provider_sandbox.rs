use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use laravel::process::{Process, ProcessResult};
use laravel::time::ToSpan;

use crate::git;

// A turn may write the provider config that the daemon's own provider calls load (titles,
// usage, sign-in, status, session delete), and a hook or MCP server planted there runs as
// whatever process loads it. So those calls get no more than a turn: the runner home is
// hidden, the provider config stays writable for sign-in, and there is no memory cap, which
// needs a user systemd.

fn user_home() -> PathBuf {
    git::resolved(&PathBuf::from(std::env::var_os("HOME").unwrap_or_default()))
}

/// The provider config a turn and a sign-in write, symlinks resolved.
pub fn config_paths(user_home: &Path) -> Vec<PathBuf> {
    [".claude", ".claude.json", ".codex"]
        .iter()
        .map(|name| git::resolved(&user_home.join(name)))
        .collect()
}

pub fn policy() -> sandbox::Policy {
    let home = git::runner_home();
    sandbox::Policy {
        writable: config_paths(&user_home()),
        // the managed Codex install
        readable: vec![home.join("tools")],
        hidden: vec![home],
        memory_max_bytes: None,
        allow_network: true,
    }
}

/// The sandbox skips a writable path that doesn't exist, which would leave a first sign-in
/// unable to save its credentials.
fn create_config(user_home: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(user_home.join(".claude"))?;
    std::fs::create_dir_all(user_home.join(".codex"))?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(user_home.join(".claude.json"))
    {
        Ok(mut file) => std::io::Write::write_all(&mut file, b"{}\n"),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// `program` wrapped in the provider sandbox, starting in `cwd`. The caller removes the
/// command's `temp_dir` once the process exits.
pub fn wrap(
    program: &Path,
    args: &[OsString],
    cwd: &Path,
) -> anyhow::Result<sandbox::WrappedCommand> {
    create_config(&user_home())?;
    sandbox::native().wrap(program, args, &git::resolved(cwd), &policy())
}

/// Runs `command` (program first) in the provider sandbox.
pub async fn run<S: Into<OsString>>(
    command: impl IntoIterator<Item = S>,
    cwd: &Path,
    timeout_seconds: i64,
) -> laravel::Result<ProcessResult> {
    let mut words = command.into_iter().map(Into::into);
    let program = PathBuf::from(words.next().unwrap_or_default());
    let args: Vec<OsString> = words.collect();
    let wrapped = wrap(&program, &args, cwd)?;
    let mut process =
        Process::new(std::iter::once(wrapped.program.into_os_string()).chain(wrapped.args))
            .path(cwd)
            .timeout(timeout_seconds.seconds());
    for name in wrapped.env_remove {
        process = process.remove_env(name);
    }
    let result = process.run().await;
    if let Some(dir) = wrapped.temp_dir {
        tokio::fs::remove_dir_all(dir).await.ok();
    }
    result
}
