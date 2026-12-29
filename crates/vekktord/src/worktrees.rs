use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use laravel::db;
use laravel::model::{create, update};
use laravel::str::Ulid;
use laravel::time::Timestamp;
use laravel::workflow::{self, Resumed};
use protocol::Entity;
use tokio::io::AsyncWriteExt;

use crate::changes;
use crate::commands::WRITE_ATTEMPTS;
use crate::errors::ApiError;
use crate::git::{self, GitError};
use crate::models::{Project, SetupStatus, Worktree};
use crate::workflows::SetupWorktree;

pub const REPOSITORY_NOT_READY: &str = "This project's repository isn't ready.";
const FOREIGN_FOLDER: &str = "Worktree does not belong to the project and thread";
const ENV_DIFFERS: &str = "Worktree env file differs from its source";
const ENV_NOT_DIRECTORY: &str = "Worktree env path contains a non-directory entry";
// A name is the ULID's first 8 characters, which change only every 1.024 s, so a second worktree
// made in the same project within that window collides and waits for the next one.
const NAME_ATTEMPTS: u32 = 3;
const NAME_WINDOW: std::time::Duration = std::time::Duration::from_millis(1_100);

pub const STOP_REPLIES: &str = "Stop the replies in this worktree before removing it.";
pub const SETUP_IN_PROGRESS: &str = "Wait for this worktree's setup to finish before removing it.";
pub const REMOVAL_IN_PROGRESS: &str = "This worktree is being removed. Try again in a moment.";
pub const DIRTY: &str = "Worktree contains modified or untracked files";
pub const REFUSED: &str = "Git refused worktree removal";

/// The database keeps microseconds; the change row must carry what a later read returns.
pub fn stored_precision(timestamp: Timestamp) -> Timestamp {
    Timestamp::from_microsecond(timestamp.as_microsecond()).unwrap_or(timestamp)
}

/// Removes the checkout and marks the row removed. The row stays so a later send on one of its
/// threads can restore it. Already removed → nothing to do.
///
/// The checks and the `removed_at` mark commit together, before git runs. While git works the
/// row reads "being removed" (`removed_at` set, `path` still set): no turn can start on it,
/// because a send on a removed worktree goes through `restore`, which refuses that state.
pub async fn remove(worktree: Worktree) -> laravel::Result<()> {
    if worktree.is_main {
        return Err(ApiError::Conflict("The main checkout cannot be removed.".into()).into());
    }
    let id = worktree.id;
    let claimed = db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let mut worktree = Worktree::find_or_fail(id).await?;
        if worktree.removed_at.is_some() {
            // Removed already: nothing to do. `path` still set means another removal is
            // running git; only `finish_removals` at boot finishes one that stopped.
            if worktree.path.is_some() {
                return Err(ApiError::Conflict(REMOVAL_IN_PROGRESS.to_owned()).into());
            }
            return Ok(None);
        }
        if worktree.has_active_turn().await? {
            return Err(ApiError::Conflict(STOP_REPLIES.to_owned()).into());
        }
        if matches!(
            worktree.setup_status,
            SetupStatus::Pending | SetupStatus::Running
        ) {
            return Err(ApiError::Conflict(SETUP_IN_PROGRESS.to_owned()).into());
        }
        update!(worktree {
            removed_at: Some(stored_precision(laravel::now().timestamp()))
        })
        .await?;
        changes::record(Entity::Worktree((&worktree).into())).await?;
        Ok(Some(worktree))
    })
    .await?;
    let Some(worktree) = claimed else {
        return Ok(());
    };
    let path = worktree.path.clone().unwrap_or_default();
    match finish(worktree).await {
        Ok(result) => result.map_err(|message| ApiError::Conflict(message).into()),
        Err(error) => {
            // a checkout that is still there (or can't be checked) goes back to removable;
            // one git already deleted stays for `finish_removals` to clear at boot
            if tokio::fs::try_exists(&path).await.unwrap_or(true) {
                db::transaction(async move |_tx| {
                    let mut worktree = Worktree::find_or_fail(id).await?;
                    update!(worktree { removed_at: None }).await?;
                    changes::record(Entity::Worktree((&worktree).into())).await
                })
                .await?;
            }
            Err(error)
        }
    }
}

/// Finishes removals that stopped while git ran (the daemon died mid-removal): `removed_at` and
/// `path` both set. `vekktord run` calls it once at boot, before its children start. A removal
/// git refuses puts its worktree back, which clients see through the change row.
pub async fn finish_removals() -> laravel::Result<()> {
    let stalled = Worktree::query()
        .filter(!Worktree::removed_at.is_null() & !Worktree::path.is_null())
        .get()
        .await?;
    for worktree in stalled {
        finish(worktree).await?.ok();
    }
    Ok(())
}

/// Runs `git worktree remove`, then clears `path`. Outside any transaction: git may take up to
/// 120 s and SQLite has one writer. A git refusal clears `removed_at` again and returns the
/// user-facing message.
async fn finish(worktree: Worktree) -> laravel::Result<Result<(), String>> {
    let mut worktree = worktree;
    let path = worktree.path.clone().unwrap_or_default();
    if tokio::fs::try_exists(&path).await? {
        let project = Project::find_or_fail(worktree.project_id).await?;
        if let Err(message) = remove_checkout(&project, &path).await {
            db::transaction(async move |_tx| {
                update!(worktree { removed_at: None }).await?;
                changes::record(Entity::Worktree((&worktree).into())).await
            })
            .await?;
            return Ok(Err(message.to_owned()));
        }
    }
    db::transaction(async move |_tx| {
        update!(worktree { path: None }).await?;
        changes::record(Entity::Worktree((&worktree).into())).await
    })
    .await?;
    Ok(Ok(()))
}

/// `git worktree remove` runs `git status` itself, which re-hashes a changed file through the
/// repository's `filter.<x>.clean`, a program a turn can plant in the config. So the dirty check
/// runs here, sandboxed, and the removal is forced (git then skips its own check). The sandbox
/// can't hold the removal itself: git deletes the checkout folder, which a bind-mounted
/// writable path refuses ("Device or resource busy").
async fn remove_checkout(project: &Project, path: &str) -> Result<(), &'static str> {
    let repository = Path::new(&project.path);
    let git_dir = git::common_dir(repository).await.map_err(|_| REFUSED)?;
    let writable = [git_dir, PathBuf::from(path)];
    let status = git::git_sandboxed(
        Path::new(path),
        &["status", "--porcelain", "--ignore-submodules=none"],
        git::DEFAULT_TIMEOUT_SECONDS,
        &writable,
    )
    .await
    .map_err(|_| REFUSED)?;
    if !status.is_empty() {
        return Err(DIRTY);
    }
    git::git(repository, &["worktree", "remove", "--force", "--", path])
        .await
        .map_err(|_| REFUSED)?;
    Ok(())
}

pub fn root() -> PathBuf {
    git::runner_home().join("worktrees")
}

pub fn path_for(project_id: Ulid, folder: &str) -> PathBuf {
    root().join(project_id.to_string()).join(folder)
}

pub fn naming(key: &str, id: Ulid) -> (String, String) {
    let id8 = id.to_string()[..8].to_lowercase();
    let name = format!("{key}-T/{id8}");
    let folder = name.replace('/', "-");
    (name, folder)
}

pub fn retry_token(worktree_id: Ulid) -> String {
    format!("worktrees.{worktree_id}.setup.retry")
}

pub fn unique_key(worktree_id: Ulid) -> String {
    format!("worktrees.{worktree_id}.setup")
}

/// Inserts a `pending` worktree and starts its setup. Run inside the caller's transaction; the
/// workflow starts when it commits.
pub async fn create(project: &Project) -> laravel::Result<Worktree> {
    from_branch(project, None).await
}

pub async fn main_checkout(project: &Project) -> laravel::Result<Worktree> {
    if let Some(row) = Worktree::query()
        .filter(Worktree::project_id.eq(project.id) & Worktree::is_main.eq(true))
        .first()
        .await?
    {
        return Ok(row);
    }
    let branch = current_branch(Path::new(&project.path))
        .await
        .ok_or_else(|| ApiError::Invalid(REPOSITORY_NOT_READY.into()))?;
    let now = stored_precision(laravel::now().timestamp());
    let row = create!(Worktree {
        id: laravel::str::ulid(),
        project_id: project.id,
        name: "Main checkout",
        folder: "main",
        branch,
        path: Some(project.path.clone()),
        is_main: true,
        setup_status: SetupStatus::Ready,
        created_at: now,
        last_used_at: now,
    })
    .await?;
    changes::record(Entity::Worktree((&row).into())).await?;
    Ok(row)
}

pub async fn current_branch(path: &Path) -> Option<String> {
    match git::git(path, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await {
        Ok(branch) => Some(branch),
        Err(_) => git::git(path, &["rev-parse", "--short", "HEAD"]).await.ok(),
    }
}

pub async fn from_branch(project: &Project, base: Option<&str>) -> laravel::Result<Worktree> {
    if let Some(name) = base
        && !crate::projects::branches(Path::new(&project.path))
            .await?
            .iter()
            .any(|b| b == name)
    {
        return Err(ApiError::Invalid("Select an existing branch.".into()).into());
    }
    if project.default_branch.is_none() && base.is_none() {
        return Err(ApiError::Invalid(REPOSITORY_NOT_READY.to_owned()).into());
    }
    let mut attempt = 1;
    let worktree = loop {
        let id = laravel::str::ulid();
        let (name, folder) = naming(&project.key, id);
        let now = stored_precision(laravel::now().timestamp());
        // a savepoint, so a name clash doesn't abort the caller's transaction
        let inserted = db::transaction(async |_tx| {
            create!(Worktree {
                id,
                project_id: project.id,
                name: name.as_str(),
                folder,
                branch: name.as_str(),
                base_branch: base.map(str::to_owned),
                setup_status: SetupStatus::Pending,
                created_at: now,
                last_used_at: now,
            })
            .await
        })
        .await;
        match inserted {
            Err(error) if db::is_unique_violation(&error) && attempt < NAME_ATTEMPTS => {
                attempt += 1;
                laravel::task::sleep(NAME_WINDOW).await;
            }
            inserted => break inserted?,
        }
    };
    changes::record(Entity::Worktree((&worktree).into())).await?;
    start_setup(worktree.id).await?;
    Ok(worktree)
}

pub async fn start_setup(worktree_id: Ulid) -> laravel::Result<()> {
    SetupWorktree { worktree_id }
        .start()
        .claim(retry_token(worktree_id))
        .unique(unique_key(worktree_id))
        .await?;
    Ok(())
}

/// Brings back a removed worktree for a new turn. Run inside the caller's transaction, then
/// call `resume_setup` after it commits. Refuses while a removal is still running git
/// (`removed_at` and `path` both set).
pub async fn restore(worktree: Worktree) -> laravel::Result<Worktree> {
    // Re-read inside the caller's transaction: the row the caller loaded may predate a removal.
    let mut worktree = Worktree::find_or_fail(worktree.id).await?;
    if worktree.removed_at.is_some() && worktree.path.is_some() {
        return Err(ApiError::Conflict(REMOVAL_IN_PROGRESS.to_owned()).into());
    }
    update!(worktree {
        removed_at: None,
        path: None,
        setup_status: SetupStatus::Pending,
        setup_error: None,
        last_used_at: stored_precision(laravel::now().timestamp()),
    })
    .await?;
    changes::record(Entity::Worktree((&worktree).into())).await?;
    Ok(worktree)
}

/// Wakes the setup run waiting for a retry, or starts a fresh one when none waits. Outside any
/// transaction, so `resume` can report whether a run took it.
pub async fn resume_setup(worktree_id: Ulid) -> laravel::Result<()> {
    if workflow::resume(retry_token(worktree_id), ()).await? == Resumed::NotFound {
        start_setup(worktree_id).await?;
    }
    Ok(())
}

/// Creates (or reuses) the git worktree. Returns whether it created the checkout, or the
/// user-facing failure message on error. An empty folder at `path` counts as absent: it is what
/// a daemon killed during `fetch` leaves behind.
pub async fn ensure_checkout(
    project: &Project,
    worktree: &Worktree,
    path: &Path,
) -> Result<bool, String> {
    let repository = Path::new(&project.path);
    let default_branch = worktree
        .base_branch
        .as_deref()
        .or(project.default_branch.as_deref())
        .ok_or(REPOSITORY_NOT_READY)?;
    if tokio::fs::try_exists(path).await.unwrap_or(false) && !is_empty_directory(path).await {
        let top_level = git::git(path, &["rev-parse", "--show-toplevel"])
            .await
            .map_err(|_| FOREIGN_FOLDER.to_owned())?;
        // Git prints the resolved path; `path` may run through a symlink, so compare both
        // resolved.
        let ours = platform::canonicalize(path).map_err(|_| FOREIGN_FOLDER.to_owned())?;
        let theirs = platform::canonicalize(&top_level).map_err(|_| FOREIGN_FOLDER.to_owned())?;
        return if ours == theirs {
            Ok(false)
        } else {
            Err(FOREIGN_FOLDER.to_owned())
        };
    }
    // The sandbox skips paths that don't exist, so the folder git fills has to exist first.
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|error| error.to_string())?;
    let created = create_worktree(worktree, repository, default_branch, path).await;
    if created.is_err() {
        // Empty only when git made nothing; a half-made checkout is left for the failure.
        tokio::fs::remove_dir(path).await.ok();
    }
    created.map(|()| true)
}

async fn is_empty_directory(path: &Path) -> bool {
    match tokio::fs::read_dir(path).await {
        Ok(mut entries) => matches!(entries.next_entry().await, Ok(None)),
        Err(_) => false,
    }
}

async fn create_worktree(
    worktree: &Worktree,
    repository: &Path,
    default_branch: &str,
    path: &Path,
) -> Result<(), String> {
    let message = |error: GitError| error.message;
    let branch = worktree.branch.as_str();
    let path_text = path.to_string_lossy();
    let git_dir = git::common_dir(repository).await.map_err(message)?;
    let fetch_writable = [git_dir.clone()];
    let add_writable = [git_dir, path.to_path_buf()];
    let origin = git::git(repository, &["remote", "get-url", "origin"])
        .await
        .is_ok();
    if origin
        && worktree
            .base_branch
            .as_ref()
            .is_none_or(|b| b.starts_with("origin/"))
    {
        git::git_sandboxed(
            repository,
            &["fetch", "origin"],
            git::NETWORK_TIMEOUT_SECONDS,
            &fetch_writable,
        )
        .await
        .map_err(message)?;
    }
    let branch_ref = format!("refs/heads/{branch}");
    git::git(repository, &["check-ref-format", &branch_ref])
        .await
        .map_err(message)?;
    match git::exit_code(
        repository,
        &["show-ref", "--verify", "--quiet", &branch_ref],
    )
    .await
    .map_err(message)?
    {
        (0, _) => {
            git::git_sandboxed(
                repository,
                &["worktree", "add", "--", &path_text, branch],
                git::NETWORK_TIMEOUT_SECONDS,
                &add_writable,
            )
            .await
            .map_err(message)?;
        }
        (1, _) => {
            let remote = format!("refs/remotes/origin/{default_branch}");
            let base = if let Some(name) = &worktree.base_branch {
                if name.starts_with("origin/") {
                    format!("refs/remotes/{name}")
                } else {
                    format!("refs/heads/{name}")
                }
            } else if origin
                && git::git(repository, &["show-ref", "--verify", "--quiet", &remote])
                    .await
                    .is_ok()
            {
                remote
            } else {
                format!("refs/heads/{default_branch}")
            };
            git::git(repository, &["check-ref-format", &base])
                .await
                .map_err(message)?;
            git::git_sandboxed(
                repository,
                &[
                    "worktree",
                    "add",
                    "--no-track",
                    "-b",
                    branch,
                    "--",
                    &path_text,
                    &base,
                ],
                git::NETWORK_TIMEOUT_SECONDS,
                &add_writable,
            )
            .await
            .map_err(message)?;
        }
        (_, stderr) => return Err(git::tail(&stderr, git::FAILED)),
    }
    Ok(())
}

/// Copies the project's env files into the worktree at the same relative paths.
pub async fn copy_env_files(project: &Project, worktree_path: &Path) -> Result<(), String> {
    let repository = Path::new(&project.path);
    for glob in project.env_globs.0.iter() {
        let listed = git::git(
            repository,
            &[
                "ls-files",
                "-z",
                "--others",
                "--",
                &format!(":(glob){glob}"),
            ],
        )
        .await
        .map_err(|error| error.message)?;
        for relative in listed.split('\0').filter(|entry| !entry.is_empty()) {
            copy_exclusive(
                &repository.join(relative),
                worktree_path,
                Path::new(relative),
            )
            .await?;
        }
    }
    Ok(())
}

async fn copy_exclusive(
    source: &Path,
    worktree_path: &Path,
    relative: &Path,
) -> Result<(), String> {
    let mut directory = worktree_path.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        directory.push(component);
        match tokio::fs::symlink_metadata(&directory).await {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(ENV_NOT_DIRECTORY.to_owned()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                tokio::fs::create_dir(&directory)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let contents = tokio::fs::read(source)
        .await
        .map_err(|error| error.to_string())?;
    let target = worktree_path.join(relative);
    match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .await
    {
        Ok(mut file) => file
            .write_all(&contents)
            .await
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let existing = tokio::fs::read(&target)
                .await
                .map_err(|_| ENV_DIFFERS.to_owned())?;
            if existing == contents {
                Ok(())
            } else {
                Err(ENV_DIFFERS.to_owned())
            }
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Sets the setup status (and error) with its change row, in one transaction. It reads before
/// it writes, so it retries a stale snapshot.
pub async fn mark(
    worktree_id: Ulid,
    status: SetupStatus,
    error: Option<String>,
) -> laravel::Result<Worktree> {
    db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let mut worktree = Worktree::find_or_fail(worktree_id).await?;
        update!(worktree {
            setup_status: status,
            setup_error: error.clone()
        })
        .await?;
        changes::record(Entity::Worktree((&worktree).into())).await?;
        if matches!(status, SetupStatus::Ready | SetupStatus::Failed) {
            // a failed setup lets the claim fail the waiting turns with the setup message
            crate::turns::dispatch_pending(worktree.id, status).await?;
        }
        Ok(worktree)
    })
    .await
}

pub async fn record_path(worktree_id: Ulid, path: &Path) -> laravel::Result<()> {
    let path = path.to_string_lossy().into_owned();
    db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let mut worktree = Worktree::find_or_fail(worktree_id).await?;
        update!(worktree {
            path: Some(path.clone())
        })
        .await?;
        changes::record(Entity::Worktree((&worktree).into())).await?;
        Ok(())
    })
    .await
}
