use std::path::Path;

use laravel::http::{Json, Query};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::FileContent;

use crate::files;
use crate::models::Worktree;
use crate::threads::live_thread;

#[laravel::query]
pub struct FileQuery {
    pub path: String,
}

pub async fn show(
    Params(id): Params<Ulid>,
    Query(query): Query<FileQuery>,
) -> laravel::Result<Json<FileContent>> {
    let thread = live_thread(id).await?;
    let worktree_path = match thread.worktree_id {
        Some(worktree_id) => Worktree::find(worktree_id)
            .await?
            .and_then(|worktree| worktree.path),
        None => None,
    };
    let content = tokio::task::spawn_blocking(move || {
        files::read_worktree_file(worktree_path.as_deref().map(Path::new), &query.path)
    })
    .await
    .map_err(|error| laravel::Error::msg(error.to_string()))??;
    Ok(Json(content))
}
