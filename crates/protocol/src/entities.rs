use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{
    AttachmentId, MessageId, PrLinkId, ProjectId, ProviderTaskId, QuestionId, QueuedMessageId,
    SecretId, TaskId, ThreadId, Timestamp, ToolEventId, TurnId, WorktreeId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownProvider(pub String);

impl fmt::Display for UnknownProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "unknown provider `{}`", self.0)
    }
}

impl std::error::Error for UnknownProvider {}

impl FromStr for Provider {
    type Err = UnknownProvider;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            other => Err(UnknownProvider(other.to_owned())),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStatus {
    Pending,
    Running,
    Ready,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    Pending,
    Running,
    Completed,
    Interrupted,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretStatus {
    Pending,
    Saved,
    Declined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Open,
    Answered,
    Dismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderTaskKind {
    SignIn,
    Update,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderTaskStatus {
    Pending,
    Running,
    Waiting,
    Completed,
    Failed,
    Canceled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageWindowKind {
    Session,
    Weekly,
    Monthly,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageUnavailableReason {
    Unsupported,
    ProbeFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecklistTaskStatus {
    Pending,
    InProgress,
    Blocked,
    Completed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedOn {
    UserInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Pending,
    Running,
    Waiting,
    Completed,
    Interrupted,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub key: String,
    pub name: String,
    pub path: String,
    pub default_branch: Option<String>,
    pub setup_commands: Vec<String>,
    pub env_globs: Vec<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub removed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Worktree {
    pub is_main: bool,
    pub base_branch: Option<String>,
    pub id: WorktreeId,
    pub project_id: ProjectId,
    pub name: String,
    pub folder: String,
    pub branch: String,
    pub path: Option<String>,
    pub setup_status: SetupStatus,
    pub setup_error: Option<String>,
    pub created_at: Timestamp,
    pub last_used_at: Timestamp,
    pub removed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<crate::CanvasPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<crate::ForkOrigin>,
    #[serde(default)]
    pub interaction_mode: InteractionMode,
    pub active_plan: Option<ProposedPlan>,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    pub id: ThreadId,
    pub project_id: Option<ProjectId>,
    pub worktree_id: Option<WorktreeId>,
    pub title: String,
    pub provider: Provider,
    pub model: String,
    #[serde(default)]
    pub model_options: ModelOptions,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub context_used: Option<u64>,
    pub context_limit: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compaction {
    pub before: Option<u64>,
    pub after: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub usage: Option<TurnUsage>,
    pub compaction: Option<Compaction>,
    pub plan: Option<ProposedPlan>,
    pub id: TurnId,
    pub thread_id: ThreadId,
    pub status: TurnStatus,
    pub model: String,
    #[serde(default)]
    pub model_options: ModelOptions,
    pub interrupt_requested: bool,
    pub user_message_id: MessageId,
    pub assistant_message_id: Option<MessageId>,
    pub secret_capability_hash: Option<String>,
    pub usage_limited: bool,
    pub usage_resets_at: Option<Timestamp>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub thread_id: ThreadId,
    pub turn_id: Option<TurnId>,
    pub role: Role,
    pub content: String,
    pub thinking: Option<String>,
    pub streaming: bool,
    pub events_truncated: bool,
    pub error: Option<String>,
    /// Sent to the provider but never drawn: late question answers, Resume, continue on reset.
    pub hidden: bool,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolEvent {
    pub exit_code: Option<i32>,
    pub diff: Option<String>,
    pub id: ToolEventId,
    pub message_id: MessageId,
    pub task_id: Option<TaskId>,
    pub tool_id: String,
    pub name: String,
    pub preview: Option<String>,
    pub status: ToolStatus,
    pub progress: Option<String>,
    pub output: Option<String>,
    pub output_truncated: bool,
    pub risk_flagged: bool,
    pub started_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub kind: TaskKind,
    pub thread_id: ThreadId,
    pub id: TaskId,
    pub message_id: MessageId,
    pub native_task_id: String,
    pub tool_id: Option<String>,
    pub parent_task_id: Option<TaskId>,
    pub subagent_type: Option<String>,
    pub description: String,
    pub status: TaskStatus,
    pub background: bool,
    pub last_tool: Option<String>,
    pub summary: Option<String>,
    pub tool_uses: Option<i64>,
    pub tokens: Option<i64>,
    pub started_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: QueuedMessageId,
    pub thread_id: ThreadId,
    pub content: String,
    pub model: String,
    #[serde(default)]
    pub model_options: ModelOptions,
    pub send_now_requested: bool,
    /// Set once the message was steered into the running turn.
    pub turn_id: Option<TurnId>,
    /// Auto-send skips the message for 10 minutes from this time.
    pub editing_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: AttachmentId,
    pub thread_id: ThreadId,
    pub message_id: Option<MessageId>,
    pub queued_message_id: Option<QueuedMessageId>,
    pub name: String,
    pub mime: String,
    pub size_bytes: i64,
    pub storage_path: String,
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SecretField {
    pub name: String,
    pub label: String,
    pub placeholder: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Secret {
    pub id: SecretId,
    pub thread_id: ThreadId,
    pub label: String,
    pub reason: String,
    pub url: Option<String>,
    pub fields: Vec<SecretField>,
    pub status: SecretStatus,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub removed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: QuestionId,
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub tool_use_id: String,
    pub questions: Vec<AskedQuestion>,
    pub status: QuestionStatus,
    /// A secret question's entry has empty `values`; the value is never stored.
    pub answers: Vec<QuestionAnswer>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskedQuestion {
    pub id: String,
    /// Markdown.
    pub question: String,
    pub header: String,
    pub multi_select: bool,
    pub is_secret: bool,
    /// Empty means a free-text answer.
    pub options: Vec<QuestionOption>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    pub preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub question_id: String,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrLink {
    pub id: PrLinkId,
    pub thread_id: ThreadId,
    /// `owner/name`, lowercased.
    pub repo: String,
    pub number: i64,
    pub url: String,
    pub state: PrState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub id: String,
    pub kind: UsageWindowKind,
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<Timestamp>,
    pub window_duration_mins: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageUnavailable {
    pub reason: UsageUnavailableReason,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub checked_at: Timestamp,
    pub windows: Vec<UsageWindow>,
    pub unavailable: Option<UsageUnavailable>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderStatus {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    pub provider: Provider,
    pub signed_in: bool,
    pub account: Option<String>,
    pub version: Option<String>,
    pub latest_version: Option<String>,
    pub pinned_version: Option<String>,
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub models: Vec<AvailableModel>,
    pub usage: Option<ProviderUsage>,
    pub checked_at: Timestamp,
}

/// `response` (the single-use paste) is deliberately absent: EkkoOS never returns it to
/// clients.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderTask {
    pub id: ProviderTaskId,
    pub provider: Provider,
    pub kind: ProviderTaskKind,
    pub status: ProviderTaskStatus,
    pub url: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checklist {
    pub id: String,
    pub thread_id: ThreadId,
    pub title: String,
    pub revision: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChecklistTask {
    pub id: String,
    pub checklist_id: String,
    pub parent_task_id: Option<String>,
    pub owner_agent_id: String,
    pub title: String,
    pub position: i64,
    pub status_explanation: Option<String>,
    pub status: ChecklistTaskStatus,
    pub blocked_on: Option<BlockedOn>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChecklistAgentRun {
    pub id: String,
    pub agent_id: String,
    pub checklist_id: String,
    pub provider: Provider,
    pub parent_agent_id: Option<String>,
    pub assigned_task_id: Option<String>,
    pub execution_state: ExecutionState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Supervised,
    AutoAcceptEdits,
    Auto,
    #[default]
    FullAccess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    Command,
    FileRead,
    FileChange,
    McpElicitation,
    Permission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Accept,
    AcceptForSession,
    AcceptAlways,
    Decline,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    pub id: crate::ApprovalId,
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub tool_use_id: String,
    pub subagent: Option<String>,
    pub kind: ApprovalKind,
    pub prompt: String,
    pub details: Option<String>,
    pub choices: Vec<ApprovalDecision>,
    pub decision: Option<ApprovalDecision>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOptions {
    pub effort: Option<String>,
    pub thinking: Option<bool>,
    pub summary: Option<String>,
    pub fast: Option<bool>,
    pub context_tokens: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableModel {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
    pub summaries: Vec<String>,
    pub adaptive_thinking: bool,
    pub thinking_toggle: bool,
    pub fast: bool,
    pub context_windows: Vec<u32>,
    pub requires_version: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionMode {
    #[default]
    Default,
    Plan,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Draft,
    Active,
    Completed,
    Superseded,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedPlan {
    pub turn_id: crate::TurnId,
    pub markdown: String,
    pub status: PlanStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Subagent,
    Command,
    Monitor,
}
