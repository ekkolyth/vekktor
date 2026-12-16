use std::io::{ErrorKind, Read};
use std::path::Path;

use protocol::FileContent;

use crate::errors::ApiError;

pub const FILE_READ_LIMIT: usize = 256 * 1024;
pub const FILE_NOT_FOUND: &str = "File not found.";
pub const OUTSIDE_WORKTREE: &str = "This file is outside the thread's worktree.";
pub const BINARY: &str = "Can't preview this file.";

/// Relative paths resolve against the worktree; absolute paths are taken as written. Symlinks
/// are resolved before the containment check, so a link out of the worktree is refused.
pub fn read_worktree_file(
    worktree_path: Option<&Path>,
    path: &str,
) -> Result<FileContent, ApiError> {
    let outside = || ApiError::OutsideWorktree(OUTSIDE_WORKTREE.to_owned());
    let root = worktree_path
        .and_then(|root| platform::canonicalize(root).ok())
        .ok_or_else(outside)?;
    let resolved = platform::canonicalize(root.join(path)).map_err(|error| match error.kind() {
        ErrorKind::NotFound => ApiError::NotFound(FILE_NOT_FOUND.to_owned()),
        _ => outside(),
    })?;
    if !resolved.starts_with(&root) {
        return Err(outside());
    }
    let binary = || ApiError::Binary(BINARY.to_owned());
    // checked before opening: opening a named pipe waits for a writer
    if !std::fs::metadata(&resolved)
        .map_err(|_| binary())?
        .is_file()
    {
        return Err(binary());
    }
    let file = std::fs::File::open(&resolved).map_err(|_| binary())?;
    let mut bytes = Vec::new();
    file.take(FILE_READ_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| binary())?;
    let truncated = bytes.len() > FILE_READ_LIMIT;
    bytes.truncate(FILE_READ_LIMIT);
    if bytes.contains(&0) {
        return Err(binary());
    }
    let content = match String::from_utf8(bytes) {
        Ok(content) => content,
        // only an incomplete character at the cut is allowed
        Err(error) if truncated && error.utf8_error().error_len().is_none() => {
            let valid = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).map_err(|_| binary())?
        }
        Err(_) => return Err(binary()),
    };
    Ok(FileContent {
        path: path.to_owned(),
        content,
        truncated,
    })
}
