use std::path::Path;

use laravel::db;
use laravel::model::update;
use laravel::time::Timestamp;
use protocol::Entity;

use crate::changes;
use crate::commands::WRITE_ATTEMPTS;
use crate::errors::ApiError;
use crate::git;
use crate::models::{Project, SetupStatus, Worktree};

pub const STOP_REPLIES: &str = "Stop the replies in this worktree before removing it.";
pub const SETUP_IN_PROGRESS: &str = "Wait for this worktree's setup to finish before removing it.";
pub const REMOVAL_IN_PROGRESS: &str = "This worktree is being removed. Try again in a moment.";
pub const DIRTY: &str = "Worktree contains modified or untracked files";
pub const REFUSED: &str = "Git refused worktree removal";

/// The database keeps microseconds; the change row must carry what a later read returns.
fn stored_precision(timestamp: Timestamp) -> Timestamp {
    Timestamp::from_microsecond(timestamp.as_microsecond()).unwrap_or(timestamp)
}

/// Removes the checkout and marks the row removed. The row stays so a later send on one of its
/// threads can restore it. Already removed → nothing to do.
///
/// The checks and the `removed_at` mark commit together, before git runs. While git works the
/// row reads "being removed" (`removed_at` set, `path` still set): no turn can start on it,
/// because a send on a removed worktree goes through `restore`, which refuses that state.
pub async fn remove(worktree: Worktree) -> laravel::Result<()> {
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
    match claimed {
        Some(worktree) => finish(worktree)
            .await?
            .map_err(|message| ApiError::Conflict(message).into()),
        None => Ok(()),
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
    if tokio::fs::try_exists(&path).await.unwrap_or(false) {
        let project = Project::find_or_fail(worktree.project_id).await?;
        if let Err(error) = git::git(
            Path::new(&project.path),
            &["worktree", "remove", "--", &path],
        )
        .await
        {
            let message = if error
                .message
                .contains("contains modified or untracked files")
            {
                DIRTY
            } else {
                REFUSED
            };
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
