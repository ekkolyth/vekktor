use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    AttachmentId, CommandId, ProjectId, Provider, QuestionAnswer, ThreadId, Timestamp, WorktreeId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    Invalid,
    Conflict,
    TurnRunning,
    Unauthorized,
    SetupNotReady,
    VersionMismatch,
    OutsideWorktree,
    Binary,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandError {
    pub code: ErrorCode,
    pub message: String,
}

/// The body of a command that carries nothing but its id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandOnly {
    pub command_id: CommandId,
}

/// The query string of `POST /api/attachments`; the body is the file's raw bytes and its
/// `content-type` is the file's MIME type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UploadAttachment {
    pub thread_id: ThreadId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CreateProject {
    pub clone_url: Option<String>,
    pub command_id: CommandId,
    pub key: String,
    pub name: String,
    pub path: String,
    pub setup_commands: Vec<String>,
    pub env_globs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UpdateProject {
    pub command_id: CommandId,
    pub name: Option<String>,
    pub setup_commands: Option<Vec<String>>,
    pub env_globs: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeChoice {
    Main,
    FromBranch(String),
    New,
    Existing(WorktreeId),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CreateThread {
    #[serde(default)]
    pub interaction_mode: crate::InteractionMode,
    pub permission_mode: crate::PermissionMode,
    pub command_id: CommandId,
    pub id: ThreadId,
    pub project_id: Option<ProjectId>,
    pub worktree: WorktreeChoice,
    pub provider: Provider,
    pub model: String,
    #[serde(default)]
    pub model_options: crate::ModelOptions,
    pub content: String,
    pub attachment_ids: Vec<AttachmentId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SendMessage {
    pub command_id: CommandId,
    pub content: String,
    pub model: String,
    #[serde(default)]
    pub model_options: crate::ModelOptions,
    pub attachment_ids: Vec<AttachmentId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SnoozeDuration {
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "3h")]
    ThreeHours,
    #[serde(rename = "1d")]
    OneDay,
    #[serde(rename = "1w")]
    OneWeek,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadAction {
    SetInteractionMode(crate::InteractionMode),
    SetPermissionMode(crate::PermissionMode),
    Archive,
    Unarchive,
    Snooze(SnoozeDuration),
    Unsnooze,
    Rename(String),
    MarkRead,
    ContinueOnReset,
    CancelContinue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UpdateThread {
    pub command_id: CommandId,
    pub action: ThreadAction,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UpdateQueued {
    pub command_id: CommandId,
    pub content: String,
    pub model: String,
    #[serde(default)]
    pub model_options: crate::ModelOptions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnswerQuestion {
    pub command_id: CommandId,
    pub answers: Vec<QuestionAnswer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AddPrLink {
    pub command_id: CommandId,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnswerSecret {
    pub command_id: CommandId,
    pub values: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RespondProviderTask {
    pub command_id: CommandId,
    pub response: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pair {
    pub token: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairResponse {
    pub session_token: String,
}

/// What `vekktord pair:create --json` prints.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairingToken {
    pub token: String,
    pub expires_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnswerApproval {
    pub command_id: CommandId,
    pub decision: crate::ApprovalDecision,
    pub feedback: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImplementPlan {
    pub command_id: CommandId,
    pub turn_id: crate::TurnId,
    pub new_thread_id: Option<ThreadId>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavePlan {
    pub command_id: CommandId,
    pub turn_id: crate::TurnId,
}

#[derive(Serialize, Deserialize)]
pub struct ProviderApiKey {
    pub command_id: CommandId,
    pub api_key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rewind {
    pub command_id: CommandId,
    pub message_id: crate::MessageId,
    pub restore_files: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckoutDiff {
    pub patch: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GitStatus {
    pub branch: String,
    pub default_branch: bool,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitAction {
    Commit { files: Vec<String>, message: String },
    Push,
    Pull,
    CreatePr { title: String, body: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GitRequest {
    pub command_id: CommandId,
    pub action: GitAction,
    pub branch: String,
    pub confirm_default: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GitDraft {
    pub files: Vec<String>,
    pub for_pr: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuggestedText {
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fork {
    pub command_id: CommandId,
    pub thread_id: ThreadId,
    pub message_id: crate::MessageId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForkOrigin {
    pub thread_id: ThreadId,
    pub message_id: crate::MessageId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Search {
    pub query: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedDraft {
    pub content: String,
    pub attachments: Vec<crate::Attachment>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notify {
    Off,
    System,
    Sound,
    Both,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alerts {
    pub mode: Notify,
    pub only_needs_input: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalAction {
    Open,
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Read { offset: u64 },
    Close,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerminalOutput {
    pub bytes: Vec<u8>,
    pub offset: u64,
    pub exited: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasPage {
    pub title: String,
    pub url: String,
    pub waiting: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasReply {
    pub choices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DesktopUpdate {
    pub version: String,
    pub url: String,
    pub signature: String,
}
