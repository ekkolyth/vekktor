use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::TurnStatus;

#[model]
pub struct Turn {
    #[default]
    pub restart_attempt: i32,
    pub id: Ulid,
    pub usage: Option<Json<protocol::TurnUsage>>,
    pub compaction: Option<Json<protocol::Compaction>>,
    pub plan: Option<Json<protocol::ProposedPlan>>,
    pub thread_id: Ulid,
    #[default]
    pub status: TurnStatus,
    #[default]
    pub model_options: laravel::db::Json<protocol::ModelOptions>,
    pub model: String,
    #[default]
    pub interrupt_requested: bool,
    #[default]
    pub waiting_on_tasks: bool,
    pub user_message_id: Ulid,
    pub assistant_message_id: Option<Ulid>,
    pub secret_capability_hash: Option<String>,
    pub process_identity: Option<Json<providers::ProcessIdentity>>,
    #[default]
    pub usage_limited: bool,
    pub usage_resets_at: Option<Timestamp>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
}

impl From<&Turn> for protocol::Turn {
    fn from(turn: &Turn) -> Self {
        Self {
            id: protocol::TurnId(turn.id),
            usage: turn.usage.as_ref().map(|u| u.0.clone()),
            compaction: turn.compaction.as_ref().map(|c| c.0.clone()),
            plan: turn.plan.as_ref().map(|p| p.0.clone()),
            thread_id: protocol::ThreadId(turn.thread_id),
            status: turn.status.into(),
            model_options: turn.model_options.0.clone(),
            model: turn.model.clone(),
            interrupt_requested: turn.interrupt_requested,
            waiting_on_tasks: turn.waiting_on_tasks,
            user_message_id: protocol::MessageId(turn.user_message_id),
            assistant_message_id: turn.assistant_message_id.map(protocol::MessageId),
            secret_capability_hash: turn.secret_capability_hash.clone(),
            usage_limited: turn.usage_limited,
            usage_resets_at: turn.usage_resets_at,
            error: turn.error.clone(),
            created_at: turn.created_at,
            started_at: turn.started_at,
            completed_at: turn.completed_at,
        }
    }
}
