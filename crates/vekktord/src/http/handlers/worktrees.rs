use laravel::http::{Json, NoContent, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::CommandOnly;

use crate::commands;
use crate::errors::ApiError;
use crate::http::input;
use crate::models::{Project, SetupStatus, Worktree};
use crate::worktrees;

pub const NOT_FAILED: &str = "Setup hasn't failed, so there's nothing to retry.";

const LISTED_WORKTREES: u64 = 100;

pub async fn index(Params(id): Params<Ulid>) -> laravel::Result<Json<Vec<protocol::Worktree>>> {
    let project = Project::find_or_fail(id).await?;
    let worktrees = Worktree::query()
        .filter(Worktree::project_id.eq(project.id) & Worktree::removed_at.is_null())
        .order_by(Worktree::last_used_at.desc())
        .limit(LISTED_WORKTREES)
        .get()
        .await?;
    Ok(Json(worktrees.iter().map(Into::into).collect()))
}

/// Idempotent by state (`removed_at`), so it records no command receipt.
pub async fn destroy(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let worktree = Worktree::find_or_fail(id).await?;
    let _: CommandOnly = input::body(&request)?;
    worktrees::remove(worktree).await?;
    Ok(NoContent)
}

pub async fn retry_setup(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let worktree = Worktree::find_or_fail(id).await?;
    let input: CommandOnly = input::body(&request)?;
    if worktree.removed_at.is_some() {
        return Err(ApiError::not_found::<Worktree>().into());
    }
    let applied = commands::once(input.command_id, async move {
        let worktree = Worktree::find_or_fail(id).await?;
        if worktree.setup_status != SetupStatus::Failed {
            return Err(ApiError::Conflict(NOT_FAILED.to_owned()).into());
        }
        worktrees::mark(id, SetupStatus::Running, None).await
    })
    .await?;

    // Outside the transaction, so `resume` reports whether a waiting run took the retry.
    if applied.is_some() {
        worktrees::resume_setup(id).await?;
    }
    Ok(NoContent)
}
