use std::ffi::OsString;
use std::path::{Path, PathBuf};

use laravel::process::{Process, ProcessTimedOut};
use laravel::time::ToSpan;

// Config that stops git running hooks or a file-system monitor. It does not stop a program named
// by the repository's own config or attributes (a `filter.<x>.smudge`, `core.sshCommand`); a
// turn can write to a clone's `.git`, so the calls that could launch one (`fetch`,
// `worktree add`, and the `status` that checks a worktree before its removal) go through
// `git_sandboxed`.
const SAFE_CONFIG: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];
pub const DEFAULT_TIMEOUT_SECONDS: i64 = 120;
pub const NETWORK_TIMEOUT_SECONDS: i64 = 300;
pub const FAILED: &str = "Git command failed";
const STDERR_LINES: usize = 20;
const STDERR_CHARS: usize = 2_000;
// git(1) ENVIRONMENT: directories git doesn't chdir up into while looking for a repository;
// the working directory itself is still searched.
const CEILING: &str = "GIT_CEILING_DIRECTORIES";

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct GitError {
    pub message: String,
}

struct Finished {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// The path as the sandbox wants it: symlinks resolved. A path that doesn't exist yet stays as
/// written.
pub fn resolved(path: &Path) -> PathBuf {
    platform::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Package-manager caches under the user's home that setup commands and git may write to.
pub fn user_cache_dirs() -> Vec<PathBuf> {
    let user_home = crate::home::user_home();
    [
        user_home.join(".cache"),
        user_home.join(".bun/install/cache"),
    ]
    .into_iter()
    .map(|path| resolved(&path))
    .filter(|path| path.exists())
    .collect()
}

/// The runner home, symlinks resolved; the sandbox hides it.
pub fn runner_home() -> PathBuf {
    resolved(&laravel::config().app.base_path)
}

fn git_policy(writable: &[PathBuf]) -> sandbox::Policy {
    let mut paths: Vec<PathBuf> = writable.iter().map(|path| resolved(path)).collect();
    paths.extend(user_cache_dirs());
    sandbox::Policy {
        writable: paths,
        readable: Vec::new(),
        hidden: vec![runner_home()],
        memory_max_bytes: None,
        allow_network: true,
    }
}

async fn run(
    cwd: &Path,
    args: &[&str],
    timeout_seconds: i64,
    policy: Option<sandbox::Policy>,
    index: Option<&Path>,
) -> Result<Finished, GitError> {
    let arguments: Vec<OsString> = SAFE_CONFIG.iter().chain(args).map(OsString::from).collect();
    let mut temp_dir = None;
    let mut process = match policy {
        None => Process::new(std::iter::once(OsString::from("git")).chain(arguments)),
        Some(policy) => {
            let wrapped = sandbox::native()
                .wrap(Path::new("git"), &arguments, cwd, &policy)
                .map_err(|error| GitError {
                    message: error.to_string(),
                })?;
            temp_dir = wrapped.temp_dir;
            let mut process =
                Process::new(std::iter::once(wrapped.program.into_os_string()).chain(wrapped.args));
            for name in wrapped.env_remove {
                process = process.remove_env(name);
            }
            process
        }
    }
    .path(cwd)
    .timeout(timeout_seconds.seconds());
    // Git looks for a repository in `cwd` only, never in a folder above it: a project folder
    // that isn't a repository, or a stray folder where a checkout should be, must not reach an
    // enclosing repository (a dotfiles repo at `~`, or the checkout a test runs in).
    if let Some(parent) = cwd.parent() {
        process = process.env(CEILING, parent);
    }
    if let Some(index) = index {
        process = process.env("GIT_INDEX_FILE", index);
    }
    let outcome = process.run().await;
    if let Some(dir) = temp_dir {
        tokio::fs::remove_dir_all(dir).await.ok();
    }
    match outcome {
        Ok(result) => Ok(Finished {
            code: result.exit_code(),
            stdout: result.output().into_owned(),
            stderr: result.error_output().into_owned(),
        }),
        Err(error) if error.is::<ProcessTimedOut>() => Err(GitError {
            message: format!("Command timed out after {}ms", timeout_seconds * 1_000),
        }),
        Err(error) => Err(GitError {
            message: error.to_string(),
        }),
    }
}

pub async fn git(cwd: &Path, args: &[&str]) -> Result<String, GitError> {
    git_with_timeout(cwd, args, DEFAULT_TIMEOUT_SECONDS).await
}

pub async fn git_with_timeout(
    cwd: &Path,
    args: &[&str],
    timeout_seconds: i64,
) -> Result<String, GitError> {
    succeeded(run(cwd, args, timeout_seconds, None, None).await?)
}

/// The repository's git folder, symlinks resolved. `<repository>/.git` can be a file pointing
/// elsewhere (`clone --separate-git-dir`, a submodule), and a linked worktree shares its folder.
pub async fn common_dir(repository: &Path) -> Result<PathBuf, GitError> {
    let common = git(
        repository,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    Ok(resolved(Path::new(common.trim())))
}

/// The checkout's own git folder, symlinks resolved: `<common>/worktrees/<id>` for a linked
/// worktree.
pub async fn git_dir(checkout: &Path) -> Result<PathBuf, GitError> {
    let dir = git(checkout, &["rev-parse", "--absolute-git-dir"]).await?;
    Ok(resolved(Path::new(dir.trim())))
}

/// Runs git inside the sandbox with network access, able to write only to `writable` (the
/// project's `.git`, the worktree being made) and the user's caches. The runner home is hidden.
pub async fn git_sandboxed(
    cwd: &Path,
    args: &[&str],
    timeout_seconds: i64,
    writable: &[PathBuf],
) -> Result<String, GitError> {
    let mut policy = git_policy(writable);
    if writable.is_empty() {
        let checkout = resolved(cwd);
        let home = runner_home();
        // Managed checkouts live under the hidden runner home. Linux also gives Git a private /tmp.
        let managed = checkout
            .strip_prefix(home.join("worktrees"))
            .is_ok_and(|relative| relative.components().count() == 2);
        if managed {
            let common = common_dir(cwd).await?;
            if common.starts_with("/tmp")
                && !common.starts_with(&home)
                && !home.starts_with(&common)
                && common.ends_with(".git")
            {
                policy.readable.push(common);
            }
            policy.readable.push(checkout);
        }
    }
    succeeded(run(cwd, args, timeout_seconds, Some(policy), None).await?)
}

fn succeeded(finished: Finished) -> Result<String, GitError> {
    if finished.code == Some(0) {
        Ok(finished.stdout.trim_end().to_owned())
    } else {
        Err(GitError {
            message: tail(&finished.stderr, FAILED),
        })
    }
}

/// The exit code and stderr, for commands whose non-zero codes carry meaning
/// (`show-ref --quiet`). A signal-killed git has no code and is an error.
pub async fn exit_code(cwd: &Path, args: &[&str]) -> Result<(i32, String), GitError> {
    let finished = run(cwd, args, DEFAULT_TIMEOUT_SECONDS, None, None).await?;
    match finished.code {
        Some(code) => Ok((code, finished.stderr)),
        None => Err(GitError {
            message: tail(&finished.stderr, FAILED),
        }),
    }
}

/// The last 20 lines of stderr, then the last 2,000 characters of those.
pub fn tail(stderr: &str, fallback: &str) -> String {
    let lines: Vec<&str> = stderr.trim_end().lines().collect();
    let kept = lines[lines.len().saturating_sub(STDERR_LINES)..].join("\n");
    let chars: Vec<char> = kept.chars().collect();
    let text: String = chars[chars.len().saturating_sub(STDERR_CHARS)..]
        .iter()
        .collect();
    if text.trim().is_empty() {
        fallback.to_owned()
    } else {
        text
    }
}

pub async fn indexed(
    cwd: &Path,
    args: &[&str],
    common: &Path,
    index: &Path,
) -> Result<String, GitError> {
    succeeded(
        run(
            cwd,
            args,
            DEFAULT_TIMEOUT_SECONDS,
            Some(git_policy(&[cwd.to_owned(), common.to_owned()])),
            Some(index),
        )
        .await?,
    )
}
