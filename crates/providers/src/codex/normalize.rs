use crate::{
    ProviderEvent,
    limits::cap_task_text,
    snapshot::{Snapshot, ToolSnap, diff},
};
use codex_app_server::{
    generated::servernotification::{self as notification, ServerNotification, ThreadItem},
    view::{self, Event, Item},
};
use jiff::Timestamp;
use serde_json::Value;
use std::collections::VecDeque;

/// a subagent keeps its most recent tool calls only
const CHILD_TOOL_LIMIT: usize = 12;
const USAGE_LIMIT_ERROR: &str = "usageLimitExceeded";

struct ToolRecord {
    tool_id: String,
    name: String,
    preview: Option<String>,
    output: Option<String>,
    complete: bool,
    started_at: Timestamp,
    completed_at: Option<Timestamp>,
}

impl ToolRecord {
    fn activity_at(&self) -> Timestamp {
        self.completed_at.unwrap_or(self.started_at)
    }
}

/// A tool call as the thread item states it, before it is stored.
struct ToolDraft {
    name: String,
    preview: Option<String>,
    output: Option<String>,
}

enum End {
    Completed,
    Interrupted,
    Failed { error: String, usage_limit: bool },
}

/// Turns the notifications of one Codex thread into `ProviderEvent`s. The root thread shows
/// command executions only; a subagent's thread (`child`) shows every tool call, for its task.
pub struct CodexNormalizer {
    child_transcript: bool,
    content: String,
    assistant_item: Option<String>,
    live_assistant_complete: bool,
    session: Option<String>,
    end: Option<End>,
    tools: Vec<ToolRecord>,
    recently_evicted: VecDeque<String>,
    usage_resets_at: Option<Timestamp>,
    previous: Snapshot,
}

impl CodexNormalizer {
    pub fn root() -> Self {
        Self::new(false)
    }

    pub fn child() -> Self {
        Self::new(true)
    }

    fn new(child_transcript: bool) -> Self {
        Self {
            child_transcript,
            content: String::new(),
            assistant_item: None,
            live_assistant_complete: false,
            session: None,
            end: None,
            tools: Vec::new(),
            recently_evicted: VecDeque::new(),
            usage_resets_at: None,
            previous: Snapshot::default(),
        }
    }

    /// The events this notification adds, ending with the turn's end events when it ends the turn.
    /// `hydrating` marks items replayed from a thread snapshot rather than seen live.
    pub fn apply(
        &mut self,
        frame: &ServerNotification,
        hydrating: bool,
        now: Timestamp,
    ) -> Vec<ProviderEvent> {
        // read after the turn ended too: a parent waiting on subagents still needs the latest
        // reset time when its wake turn hits the limit
        if let Event::RateLimitsUpdated(params) = view::event(frame) {
            let snapshot = &params.rate_limits;
            if snapshot
                .limit_id
                .as_deref()
                .is_none_or(|limit_id| limit_id == "codex")
            {
                self.usage_resets_at = reset_time(snapshot);
            }
            return Vec::new();
        }
        if self.end.is_some() {
            return Vec::new();
        }
        if let ServerNotification::Variant41 { params, .. } = frame
            && !hydrating
        {
            if let Some(tool) = self
                .tools
                .iter_mut()
                .find(|t| t.tool_id == params.item_id && !t.complete)
            {
                let output = tool.output.get_or_insert_default();
                output.push_str(&params.delta);
                *output = crate::limits::cap_output(output).0;
                return vec![ProviderEvent::ToolOutput {
                    tool_id: params.item_id.clone(),
                    output: output.clone(),
                }];
            }
            return Vec::new();
        }
        match view::event(frame) {
            Event::ThreadStarted(params) => self.session = Some(params.thread.id.clone()),
            Event::TurnStarted(params) => self.session = Some(params.thread_id.clone()),
            Event::AgentMessageDelta(params) => self.apply_delta(&params.item_id, &params.delta),
            Event::ItemStarted(params) => self.apply_item(&params.item, false, hydrating, now),
            Event::ItemCompleted(params) => self.apply_item(&params.item, true, hydrating, now),
            Event::Error(params) if !params.will_retry => {
                self.end = Some(End::Failed {
                    error: params.error.message.clone(),
                    usage_limit: is_usage_limit(&params.error),
                });
            }
            Event::TurnCompleted(params) => {
                self.session = Some(params.thread_id.clone());
                self.end = Some(match params.turn.status {
                    notification::TurnStatus::Completed => End::Completed,
                    notification::TurnStatus::Interrupted => End::Interrupted,
                    _ => End::Failed {
                        error: params
                            .turn
                            .error
                            .as_ref()
                            .map(|error| error.message.clone())
                            .unwrap_or_default(),
                        usage_limit: false,
                    },
                });
            }
            _ => {}
        }
        let mut events = self.advance();
        if let Event::ItemCompleted(params) = view::event(frame) {
            match &params.item {
                ThreadItem::Variant6 {
                    id,
                    exit_code: Some(code),
                    ..
                } => events.push(ProviderEvent::ToolResultDetails {
                    tool_id: id.clone(),
                    exit_code: Some(*code),
                    diff: None,
                }),
                ThreadItem::Variant7 { id, changes, .. } => {
                    events.push(ProviderEvent::ToolResultDetails {
                        tool_id: id.clone(),
                        exit_code: None,
                        diff: Some(
                            changes
                                .iter()
                                .map(|c| format!("--- a/{}\n+++ b/{}\n{}", c.path, c.path, c.diff))
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ),
                    })
                }
                _ => {}
            }
        }
        match &self.end {
            Some(End::Completed) => events.push(ProviderEvent::Completed),
            Some(End::Interrupted) => events.push(ProviderEvent::Interrupted),
            Some(End::Failed { error, usage_limit }) => {
                if *usage_limit {
                    events.push(ProviderEvent::UsageLimit {
                        resets_at: self.usage_resets_at,
                    });
                }
                events.push(ProviderEvent::Failed(error.clone()));
            }
            None => {}
        }
        events
    }

    /// Records the thread id the server answered with, before any notification names it.
    pub fn bind_session(&mut self, session: &str) -> Vec<ProviderEvent> {
        self.session = Some(session.to_owned());
        self.advance()
    }

    /// Lets a follow-up turn on the same thread end again.
    pub fn resume(&mut self) {
        self.end = None;
    }

    /// The id of the assistant message that finished live, not through a snapshot.
    pub fn completed_live_assistant_id(&self) -> Option<&str> {
        self.live_assistant_complete
            .then_some(self.assistant_item.as_deref())
            .flatten()
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    /// The name of the tool call with the newest activity.
    pub fn last_tool(&self) -> Option<&str> {
        let mut latest: Option<&ToolRecord> = None;
        for tool in &self.tools {
            if latest.is_none_or(|current| tool.activity_at() >= current.activity_at()) {
                latest = Some(tool);
            }
        }
        latest.map(|tool| tool.name.as_str())
    }

    pub fn usage_resets_at(&self) -> Option<Timestamp> {
        self.usage_resets_at
    }

    pub fn set_usage_resets_at(&mut self, resets_at: Option<Timestamp>) {
        self.usage_resets_at = resets_at;
    }

    fn advance(&mut self) -> Vec<ProviderEvent> {
        let next = Snapshot {
            session: self.session.clone(),
            content: self.content.clone(),
            tools: self
                .tools
                .iter()
                .map(|tool| ToolSnap {
                    tool_id: tool.tool_id.clone(),
                    name: tool.name.clone(),
                    preview: tool.preview.clone(),
                    task: None,
                    complete: tool.complete,
                    output: tool.output.clone(),
                })
                .collect(),
            ..Snapshot::default()
        };
        let events = diff(&self.previous, &next);
        self.previous = next;
        events
    }

    fn apply_delta(&mut self, item_id: &str, delta: &str) {
        if self.assistant_item.as_deref() != Some(item_id) {
            self.assistant_item = Some(item_id.to_owned());
            self.content.clear();
            self.live_assistant_complete = false;
        }
        self.content = self.child_text(&format!("{}{delta}", self.content));
    }

    fn apply_item(&mut self, item: &ThreadItem, complete: bool, hydrating: bool, now: Timestamp) {
        let server = match item {
            ThreadItem::Variant8 { server, .. } => Some(server),
            _ => None,
        };
        let item = view::item(item);
        if let Item::AgentMessage { id, text } = item {
            if hydrating && text.is_empty() {
                return;
            }
            if complete || !text.is_empty() {
                if !hydrating {
                    self.live_assistant_complete = complete && !text.is_empty();
                }
                self.assistant_item = Some(id.to_owned());
                self.content = self.child_text(text);
            }
            return;
        }
        let (id, started_at_ms, completed_at_ms) = match &item {
            Item::CommandExecution {
                id,
                started_at_ms,
                completed_at_ms,
                ..
            } => (*id, *started_at_ms, *completed_at_ms),
            Item::McpToolCall { id, .. }
            | Item::DynamicToolCall { id, .. }
            | Item::FileChange { id, .. }
            | Item::WebSearch { id, .. } => (*id, None, None),
            _ => return,
        };
        let Some(draft) = self.tool_draft(&item) else {
            return;
        };
        let previous = self.tools.iter().find(|tool| tool.tool_id == id);
        if previous.is_some_and(|tool| !complete || (hydrating && tool.complete)) {
            return;
        }
        if complete && !hydrating && self.recently_evicted.iter().any(|evicted| evicted == id) {
            return;
        }
        let started_at = started_at_ms
            .and_then(|ms| Timestamp::from_millisecond(ms).ok())
            .or(previous.map(|tool| tool.started_at))
            .unwrap_or(now);
        let record = ToolRecord {
            tool_id: id.to_owned(),
            name: match server {
                Some(name) => self.child_text(&format!("mcp__{name}__{}", draft.name)),
                None => self.child_text(&draft.name),
            },
            preview: draft.preview.map(|preview| self.child_text(&preview)),
            output: draft
                .output
                .or_else(|| previous.and_then(|tool| tool.output.clone())),
            complete,
            started_at,
            completed_at: complete.then(|| {
                completed_at_ms
                    .and_then(|ms| Timestamp::from_millisecond(ms).ok())
                    .unwrap_or(now)
            }),
        };
        self.store_tool(record);
    }

    fn store_tool(&mut self, record: ToolRecord) {
        self.recently_evicted
            .retain(|evicted| *evicted != record.tool_id);
        if let Some(existing) = self
            .tools
            .iter_mut()
            .find(|tool| tool.tool_id == record.tool_id)
        {
            *existing = record;
            return;
        }
        if self.child_transcript && self.tools.len() == CHILD_TOOL_LIMIT {
            let oldest = self.tools.remove(0);
            self.recently_evicted.push_back(oldest.tool_id);
            if self.recently_evicted.len() > CHILD_TOOL_LIMIT {
                self.recently_evicted.pop_front();
            }
        }
        self.tools.push(record);
    }

    fn tool_draft(&self, item: &Item) -> Option<ToolDraft> {
        match item {
            Item::CommandExecution {
                command,
                aggregated_output,
                ..
            } => Some(ToolDraft {
                name: "commandExecution".to_owned(),
                preview: Some((*command).to_owned()),
                output: aggregated_output.map(str::to_owned),
            }),
            _ if !self.child_transcript
                && !matches!(item, Item::FileChange { .. } | Item::McpToolCall { .. }) =>
            {
                None
            }
            Item::McpToolCall {
                tool,
                arguments,
                result,
                error,
                ..
            } => Some(ToolDraft {
                name: (*tool).to_owned(),
                preview: json_text(arguments),
                output: error.map(|error| error.message.clone()).or_else(|| {
                    let text = result
                        .map(|result| content_text(&result.content))
                        .unwrap_or_default();
                    if text.is_empty() {
                        result
                            .and_then(|result| result.structured_content.as_ref())
                            .and_then(json_text)
                    } else {
                        Some(text)
                    }
                }),
            }),
            Item::DynamicToolCall {
                tool,
                arguments,
                content_items,
                ..
            } => Some(ToolDraft {
                name: (*tool).to_owned(),
                preview: json_text(arguments),
                output: content_items.map(|items| {
                    let parts: Vec<Value> = items
                        .iter()
                        .filter_map(|part| serde_json::to_value(part).ok())
                        .collect();
                    content_text(&parts)
                }),
            }),
            Item::FileChange { changes, .. } => Some(ToolDraft {
                name: "fileChange".to_owned(),
                preview: Some(
                    changes
                        .iter()
                        .map(|change| change.path.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                output: Some(
                    changes
                        .iter()
                        .map(|change| change.diff.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            }),
            Item::WebSearch { query, results, .. } => Some(ToolDraft {
                name: "webSearch".to_owned(),
                preview: Some((*query).to_owned()),
                output: results.and_then(|results| serde_json::to_string(results).ok()),
            }),
            _ => None,
        }
    }

    fn child_text(&self, text: &str) -> String {
        if self.child_transcript {
            cap_task_text(text)
        } else {
            text.to_owned()
        }
    }
}

fn is_usage_limit(error: &notification::TurnError) -> bool {
    // compared as serialized so the check does not depend on the generated variant names
    error
        .codex_error_info
        .as_ref()
        .and_then(|info| serde_json::to_value(info).ok())
        == Some(Value::String(USAGE_LIMIT_ERROR.to_owned()))
}

/// When the usage limit lifts: the newest reset among the windows that are used up, else among
/// all windows.
fn reset_time(snapshot: &notification::RateLimitSnapshot) -> Option<Timestamp> {
    let windows: Vec<&notification::RateLimitWindow> = [&snapshot.primary, &snapshot.secondary]
        .into_iter()
        .flatten()
        .collect();
    let used_up = windows.iter().any(|window| window.used_percent >= 100);
    windows
        .iter()
        .filter(|window| !used_up || window.used_percent >= 100)
        .filter_map(|window| window.resets_at)
        .max()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
}

fn json_text(value: &Value) -> Option<String> {
    serde_json::to_string(value).ok()
}

fn content_text(parts: &[Value]) -> String {
    parts
        .iter()
        .filter(|part| matches!(part["type"].as_str(), Some("text" | "inputText")))
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
