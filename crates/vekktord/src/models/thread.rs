use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::Provider;

#[model]
pub struct Thread {
    pub forked_from: Option<laravel::db::Json<protocol::ForkOrigin>>,
    pub pending_fork: Option<laravel::db::Json<(String, String)>>,
    pub canvas: Option<laravel::db::Json<protocol::CanvasPage>>,
    pub canvas_at: Option<Timestamp>,
    pub id: Ulid,
    #[default]
    pub interaction_mode: laravel::db::Json<protocol::InteractionMode>,
    pub active_plan: Option<laravel::db::Json<protocol::ProposedPlan>>,
    pub project_id: Option<Ulid>,
    pub worktree_id: Option<Ulid>,
    pub title: String,
    pub provider: Provider,
    #[default]
    pub permission_revision: i64,
    #[default]
    pub permission_mode: laravel::db::Json<protocol::PermissionMode>,
    #[default]
    pub model_options: laravel::db::Json<protocol::ModelOptions>,
    pub model: String,
    pub provider_session_id: Option<String>,
    pub archived_at: Option<Timestamp>,
    pub snoozed_until: Option<Timestamp>,
    pub continue_at: Option<Timestamp>,
    pub renamed_at: Option<Timestamp>,
    pub read_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub last_message_at: Timestamp,
}

impl From<&Thread> for protocol::Thread {
    fn from(thread: &Thread) -> Self {
        Self {
            canvas: thread.canvas.as_ref().map(|p| p.0.clone()),
            forked_from: thread.forked_from.as_ref().map(|v| v.0.clone()),
            id: protocol::ThreadId(thread.id),
            interaction_mode: thread.interaction_mode.0,
            active_plan: thread.active_plan.as_ref().map(|p| p.0.clone()),
            project_id: thread.project_id.map(protocol::ProjectId),
            worktree_id: thread.worktree_id.map(protocol::WorktreeId),
            title: thread.title.clone(),
            provider: thread.provider.into(),
            permission_mode: thread.permission_mode.0,
            model_options: thread.model_options.0.clone(),
            model: thread.model.clone(),
            provider_session_id: thread.provider_session_id.clone(),
            archived_at: thread.archived_at,
            snoozed_until: thread.snoozed_until,
            continue_at: thread.continue_at,
            renamed_at: thread.renamed_at,
            read_at: thread.read_at,
            deleted_at: thread.deleted_at,
            created_at: thread.created_at,
            last_message_at: thread.last_message_at,
        }
    }
}
