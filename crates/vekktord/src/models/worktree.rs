use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::{SetupStatus, Thread, Turn, TurnStatus};

#[model]
pub struct Worktree {
    #[default]
    pub is_main: bool,
    pub base_branch: Option<String>,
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
            is_main: worktree.is_main,
            base_branch: worktree.base_branch.clone(),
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

impl Worktree {
    /// Whether the latest turn of any thread here is still open. Deleted threads count: their
    /// reply may still be stopping.
    pub async fn has_active_turn(&self) -> laravel::Result<bool> {
        let threads = Thread::query()
            .filter(Thread::worktree_id.eq(self.id))
            .get()
            .await?;
        for thread in threads {
            let latest = Turn::query()
                .filter(Turn::thread_id.eq(thread.id))
                .latest(Turn::created_at)
                .first()
                .await?;
            if latest.is_some_and(|turn| {
                matches!(turn.status, TurnStatus::Pending | TurnStatus::Running)
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
