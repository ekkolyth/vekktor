use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use protocol::{ApprovalDecision, ApprovalKind};

#[model]
pub struct Approval {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub turn_id: Ulid,
    pub tool_use_id: String,
    pub subagent: Option<String>,
    pub kind: Json<ApprovalKind>,
    pub prompt: String,
    pub details: Option<String>,
    pub choices: Json<Vec<ApprovalDecision>>,
    pub decision: Option<Json<ApprovalDecision>>,
    pub feedback: Option<String>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
}

impl From<&Approval> for protocol::Approval {
    fn from(row: &Approval) -> Self {
        Self {
            id: protocol::ApprovalId(row.id),
            thread_id: protocol::ThreadId(row.thread_id),
            turn_id: protocol::TurnId(row.turn_id),
            tool_use_id: row.tool_use_id.clone(),
            subagent: row.subagent.clone(),
            kind: row.kind.0,
            prompt: row.prompt.clone(),
            details: row.details.clone(),
            choices: row.choices.0.clone(),
            decision: row.decision.as_ref().map(|d| d.0),
            created_at: row.created_at,
            answered_at: row.answered_at,
        }
    }
}
