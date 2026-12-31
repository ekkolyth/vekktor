use futures::{future::BoxFuture, stream::BoxStream};
use std::{path::PathBuf, sync::Arc};

pub mod checklist;

/// The same CLI overrides apply to probes, interactive sign-in and turns.
pub fn home_env(
    provider: protocol::Provider,
    root: &std::path::Path,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    match provider {
        protocol::Provider::Claude => vec![(
            "CLAUDE_CONFIG_DIR".into(),
            root.join(".claude").into_os_string(),
        )],
        protocol::Provider::Codex => {
            let path = root.join(".codex").into_os_string();
            vec![
                ("CODEX_HOME".into(), path.clone()),
                ("CODEX_SQLITE_HOME".into(), path),
            ]
        }
    }
}

pub mod claude;
pub mod codex;
pub mod fake;
pub mod limits;
pub mod messages;
pub mod process;
pub mod questions;
mod registry;
pub mod skills;
mod snapshot;

pub use checklist::ChecklistTurn;
pub use platform::ProcessIdentity;
pub use protocol::checklist::ChecklistUpdate;
pub use registry::{BackgroundLease, SessionKey, SessionLease, SessionRegistry};

#[derive(Clone)]
pub struct SessionConfig {
    pub model_options: protocol::ModelOptions,
    pub interaction_mode: protocol::InteractionMode,
    pub thread_id: protocol::ThreadId,
    pub permission_revision: i64,
    pub permission_mode: protocol::PermissionMode,
    pub cwd: PathBuf,
    pub sandbox: Arc<dyn sandbox::Sandbox>,
    pub policy: sandbox::Policy,
    pub model: String,
    pub resume: Option<String>,
    pub fork: Option<(String, String)>,
    pub instructions: String,
    pub mcp: McpConfig,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpConfig {
    pub servers: Vec<String>,
    pub url: String,
    pub bearer: String,
}

#[derive(Clone, Debug, Default)]
pub struct Prompt {
    pub text: String,
    /// The note naming each attached file, sent after the text. Kept apart from `text` so skill
    /// mentions are read from what the user wrote and the note goes out once.
    pub attachment_text: String,
    pub images: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
    pub checklist: Option<ChecklistTurn>,
    /// `None` refuses the questions the agent asks
    pub questions: Option<Arc<dyn questions::AskHandler>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ProviderEvent {
    SessionId(String),
    ReplyId(String),
    /// the assistant message's full current content; the stored content is replaced, never appended to
    Text(String),
    Plan(String),
    Usage(protocol::TurnUsage),
    Compacted(protocol::Compaction),
    /// the full current thinking; replaces
    Thinking(String),
    ToolStarted(ToolStart),
    ToolResultDetails {
        tool_id: String,
        exit_code: Option<i32>,
        diff: Option<String>,
    },
    ToolOutput {
        tool_id: String,
        output: String,
    },
    ToolCompleted {
        tool_id: String,
        output: Option<String>,
    },
    TaskUpdated(TaskUpdate),
    /// a change to the thread's checklist; the daemon numbers and stores it
    Checklist(ChecklistUpdate),
    /// always immediately followed by `Failed`
    UsageLimit {
        resets_at: Option<protocol::Timestamp>,
    },
    WaitingOnTasks(bool),
    Completed,
    Interrupted,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolStart {
    pub tool_id: String,
    pub name: String,
    pub preview: Option<String>,
    pub task_native_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskUpdate {
    pub exit_code: Option<i32>,
    pub kind: protocol::TaskKind,
    pub process_id: Option<String>,
    pub native_task_id: String,
    pub tool_id: Option<String>,
    pub parent_native_task_id: Option<String>,
    pub subagent_type: Option<String>,
    pub description: String,
    pub status: protocol::TaskStatus,
    pub background: bool,
    pub last_tool: Option<String>,
    pub summary: Option<String>,
    pub tool_uses: Option<i64>,
    pub tokens: Option<i64>,
    pub started_at: protocol::Timestamp,
    pub completed_at: Option<protocol::Timestamp>,
}

pub trait Provider: Send + Sync {
    fn kind(&self) -> protocol::Provider;
    fn open(&self, config: SessionConfig) -> BoxFuture<'static, anyhow::Result<Box<dyn Session>>>;
}

pub type StopTasks =
    Box<dyn Fn(Vec<String>) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;

pub trait Session: Send {
    fn task_control(&self) -> StopTasks {
        Box::new(|_| Box::pin(async { anyhow::bail!("background tasks unavailable") }))
    }
    fn send(
        &mut self,
        prompt: Prompt,
    ) -> BoxFuture<'_, anyhow::Result<BoxStream<'static, ProviderEvent>>>;
    fn stop_background(&mut self, _ids: Vec<String>) -> BoxFuture<'_, anyhow::Result<()>> {
        self.interrupt()
    }

    fn interrupt(&mut self) -> BoxFuture<'_, anyhow::Result<()>>;
    /// writes `prompt` into the running turn as another user message
    fn steer(&mut self, prompt: Prompt) -> BoxFuture<'_, anyhow::Result<()>>;
    fn close(self: Box<Self>) -> BoxFuture<'static, ()>;
    /// false after a stall, an exit, an oversized frame or an interrupt that stopped the lineage
    fn is_reusable(&self) -> bool;
    /// the running provider process's group id (its pid, since both providers spawn with
    /// `process_group(0)`) and start token; `None` when no process runs
    fn process_group_id(&self) -> Option<ProcessIdentity>;
}
