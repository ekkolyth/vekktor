//! Frames the CLI writes to stdout and the user messages sent to it.
use crate::Error;
use serde::Deserialize;
use serde_json::{Value, json};

/// One stdout line: a message for the consumer, or a control frame the query loop consumes.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Message(Message),
    ControlRequest(ControlRequestFrame),
    ControlResponse(ControlResponseFrame),
    ControlCancel { request_id: String },
}

impl Frame {
    pub fn as_message(&self) -> Option<&Message> {
        match self {
            Frame::Message(message) => Some(message),
            _ => None,
        }
    }

    pub fn is_control_response(&self) -> bool {
        matches!(self, Frame::ControlResponse(_))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ControlRequestFrame {
    pub request_id: String,
    pub request: Value,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ControlResponseFrame {
    pub response: ControlResponseBody,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ControlResponseBody {
    pub subtype: String,
    pub request_id: String,
    pub response: Option<Value>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct CancelFrame {
    request_id: String,
}

/// Blank lines, lines that do not start with `{` and frames of an unknown `type` give `None`. So do
/// `session_state_changed` frames the CLI marks `sdk_host_only`. Malformed JSON is an error.
pub fn parse_line(line: &str) -> Result<Option<Frame>, Error> {
    let line = line.trim();
    if !line.starts_with('{') {
        return Ok(None);
    }
    let json_error = |source| Error::Json {
        line: line.to_owned(),
        source,
    };
    let value: Value = serde_json::from_str(line).map_err(json_error)?;
    let frame = match value["type"].as_str().unwrap_or_default() {
        "system" | "assistant" | "user" | "result" | "stream_event" | "rate_limit_event" => {
            let host_only = value["subtype"] == "session_state_changed"
                && value["sdk_host_only"] == Value::Bool(true);
            if host_only {
                return Ok(None);
            }
            Frame::Message(serde_json::from_value(value).map_err(json_error)?)
        }
        "control_request" => {
            Frame::ControlRequest(serde_json::from_value(value).map_err(json_error)?)
        }
        "control_response" => {
            Frame::ControlResponse(serde_json::from_value(value).map_err(json_error)?)
        }
        "control_cancel_request" => {
            let cancel: CancelFrame = serde_json::from_value(value).map_err(json_error)?;
            Frame::ControlCancel {
                request_id: cancel.request_id,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(frame))
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    System(SystemMessage),
    Assistant(AssistantMessage),
    User(UserMessageFrame),
    Result(ResultMessage),
    StreamEvent(StreamEvent),
    RateLimitEvent(RateLimitEvent),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum SystemMessage {
    Init(SystemInit),
    CompactBoundary {
        compact_metadata: Option<Value>,
    },
    TaskStarted(TaskStarted),
    TaskProgress(TaskProgress),
    TaskNotification(TaskNotification),
    TaskUpdated(TaskUpdated),
    BackgroundTasksChanged(BackgroundTasks),
    /// `commands_changed`, `hook_started`, `session_state_changed` and every other subtype.
    #[serde(other)]
    Other,
}

/// Only `session_id` is guaranteed: most `init` frames of a long session carry `type`, `subtype`
/// and `session_id` and nothing else.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct SystemInit {
    pub session_id: String,
    pub claude_code_version: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(rename = "permissionMode")]
    pub permission_mode: Option<String>,
    pub uuid: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TaskStarted {
    pub task_id: String,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub task_type: Option<String>,
    pub tool_use_id: Option<String>,
    pub is_backgrounded: Option<bool>,
    pub description: Option<String>,
    pub subagent_type: Option<String>,
    pub parent_task_id: Option<String>,
    pub ambient: Option<bool>,
    pub skip_transcript: Option<bool>,
    pub prompt: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TaskProgress {
    pub task_id: String,
    pub run_id: Option<String>,
    pub description: String,
    pub last_tool_name: Option<String>,
    pub summary: Option<String>,
    pub usage: TaskUsage,
    pub tool_use_id: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TaskUsage {
    pub total_tokens: i64,
    pub tool_uses: i64,
    pub duration_ms: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TaskNotification {
    #[serde(alias = "exitCode")]
    pub exit_code: Option<i32>,
    pub output: Option<String>,
    pub task_id: String,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub status: String,
    pub summary: Option<String>,
    pub usage: Option<TaskUsage>,
    pub tool_use_id: Option<String>,
    pub output_file: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TaskUpdated {
    pub task_id: String,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub patch: TaskPatch,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TaskPatch {
    #[serde(alias = "exitCode")]
    pub exit_code: Option<i32>,
    pub output: Option<String>,
    pub is_backgrounded: Option<bool>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub end_time: Option<i64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BackgroundTasks {
    pub tasks: Vec<BackgroundTask>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BackgroundTask {
    pub task_id: String,
    pub run_id: Option<String>,
    pub task_type: Option<String>,
    pub description: String,
    pub subagent_type: Option<String>,
    pub parent_task_id: Option<String>,
    pub ambient: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct AssistantMessage {
    pub message: AssistantBody,
    pub parent_tool_use_id: Option<String>,
    pub session_id: Option<String>,
    pub uuid: Option<String>,
    pub agent_id: Option<String>,
    pub error: Option<String>,
    pub api_error_params: Option<ApiErrorParams>,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct AssistantBody {
    pub usage: Option<Value>,
    pub id: Option<String>,
    pub model: Option<String>,
    pub content: Vec<AssistantBlock>,
    pub stop_reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        signature: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: ToolResultContent,
        is_error: Option<bool>,
    },
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct UserMessageFrame {
    pub message: UserBody,
    pub parent_tool_use_id: Option<String>,
    pub session_id: Option<String>,
    pub uuid: Option<String>,
    pub agent_id: Option<String>,
    pub tool_use_result: Option<Value>,
    #[serde(rename = "isReplay")]
    pub is_replay: Option<bool>,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct UserBody {
    #[serde(default)]
    pub role: String,
    pub content: UserContent,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum UserContent {
    Text(String),
    Blocks(Vec<UserBlock>),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UserBlock {
    Text {
        text: String,
    },
    ToolResult {
        tool_use_id: String,
        content: ToolResultContent,
        is_error: Option<bool>,
    },
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ToolResultContent {
    Text(String),
    Items(Vec<Value>),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ResultMessage {
    pub usage: Option<Value>,
    #[serde(rename = "modelUsage")]
    pub model_usage: Option<Value>,
    pub subtype: String,
    pub is_error: bool,
    pub result: Option<String>,
    pub errors: Option<Vec<String>>,
    pub session_id: Option<String>,
    pub stop_reason: Option<String>,
    pub num_turns: Option<i64>,
    pub total_cost_usd: Option<f64>,
    pub terminal_reason: Option<String>,
    pub api_error_status: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct StreamEvent {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub event: Value,
    pub parent_tool_use_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct RateLimitEvent {
    pub rate_limit_info: RateLimitInfo,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct RateLimitInfo {
    pub status: String,
    #[serde(rename = "resetsAt")]
    pub resets_at: Option<i64>,
    #[serde(rename = "rateLimitType")]
    pub rate_limit_type: Option<String>,
    pub utilization: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ApiErrorParams {
    pub rate_limit_info: Option<RateLimitInfo>,
}

/// A prompt for the CLI: plain text, or content blocks such as images.
#[derive(Clone, Debug, PartialEq)]
pub struct UserMessage {
    content: Value,
}

impl UserMessage {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: Value::String(text.into()),
        }
    }

    /// `blocks` are Anthropic content blocks, for example
    /// `{"type":"image","source":{"type":"base64","media_type":…,"data":…}}`.
    pub fn blocks(blocks: Vec<Value>) -> Self {
        Self {
            content: Value::Array(blocks),
        }
    }

    pub(crate) fn to_frame(&self) -> Value {
        json!({
            "type": "user",
            "session_id": "",
            "message": { "role": "user", "content": self.content },
            "parent_tool_use_id": null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_only_session_state_frame_is_dropped() {
        let frame = r#"{"type":"system","subtype":"session_state_changed","state":"idle","sdk_host_only":true}"#;
        assert_eq!(parse_line(frame).unwrap(), None);
        let shared = r#"{"type":"system","subtype":"session_state_changed","state":"idle"}"#;
        assert_eq!(
            parse_line(shared).unwrap(),
            Some(Frame::Message(Message::System(SystemMessage::Other)))
        );
    }
}
