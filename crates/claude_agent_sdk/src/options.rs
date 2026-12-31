use crate::hooks::{CanUseTool, HookMatcher};
use std::{ffi::OsString, path::PathBuf, sync::Arc};

pub struct Options {
    pub cli_path: PathBuf,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub resume: Option<String>,
    pub fork: Option<(String, String)>,
    pub append_system_prompt: Option<String>,
    pub mcp_config: Option<serde_json::Value>,
    pub hooks: Vec<HookMatcher>,
    pub can_use_tool: Option<CanUseTool>,
    pub env: Vec<(OsString, OsString)>,
    /// Rewrites the program and arguments just before the spawn, for example to run the CLI in a sandbox.
    pub wrap:
        Option<Box<dyn Fn(PathBuf, Vec<OsString>) -> anyhow::Result<WrappedCli> + Send + Sync>>,
    pub permission_mode: Option<PermissionMode>,
    /// Asks the CLI to forward the text a subagent writes, not only its tool calls.
    pub forward_subagent_text: bool,
    /// The longest stdout line accepted, in bytes.
    pub max_buffer_size: usize,
    /// Called with each line the CLI writes to stderr. When unset, stderr is not piped.
    pub stderr: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

/// The command `wrap` returns: what to spawn, and the variables to remove from its environment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WrappedCli {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env_remove: Vec<OsString>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    BypassPermissions,
    DontAsk,
    Auto,
}

impl PermissionMode {
    pub(crate) fn as_arg(self) -> &'static str {
        match self {
            PermissionMode::Default => "default",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Plan => "plan",
            PermissionMode::BypassPermissions => "bypassPermissions",
            PermissionMode::DontAsk => "dontAsk",
            PermissionMode::Auto => "auto",
        }
    }
}
