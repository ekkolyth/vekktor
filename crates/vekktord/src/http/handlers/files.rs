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

pub async fn search(
    Params(id): Params<Ulid>,
    request: laravel::http::Request,
) -> laravel::Result<Json<Vec<String>>> {
    let input: protocol::Search = crate::http::input::body(&request)?;
    let thread = live_thread(id).await?;
    let Some(tree) = thread.worktree_id else {
        return Ok(Json(vec![]));
    };
    let Some(path) = Worktree::find_or_fail(tree).await?.path else {
        return Ok(Json(vec![]));
    };
    let names = crate::git::git_sandboxed(
        Path::new(&path),
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
        10,
        &[],
    )
    .await
    .map_err(|_| crate::errors::ApiError::Invalid("Couldn’t read this file.".into()))?;
    let needle = input.query.to_lowercase();
    Ok(Json(
        names
            .split_terminator('\0')
            .filter(|s| !s.contains(['\r', '\n']) && s.to_lowercase().contains(&needle))
            .take(30)
            .map(String::from)
            .collect(),
    ))
}
