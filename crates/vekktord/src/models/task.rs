use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::TaskStatus;

#[model]
pub struct Task {
    #[default]
    pub kind: laravel::db::Json<protocol::TaskKind>,
    pub process_id: Option<String>,
    pub thread_id: Ulid,
    #[default]
    pub stop_requested: bool,
    pub id: Ulid,
    pub message_id: Ulid,
    pub native_task_id: String,
    pub tool_id: Option<String>,
    pub parent_task_id: Option<Ulid>,
    pub subagent_type: Option<String>,
    pub description: String,
    #[default]
    pub status: TaskStatus,
    #[default]
    pub background: bool,
    pub last_tool: Option<String>,
    pub summary: Option<String>,
    pub tool_uses: Option<i64>,
    pub tokens: Option<i64>,
    pub started_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

impl From<&Task> for protocol::Task {
    fn from(task: &Task) -> Self {
        Self {
            id: protocol::TaskId(task.id),
            kind: task.kind.0,
            thread_id: protocol::ThreadId(task.thread_id),
            message_id: protocol::MessageId(task.message_id),
            native_task_id: task.native_task_id.clone(),
            tool_id: task.tool_id.clone(),
            parent_task_id: task.parent_task_id.map(protocol::TaskId),
            subagent_type: task.subagent_type.clone(),
            description: task.description.clone(),
            status: task.status.into(),
            background: task.background,
            last_tool: task.last_tool.clone(),
            summary: task.summary.clone(),
            tool_uses: task.tool_uses,
            tokens: task.tokens,
            started_at: task.started_at,
            completed_at: task.completed_at,
        }
    }
}
