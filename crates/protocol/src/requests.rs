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
