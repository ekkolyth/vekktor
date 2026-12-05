use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::SetupStatus;

#[model]
pub struct Worktree {
    pub id: Ulid,
    pub project_id: Ulid,
    pub name: String,
    pub folder: String,
    pub branch: String,
    pub path: Option<String>,
    #[default]
    pub setup_status: SetupStatus,
    pub setup_error: Option<String>,
    pub created_at: Timestamp,
    pub last_used_at: Timestamp,
    pub removed_at: Option<Timestamp>,
}

impl From<&Worktree> for protocol::Worktree {
    fn from(worktree: &Worktree) -> Self {
        Self {
            id: protocol::WorktreeId(worktree.id),
            project_id: protocol::ProjectId(worktree.project_id),
            name: worktree.name.clone(),
            folder: worktree.folder.clone(),
            branch: worktree.branch.clone(),
            path: worktree.path.clone(),
            setup_status: worktree.setup_status.into(),
            setup_error: worktree.setup_error.clone(),
            created_at: worktree.created_at,
            last_used_at: worktree.last_used_at,
            removed_at: worktree.removed_at,
        }
    }
}
