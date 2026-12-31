use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::ToolStatus;

#[model]
pub struct ToolEvent {
    pub id: Ulid,
    pub message_id: Ulid,
    pub task_id: Option<Ulid>,
    pub tool_id: String,
    pub name: String,
    pub preview: Option<String>,
    #[default]
    pub status: ToolStatus,
    pub exit_code: Option<i32>,
    pub diff: Option<String>,
    pub progress: Option<String>,
    pub output: Option<String>,
    #[default]
    pub output_truncated: bool,
    #[default]
    pub risk_flagged: bool,
    pub started_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

impl From<&ToolEvent> for protocol::ToolEvent {
    fn from(event: &ToolEvent) -> Self {
        Self {
            id: protocol::ToolEventId(event.id),
            message_id: protocol::MessageId(event.message_id),
            task_id: event.task_id.map(protocol::TaskId),
            tool_id: event.tool_id.clone(),
            name: event.name.clone(),
            preview: event.preview.clone(),
            status: event.status.into(),
            exit_code: event.exit_code,
            diff: event.diff.clone(),
            progress: event.progress.clone(),
            output: event.output.clone(),
            output_truncated: event.output_truncated,
            risk_flagged: event.risk_flagged,
            started_at: event.started_at,
            completed_at: event.completed_at,
        }
    }
}
