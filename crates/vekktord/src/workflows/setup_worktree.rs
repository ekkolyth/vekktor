use std::ffi::OsString;
use std::path::{Path, PathBuf};

use laravel::process::Process;
use laravel::queue::Queueable;
use laravel::str::Ulid;
use laravel::time::ToSpan;
use laravel::workflow::{Run, workflow};
use serde::{Deserialize, Serialize};

use crate::models::{Project, SetupStatus, Worktree};
use crate::{diagnostics, git, worktrees};

const COMMAND_TIMEOUT_MINUTES: i64 = 10;
// The step's clock starts before the process's (two row reads and the sandbox wrap come
// first), so the step gets a minute more: a hung command hits the process timeout, which
// `run_command` turns into `CommandOutcome::Failed`, and a retry resumes at that command.
// If the step timed out first, the run would fail outright and a retry would start over.
const STEP_TIMEOUT_MINUTES: i64 = COMMAND_TIMEOUT_MINUTES + 1;
const _: () = assert!(STEP_TIMEOUT_MINUTES > COMMAND_TIMEOUT_MINUTES);
const RETRY_WAIT_DAYS: i64 = 7;
const MEMORY_MAX_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const PREPARATION_FAILED: &str = "Worktree preparation failed";
pub const SETUP_STOPPED: &str = "Setup stopped unexpectedly. Retry it.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Prepared {
    /// `fresh`: this prepare made the checkout, so no command has run on it yet.
    Ready {
        commands: Vec<String>,
        fresh: bool,
    },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CommandOutcome {
    Succeeded,
    Failed(String),
}

#[derive(Queueable)]
pub struct SetupWorktree {
    pub worktree_id: Ulid,
}

#[workflow(name = "worktrees.setup")]
impl SetupWorktree {
    async fn handle(self, run: &Run) -> laravel::Result<()> {
        let id = self.worktree_id;
        let mut retries = run.inbox_for::<()>(worktrees::retry_token(id));

        // The first successful prepare fixes the command list for the life of this run.
        let mut commands: Option<Vec<String>> = None;
        let mut next_command = 0;
        let mut attempt = 0;
        loop {
            // Every attempt prepares first: after a failure the checkout may have been removed
            // (and restored), and prepare reuses a checkout that is still there.
            let prepared = run
                .step(format!("prepare attempt {attempt}"), prepare(id))
                .tries(1)
                .await?;
            let failure = match prepared {
                Prepared::Failed(error) => Some(error),
                Prepared::Ready {
                    commands: listed,
                    fresh,
                } => {
                    if fresh {
                        next_command = 0;
                    }
                    let list = commands.get_or_insert(listed).clone();
                    let mut failure = None;
                    for (index, command) in list.into_iter().enumerate().skip(next_command) {
                        let outcome = run
                            .step(
                                format!("command {index} attempt {attempt}"),
                                run_command(id, command),
                            )
                            .tries(1)
                            .timeout(STEP_TIMEOUT_MINUTES.minutes())
                            .await?;
                        if let CommandOutcome::Failed(error) = outcome {
                            next_command = index;
                            failure = Some(error);
                            break;
                        }
                    }
                    failure
                }
            };
            let Some(error) = failure else { break };
            run.step(format!("failed attempt {attempt}"), mark_failed(id, error))
                .await?;
            if retries
                .next()
                .timeout(RETRY_WAIT_DAYS.days())
                .await?
                .is_none()
            {
                return Ok(());
            }
            attempt += 1;
        }

        run.step("ready", async move {
            worktrees::mark(id, SetupStatus::Ready, None)
                .await
                .map(drop)
        })
        .await
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        worktrees::mark(
            self.worktree_id,
            SetupStatus::Failed,
            Some(SETUP_STOPPED.to_owned()),
        )
        .await
        .map(drop)
    }
}

/// Stores the failure redacted.
async fn mark_failed(worktree_id: Ulid, error: String) -> laravel::Result<()> {
    worktrees::mark(
        worktree_id,
        SetupStatus::Failed,
        Some(diagnostics::diagnostic(&error)),
    )
    .await
    .map(drop)
}

async fn prepare(worktree_id: Ulid) -> laravel::Result<Prepared> {
    let worktree = worktrees::mark(worktree_id, SetupStatus::Running, None).await?;
    let project = Project::find_or_fail(worktree.project_id).await?;
    let path = worktrees::path_for(project.id, &worktree.folder);
    let fresh = match worktrees::ensure_checkout(&project, &worktree, &path).await {
        Ok(fresh) => fresh,
        Err(error) => return Ok(Prepared::Failed(error)),
    };
    worktrees::record_path(worktree_id, &path).await?;
    if let Err(error) = worktrees::copy_env_files(&project, &path).await {
        return Ok(Prepared::Failed(error));
    }
    Ok(Prepared::Ready {
        commands: project.setup_commands.0.clone(),
        fresh,
    })
}

/// Every path is resolved first: the sandbox refuses a path that runs through a symlink.
fn setup_policy(git_dir: PathBuf, worktree_path: &Path) -> sandbox::Policy {
    let mut writable = vec![git::resolved(worktree_path), git_dir];
    writable.extend(git::user_cache_dirs());
    sandbox::Policy {
        writable,
        readable: Vec::new(),
        hidden: vec![git::runner_home()],
        memory_max_bytes: Some(MEMORY_MAX_BYTES),
        allow_network: true,
    }
}

async fn run_command(worktree_id: Ulid, command: String) -> laravel::Result<CommandOutcome> {
    let worktree = Worktree::find_or_fail(worktree_id).await?;
    let project = Project::find_or_fail(worktree.project_id).await?;
    let path: PathBuf = git::resolved(&worktrees::path_for(project.id, &worktree.folder));
    let git_dir = match git::common_dir(Path::new(&project.path)).await {
        Ok(git_dir) => git_dir,
        Err(error) => return Ok(CommandOutcome::Failed(error.message)),
    };
    let arguments = [OsString::from("-c"), OsString::from(command)];
    let wrapped = match sandbox::native().wrap(
        Path::new("/bin/sh"),
        &arguments,
        &path,
        &setup_policy(git_dir, &path),
    ) {
        Ok(wrapped) => wrapped,
        Err(error) => return Ok(CommandOutcome::Failed(error.to_string())),
    };
    // macOS: the private TMPDIR the sandbox made for this one process; removed after it exits.
    let temp_dir = wrapped.temp_dir;
    let mut process =
        Process::new(std::iter::once(wrapped.program.into_os_string()).chain(wrapped.args))
            .path(&path)
            .timeout(COMMAND_TIMEOUT_MINUTES.minutes());
    for name in wrapped.env_remove {
        process = process.remove_env(name);
    }
    let outcome = match process.run().await {
        Ok(result) if result.successful() => CommandOutcome::Succeeded,
        Ok(result) => CommandOutcome::Failed(git::tail(&result.error_output(), PREPARATION_FAILED)),
        Err(error) => CommandOutcome::Failed(error.to_string()),
    };
    if let Some(dir) = temp_dir {
        tokio::fs::remove_dir_all(dir).await.ok();
    }
    Ok(outcome)
}
