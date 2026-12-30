use serde::{Deserialize, Serialize};

use crate::{
    Approval, Attachment, Checklist, ChecklistAgentRun, ChecklistTask, Message, PrLink, Project,
    ProviderStatus, ProviderTask, Question, QueuedMessage, Secret, Task, Thread, Timestamp,
    ToolEvent, Turn, Worktree,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "entity", content = "row", rename_all = "snake_case")]
pub enum Entity {
    Project(Project),
    Worktree(Worktree),
    Thread(Thread),
    Turn(Turn),
    Message(Message),
    ToolEvent(ToolEvent),
    Task(Task),
    QueuedMessage(QueuedMessage),
    Attachment(Attachment),
    Secret(Secret),
    Approval(Approval),
    Question(Question),
    PrLink(PrLink),
    ProviderStatus(ProviderStatus),
    ProviderTask(ProviderTask),
    Checklist(Checklist),
    ChecklistTask(ChecklistTask),
    ChecklistAgentRun(ChecklistAgentRun),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Project,
    Worktree,
    Thread,
    Turn,
    Message,
    ToolEvent,
    Task,
    QueuedMessage,
    Attachment,
    Secret,
    Approval,
    Question,
    PrLink,
    ProviderStatus,
    ProviderTask,
    Checklist,
    ChecklistTask,
    ChecklistAgentRun,
}

impl EntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Worktree => "worktree",
            Self::Thread => "thread",
            Self::Turn => "turn",
            Self::Message => "message",
            Self::ToolEvent => "tool_event",
            Self::Task => "task",
            Self::QueuedMessage => "queued_message",
            Self::Attachment => "attachment",
            Self::Secret => "secret",
            Self::Approval => "approval",
            Self::Question => "question",
            Self::PrLink => "pr_link",
            Self::ProviderStatus => "provider_status",
            Self::ProviderTask => "provider_task",
            Self::Checklist => "checklist",
            Self::ChecklistTask => "checklist_task",
            Self::ChecklistAgentRun => "checklist_agent_run",
        }
    }
}

impl Entity {
    pub fn kind(&self) -> EntityKind {
        match self {
            Self::Project(_) => EntityKind::Project,
            Self::Worktree(_) => EntityKind::Worktree,
            Self::Thread(_) => EntityKind::Thread,
            Self::Turn(_) => EntityKind::Turn,
            Self::Message(_) => EntityKind::Message,
            Self::ToolEvent(_) => EntityKind::ToolEvent,
            Self::Task(_) => EntityKind::Task,
            Self::QueuedMessage(_) => EntityKind::QueuedMessage,
            Self::Attachment(_) => EntityKind::Attachment,
            Self::Secret(_) => EntityKind::Secret,
            Self::Approval(_) => EntityKind::Approval,
            Self::Question(_) => EntityKind::Question,
            Self::PrLink(_) => EntityKind::PrLink,
            Self::ProviderStatus(_) => EntityKind::ProviderStatus,
            Self::ProviderTask(_) => EntityKind::ProviderTask,
            Self::Checklist(_) => EntityKind::Checklist,
            Self::ChecklistTask(_) => EntityKind::ChecklistTask,
            Self::ChecklistAgentRun(_) => EntityKind::ChecklistAgentRun,
        }
    }

    /// The `entity_id` a change row carries: the row's key as text. Checklist task and run ids
    /// are only unique inside their checklist, so those two are prefixed with it.
    pub fn id(&self) -> String {
        match self {
            Self::Project(row) => row.id.to_string(),
            Self::Worktree(row) => row.id.to_string(),
            Self::Thread(row) => row.id.to_string(),
            Self::Turn(row) => row.id.to_string(),
            Self::Message(row) => row.id.to_string(),
            Self::ToolEvent(row) => row.id.to_string(),
            Self::Task(row) => row.id.to_string(),
            Self::QueuedMessage(row) => row.id.to_string(),
            Self::Attachment(row) => row.id.to_string(),
            Self::Secret(row) => row.id.to_string(),
            Self::Approval(row) => row.id.to_string(),
            Self::Question(row) => row.id.to_string(),
            Self::PrLink(row) => row.id.to_string(),
            Self::ProviderStatus(row) => row.provider.as_str().to_owned(),
            Self::ProviderTask(row) => row.id.to_string(),
            Self::Checklist(row) => row.id.clone(),
            Self::ChecklistTask(row) => format!("{}/{}", row.checklist_id, row.id),
            Self::ChecklistAgentRun(row) => format!("{}/{}", row.checklist_id, row.id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeOp {
    Upsert,
    Delete,
}

impl ChangeOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Delete => "delete",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub sequence: i64,
    pub op: ChangeOp,
    pub entity: EntityKind,
    pub entity_id: String,
    pub row: Option<Entity>,
    pub occurred_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum StreamFrame {
    ToolProgress {
        id: crate::ToolEventId,
        progress: String,
    },
    Change(Change),
    SnapshotRequired,
}

impl StreamFrame {
    /// The SSE event name the frame is sent under; its data is the whole frame as JSON.
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::ToolProgress { .. } => "tool_progress",
            Self::Change(_) => "change",
            Self::SnapshotRequired => "snapshot_required",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub background_tasks: Vec<crate::Task>,
    pub protocol_version: u32,
    pub sequence: i64,
    pub projects: Vec<Project>,
    pub worktrees: Vec<Worktree>,
    pub threads: Vec<Thread>,
    /// The latest turn of each thread in `threads`.
    pub turns: Vec<Turn>,
    pub queued_messages: Vec<QueuedMessage>,
    pub pending_secrets: Vec<Secret>,
    pub open_approvals: Vec<Approval>,
    pub open_questions: Vec<Question>,
    pub pr_links: Vec<PrLink>,
    pub queued_attachments: Vec<Attachment>,
    pub providers: Vec<ProviderStatus>,
    pub provider_tasks: Vec<ProviderTask>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessagePage {
    pub messages: Vec<Message>,
    pub tool_events: Vec<ToolEvent>,
    pub tasks: Vec<Task>,
    pub attachments: Vec<Attachment>,
    /// Settled approvals and questions created inside the page's time range, oldest first.
    pub approvals: Vec<Approval>,
    pub questions: Vec<Question>,
    /// The turns the page's messages belong to.
    pub turns: Vec<Turn>,
    /// The thread's checklist rows, on the first page only (`null` and empty after it).
    pub checklist: Option<Checklist>,
    pub checklist_tasks: Vec<ChecklistTask>,
    pub checklist_agent_runs: Vec<ChecklistAgentRun>,
    pub has_more: bool,
}

/// `GET /threads/{id}/file`. `content` holds at most 256 KB; `truncated` says more existed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileContent {
    pub path: String,
    pub content: String,
    pub truncated: bool,
}
