use std::path::Path;

use laravel::process::{Process, ProcessTimedOut};
use laravel::time::ToSpan;

// A turn can write to a clone's `.git`, so nothing in it may make the daemon's own git
// calls execute a program.
const SAFE_CONFIG: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];
const DEFAULT_TIMEOUT_SECONDS: i64 = 120;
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

async fn run(cwd: &Path, args: &[&str], timeout_seconds: i64) -> Result<Finished, GitError> {
    let command = std::iter::once("git")
        .chain(SAFE_CONFIG)
        .chain(args.iter().copied());
    let mut process = Process::new(command)
        .path(cwd)
        .timeout(timeout_seconds.seconds());
    // Git looks for a repository in `cwd` only, never in a folder above it: a project folder
    // that isn't a repository, or a stray folder where a checkout should be, must not reach an
    // enclosing repository (a dotfiles repo at `~`, or the checkout a test runs in).
    if let Some(parent) = cwd.parent() {
        process = process.env(CEILING, parent);
    }
    match process.run().await {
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
    let finished = run(cwd, args, timeout_seconds).await?;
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
    let finished = run(cwd, args, DEFAULT_TIMEOUT_SECONDS).await?;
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
