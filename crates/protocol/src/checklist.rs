//! The checklist write contract between a provider's projection and the daemon's store.
//! Shapes match the recorded samples under `testdata/contracts/checklist/`.

use std::fmt;

use serde::de::{self, Deserializer};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use crate::{BlockedOn, ChecklistTaskStatus, ExecutionState, Provider as ChecklistProvider};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeStatus {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Root,
    Worker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckStatus {
    Applied,
    Duplicate,
    Stale,
    Gap,
    Invalid,
    Capacity,
}

impl AckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Duplicate => "duplicate",
            Self::Stale => "stale",
            Self::Gap => "gap",
            Self::Invalid => "invalid",
            Self::Capacity => "capacity",
        }
    }
}

/// The only envelope version: it serializes as `1` and refuses any other number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Version1;

impl Serialize for Version1 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(1)
    }
}

impl<'de> Deserialize<'de> for Version1 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match u64::deserialize(deserializer)? {
            1 => Ok(Self),
            other => Err(de::Error::custom(format!(
                "unknown checklist version {other}"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistHeader {
    pub id: String,
    pub thread_id: String,
    pub title: String,
    pub revision: u64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistTaskRecord {
    pub id: String,
    pub checklist_id: String,
    pub parent_task_id: Option<String>,
    pub owner_agent_id: String,
    pub title: String,
    pub position: u64,
    pub status_explanation: Option<String>,
    pub status: ChecklistTaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_on: Option<BlockedOn>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistAgentRunRecord {
    pub id: String,
    pub agent_id: String,
    pub checklist_id: String,
    pub provider: ChecklistProvider,
    pub parent_agent_id: Option<String>,
    pub assigned_task_id: Option<String>,
    pub execution_state: ExecutionState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeTaskBinding {
    pub provider: ChecklistProvider,
    pub session_id: String,
    pub native_task_id: String,
    pub task_id: String,
    pub native_status: NativeStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeAgentKey {
    pub provider: ChecklistProvider,
    pub root_session_id: String,
    pub native_agent_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "provider",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum NativeAttemptKey {
    Codex {
        root_session_id: String,
        thread_id: String,
        native_turn_id: String,
    },
    Claude {
        root_session_id: String,
        agent_id: String,
        native_run_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeAgentBinding {
    pub key: NativeAgentKey,
    pub agent_id: String,
    pub parent_agent_id: Option<String>,
    pub agent_path: Option<String>,
    pub kind: AgentKind,
    pub forwarded_parent_tool_use_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeAttemptBinding {
    pub run_id: String,
    pub key: Option<NativeAttemptKey>,
    pub writer_id: String,
    pub origin_turn_id: String,
    pub launching_run_id: Option<String>,
    pub launch_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeToolReceipt {
    pub run_id: String,
    pub tool_use_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeIdentityState {
    pub agents: Vec<NativeAgentBinding>,
    pub attempts: Vec<NativeAttemptBinding>,
    pub accepted_tools: Vec<NativeToolReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "provider",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum NativeTaskOperation {
    Claude {
        tool_use_id: String,
    },
    Codex {
        thread_id: String,
        native_turn_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ChecklistChange {
    AttachRoot {
        run: ChecklistAgentRunRecord,
        agent: NativeAgentBinding,
        attempt: NativeAttemptBinding,
    },
    RegisterWorker {
        run: ChecklistAgentRunRecord,
        agent: NativeAgentBinding,
        attempt: NativeAttemptBinding,
    },
    BindWorkerAttempt {
        run_id: String,
        key: NativeAttemptKey,
    },
    AssignWorker {
        run_id: String,
        task_id: String,
        initial_tasks: Vec<ChecklistTaskRecord>,
        bindings: Vec<NativeTaskBinding>,
    },
    Tasks {
        tasks: Vec<ChecklistTaskRecord>,
        bindings: Vec<NativeTaskBinding>,
        native_operation: NativeTaskOperation,
    },
    Execution {
        run_id: String,
        execution_state: ExecutionState,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistUpdate {
    pub version: Version1,
    pub thread_id: String,
    pub writer_id: String,
    pub sequence: u64,
    pub source_run_id: String,
    pub change: ChecklistChange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistAck {
    pub status: AckStatus,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistCursor {
    pub writer_id: String,
    pub sequence: u64,
    pub last_envelope_digest: Option<String>,
    pub acknowledged_revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistState {
    pub checklist: Option<ChecklistHeader>,
    pub tasks: Vec<ChecklistTaskRecord>,
    pub runs: Vec<ChecklistAgentRunRecord>,
    pub identity: NativeIdentityState,
    pub bindings: Vec<NativeTaskBinding>,
    pub cursor: Option<ChecklistCursor>,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChecklistRecovery {
    pub done: bool,
    pub recovered_turns: u64,
}

/// What the schema's refinements require beyond the shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidUpdate(pub String);

impl fmt::Display for InvalidUpdate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for InvalidUpdate {}

fn require(condition: bool, message: &str) -> Result<(), InvalidUpdate> {
    if condition {
        Ok(())
    } else {
        Err(InvalidUpdate(message.to_owned()))
    }
}

impl ChecklistTaskRecord {
    pub fn validate(&self) -> Result<(), InvalidUpdate> {
        require(
            !self.id.is_empty()
                && !self.checklist_id.is_empty()
                && !self.owner_agent_id.is_empty()
                && self.parent_task_id.as_deref() != Some(""),
            "Checklist task ids must not be empty",
        )?;
        require(
            self.blocked_on.is_none() || self.status == ChecklistTaskStatus::Blocked,
            "blockedOn requires a blocked task",
        )
    }
}

fn validate_task_batch(tasks: &[ChecklistTaskRecord]) -> Result<(), InvalidUpdate> {
    let mut seen = std::collections::HashSet::new();
    for task in tasks {
        task.validate()?;
        require(seen.insert(task.id.as_str()), "Duplicate task ID")?;
    }
    Ok(())
}

fn validate_run(run: &ChecklistAgentRunRecord) -> Result<(), InvalidUpdate> {
    require(
        !run.id.is_empty() && !run.agent_id.is_empty() && !run.checklist_id.is_empty(),
        "Checklist run ids must not be empty",
    )
}

impl ChecklistState {
    pub fn validate(&self) -> Result<(), InvalidUpdate> {
        validate_task_batch(&self.tasks)
    }
}

impl ChecklistUpdate {
    pub fn validate(&self) -> Result<(), InvalidUpdate> {
        require(
            !self.thread_id.is_empty()
                && !self.writer_id.is_empty()
                && !self.source_run_id.is_empty(),
            "Checklist update ids must not be empty",
        )?;
        require(self.sequence > 0, "Checklist sequence must be positive")?;
        match &self.change {
            ChecklistChange::AttachRoot { run, .. }
            | ChecklistChange::RegisterWorker { run, .. } => validate_run(run),
            ChecklistChange::BindWorkerAttempt { run_id, .. }
            | ChecklistChange::Execution { run_id, .. } => {
                require(!run_id.is_empty(), "Checklist run ids must not be empty")
            }
            ChecklistChange::AssignWorker {
                run_id,
                task_id,
                initial_tasks,
                ..
            } => {
                require(
                    !run_id.is_empty() && !task_id.is_empty(),
                    "Checklist ids must not be empty",
                )?;
                validate_task_batch(initial_tasks)
            }
            ChecklistChange::Tasks { tasks, .. } => validate_task_batch(tasks),
        }
    }
}

/// JSON with object keys sorted by UTF-16 code unit and no whitespace, the form digests hash.
pub fn canonical_json(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
            let parts: Vec<String> = entries
                .into_iter()
                .map(|(key, child)| {
                    format!("{}:{}", Value::String(key.clone()), canonical_json(child))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        scalar => scalar.to_string(),
    }
}

fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub fn digest(update: &ChecklistUpdate) -> String {
    let value = serde_json::to_value(update).expect("a checklist update serializes");
    sha256_hex(&canonical_json(&value))
}

pub fn worker_run_id(writer_id: &str, launching_run_id: &str, launch_id: &str) -> String {
    let value = serde_json::json!([writer_id, launching_run_id, launch_id]);
    format!("worker:{}", sha256_hex(&canonical_json(&value)))
}
