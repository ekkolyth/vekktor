//! A Rust port of the Claude Agent SDK's streaming client: it runs the `claude` CLI as a child
//! process, exchanges stream-json messages and answers the CLI's control requests.
pub mod control;
pub mod hooks;
pub mod message;
pub mod options;
pub mod query;
pub mod transport;

use std::path::PathBuf;

pub use hooks::{
    CanUseTool, HookCallback, HookEvent, HookMatcher, PermissionResult, ToolPermissionContext,
};
pub use message::{Message, UserMessage};
pub use options::{Options, PermissionMode, WrappedCli};
pub use query::Query;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Claude Code not found at {}", .0.display())]
    CliNotFound(PathBuf),
    #[error("could not start the Claude Code process: {0}")]
    Spawn(std::io::Error),
    #[error("could not wrap the Claude Code command: {0:#}")]
    Wrap(anyhow::Error),
    #[error("a message from Claude Code was longer than {limit} bytes")]
    OversizedFrame { limit: usize },
    #[error("could not parse a line from Claude Code ({source}): {line}")]
    Json {
        line: String,
        source: serde_json::Error,
    },
    #[error("the Claude Code process exited ({})", exit_description(*.code))]
    ProcessExited { code: Option<i32> },
    #[error("Claude Code rejected the {subtype} request: {message}")]
    Control { subtype: String, message: String },
    #[error("the {0} request timed out")]
    ControlTimeout(String),
}

pub type Result<T> = std::result::Result<T, Error>;

fn exit_description(code: Option<i32>) -> String {
    match code {
        Some(code) => format!("code {code}"),
        None => "killed by a signal".to_owned(),
    }
}
