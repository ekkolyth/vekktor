use laravel::http::{Json, NoContent, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::CommandOnly;

use crate::http::input;
use crate::models::{Project, Worktree};
use crate::worktrees;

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
