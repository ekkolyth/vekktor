use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;
use protocol::checklist::{
    AckStatus, ChecklistAgentRunRecord, ChecklistCursor, ChecklistHeader, ChecklistTaskRecord,
    NativeAgentBinding, NativeAttemptBinding, NativeTaskBinding, NativeToolReceipt,
};
use serde::{Deserialize, Serialize};

/// The turn that holds the thread's writer, and what the daemon decided about that writer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedRoot {
    pub turn_id: String,
    pub writer_id: String,
    /// after a `capacity` ack only `execution` changes pass
    pub suppressed: bool,
    /// the refusal that stopped the writer until the next `open`
    pub failed: Option<AckStatus>,
}

#[model(table = "checklists")]
pub struct ChecklistRow {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub checklist: Option<Json<ChecklistHeader>>,
    pub cursor: Option<Json<ChecklistCursor>>,
    pub opened_root: Option<Json<OpenedRoot>>,
    #[default]
    pub revision: i64,
}

#[model(table = "checklist_tasks")]
pub struct ChecklistTaskRow {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub task: Json<ChecklistTaskRecord>,
}

#[model(table = "checklist_runs")]
pub struct ChecklistRunRow {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub run: Json<ChecklistAgentRunRecord>,
}

#[model(table = "checklist_agents")]
pub struct ChecklistAgentRow {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub binding: Json<NativeAgentBinding>,
}

#[model(table = "checklist_attempts")]
pub struct ChecklistAttemptRow {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub binding: Json<NativeAttemptBinding>,
}

#[model(table = "checklist_bindings")]
pub struct ChecklistBindingRow {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub binding: Json<NativeTaskBinding>,
}

#[model(table = "checklist_receipts")]
pub struct ChecklistReceiptRow {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub receipt: Json<NativeToolReceipt>,
}

impl ChecklistRow {
    /// `None` until a header exists: a writer can be open before the first task write.
    pub fn entity(&self) -> Option<protocol::Checklist> {
        let header = &self.checklist.as_ref()?.0;
        let time = |millis| Timestamp::from_millisecond(millis).unwrap_or(Timestamp::UNIX_EPOCH);
        Some(protocol::Checklist {
            id: header.id.clone(),
            thread_id: protocol::ThreadId(self.thread_id),
            title: header.title.clone(),
            revision: i64::try_from(header.revision).unwrap_or(i64::MAX),
            created_at: time(header.created_at),
            updated_at: time(header.updated_at),
        })
    }
}

impl From<&ChecklistTaskRow> for protocol::ChecklistTask {
    fn from(row: &ChecklistTaskRow) -> Self {
        let task = &row.task.0;
        Self {
            id: task.id.clone(),
            checklist_id: task.checklist_id.clone(),
            parent_task_id: task.parent_task_id.clone(),
            owner_agent_id: task.owner_agent_id.clone(),
            title: task.title.clone(),
            position: i64::try_from(task.position).unwrap_or(i64::MAX),
            status_explanation: task.status_explanation.clone(),
            status: task.status,
            blocked_on: task.blocked_on,
        }
    }
}

impl From<&ChecklistRunRow> for protocol::ChecklistAgentRun {
    fn from(row: &ChecklistRunRow) -> Self {
        let run = &row.run.0;
        Self {
            id: run.id.clone(),
            agent_id: run.agent_id.clone(),
            checklist_id: run.checklist_id.clone(),
            provider: run.provider,
            parent_agent_id: run.parent_agent_id.clone(),
            assigned_task_id: run.assigned_task_id.clone(),
            execution_state: run.execution_state,
        }
    }
}
