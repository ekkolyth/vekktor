//! Callbacks the CLI invokes through control requests.
use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    UserPromptSubmit,
    Stop,
    SubagentStop,
    PreCompact,
    Notification,
    SubagentStart,
    PermissionRequest,
    SessionStart,
}

/// Receives the hook input and the `tool_use_id`, and returns the JSON the CLI expects from the hook.
pub type HookCallback =
    Arc<dyn Fn(Value, Option<String>) -> BoxFuture<'static, anyhow::Result<Value>> + Send + Sync>;

pub struct HookMatcher {
    pub event: HookEvent,
    pub matcher: Option<String>,
    pub hooks: Vec<HookCallback>,
    pub timeout_secs: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolPermissionContext {
    pub agent_id: Option<String>,
    pub tool_use_id: Option<String>,
    pub permission_suggestions: Option<Value>,
}

/// Receives the tool name, the tool input and the request context.
pub type CanUseTool = Arc<
    dyn Fn(
            String,
            Value,
            ToolPermissionContext,
        ) -> BoxFuture<'static, anyhow::Result<PermissionResult>>
        + Send
        + Sync,
>;

#[derive(Clone, Debug, PartialEq)]
pub enum PermissionResult {
    /// `updated_input` replaces the tool input; `None` keeps the original.
    Allow {
        updated_input: Option<Value>,
        updated_permissions: Option<Vec<Value>>,
    },
    Deny {
        message: String,
        interrupt: bool,
    },
}
