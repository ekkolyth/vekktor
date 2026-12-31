use crate::generated::servernotification::{self as n, ServerNotification, ThreadItem};
use serde_json::Value;
use std::collections::HashMap;

/// The notifications the providers read, named. Everything else is `Other`.
pub enum Event<'a> {
    Error(&'a n::ErrorNotification),
    ThreadStarted(&'a n::ThreadStartedNotification),
    TurnStarted(&'a n::TurnStartedNotification),
    TurnCompleted(&'a n::TurnCompletedNotification),
    PlanUpdated(&'a n::TurnPlanUpdatedNotification),
    ItemStarted(&'a n::ItemStartedNotification),
    ItemCompleted(&'a n::ItemCompletedNotification),
    AgentMessageDelta(&'a n::AgentMessageDeltaNotification),
    RateLimitsUpdated(&'a n::AccountRateLimitsUpdatedNotification),
    Other(&'a ServerNotification),
}

/// The thread items the providers read, named. Everything else is `Other`.
pub enum Item<'a> {
    AgentMessage {
        id: &'a str,
        text: &'a str,
    },
    CommandExecution {
        id: &'a str,
        command: &'a str,
        aggregated_output: Option<&'a str>,
        started_at_ms: Option<i64>,
        completed_at_ms: Option<i64>,
    },
    FileChange {
        id: &'a str,
        changes: &'a [n::FileUpdateChange],
    },
    McpToolCall {
        id: &'a str,
        tool: &'a str,
        arguments: &'a Value,
        result: Option<&'a n::McpToolCallResult>,
        error: Option<&'a n::McpToolCallError>,
    },
    DynamicToolCall {
        id: &'a str,
        tool: &'a str,
        arguments: &'a Value,
        content_items: Option<&'a [n::DynamicToolCallOutputContentItem]>,
    },
    CollabAgentToolCall {
        id: &'a str,
        tool: &'a n::CollabAgentTool,
        status: &'a n::CollabAgentToolCallStatus,
        sender_thread_id: &'a str,
        receiver_thread_ids: &'a [String],
        agents_states: &'a HashMap<String, n::CollabAgentState>,
        prompt: Option<&'a str>,
    },
    SubAgentActivity {
        id: &'a str,
        agent_path: &'a str,
        agent_thread_id: &'a str,
        kind: &'a n::SubAgentActivityKind,
    },
    WebSearch {
        id: &'a str,
        query: &'a str,
        results: Option<&'a [Value]>,
    },
    ContextCompaction {
        id: &'a str,
    },
    Other(&'a ThreadItem),
}

pub fn event(notification: &ServerNotification) -> Event<'_> {
    match notification {
        ServerNotification::Variant0 { params, .. } => Event::Error(params),
        ServerNotification::Variant1 { params, .. } => Event::ThreadStarted(params),
        ServerNotification::Variant24 { params, .. } => Event::TurnStarted(params),
        ServerNotification::Variant26 { params, .. } => Event::TurnCompleted(params),
        ServerNotification::Variant29 { params, .. } => Event::PlanUpdated(params),
        ServerNotification::Variant30 { params, .. } => Event::ItemStarted(params),
        ServerNotification::Variant34 { params, .. } => Event::ItemCompleted(params),
        ServerNotification::Variant35 { params, .. } => Event::AgentMessageDelta(params),
        ServerNotification::Variant52 { params, .. } => Event::RateLimitsUpdated(params),
        other => Event::Other(other),
    }
}

/// Each arm names its item type, so a regenerated schema that renumbers the variants fails to
/// compile instead of reading one item as another.
pub fn item(thread_item: &ThreadItem) -> Item<'_> {
    match thread_item {
        ThreadItem::Variant2 {
            type_: n::AgentMessageThreadItemType::AgentMessage,
            id,
            text,
            ..
        } => Item::AgentMessage { id, text },
        ThreadItem::Variant6 {
            type_: n::CommandExecutionThreadItemType::CommandExecution,
            id,
            command,
            aggregated_output,
            started_at_ms,
            completed_at_ms,
            ..
        } => Item::CommandExecution {
            id,
            command,
            aggregated_output: aggregated_output.as_deref(),
            started_at_ms: *started_at_ms,
            completed_at_ms: *completed_at_ms,
        },
        ThreadItem::Variant7 {
            type_: n::FileChangeThreadItemType::FileChange,
            id,
            changes,
            ..
        } => Item::FileChange { id, changes },
        ThreadItem::Variant8 {
            type_: n::McpToolCallThreadItemType::McpToolCall,
            id,
            tool,
            arguments,
            result,
            error,
            ..
        } => Item::McpToolCall {
            id,
            tool,
            arguments,
            result: result.as_ref(),
            error: error.as_ref(),
        },
        ThreadItem::Variant9 {
            type_: n::DynamicToolCallThreadItemType::DynamicToolCall,
            id,
            tool,
            arguments,
            content_items,
            ..
        } => Item::DynamicToolCall {
            id,
            tool,
            arguments,
            content_items: content_items.as_deref(),
        },
        ThreadItem::Variant10 {
            type_: n::CollabAgentToolCallThreadItemType::CollabAgentToolCall,
            id,
            tool,
            status,
            sender_thread_id,
            receiver_thread_ids,
            agents_states,
            prompt,
            ..
        } => Item::CollabAgentToolCall {
            id,
            tool,
            status,
            sender_thread_id,
            receiver_thread_ids,
            agents_states,
            prompt: prompt.as_deref(),
        },
        ThreadItem::Variant11 {
            type_: n::SubAgentActivityThreadItemType::SubAgentActivity,
            id,
            agent_path,
            agent_thread_id,
            kind,
            ..
        } => Item::SubAgentActivity {
            id,
            agent_path,
            agent_thread_id,
            kind,
        },
        ThreadItem::Variant12 {
            type_: n::WebSearchThreadItemType::WebSearch,
            id,
            query,
            results,
            ..
        } => Item::WebSearch {
            id,
            query,
            results: results.as_deref(),
        },
        ThreadItem::Variant18 {
            type_: n::ContextCompactionThreadItemType::ContextCompaction,
            id,
            ..
        } => Item::ContextCompaction { id },
        other => Item::Other(other),
    }
}

/// The thread a notification belongs to; `None` for notifications the providers do not read.
pub fn thread_id(notification: &ServerNotification) -> Option<&str> {
    if let ServerNotification::Variant22 { params, .. } = notification {
        return Some(&params.thread_id);
    }
    if let ServerNotification::Variant41 { params, .. } = notification {
        return Some(&params.thread_id);
    }
    match event(notification) {
        Event::Error(p) => Some(&p.thread_id),
        Event::ThreadStarted(p) => Some(&p.thread.id),
        Event::TurnStarted(p) => Some(&p.thread_id),
        Event::TurnCompleted(p) => Some(&p.thread_id),
        Event::PlanUpdated(p) => Some(&p.thread_id),
        Event::ItemStarted(p) => Some(&p.thread_id),
        Event::ItemCompleted(p) => Some(&p.thread_id),
        Event::AgentMessageDelta(p) => Some(&p.thread_id),
        Event::RateLimitsUpdated(_) | Event::Other(_) => None,
    }
}

/// The turn a notification belongs to; `None` for notifications that carry no turn.
pub fn turn_id(notification: &ServerNotification) -> Option<&str> {
    if let ServerNotification::Variant22 { params, .. } = notification {
        return Some(&params.turn_id);
    }
    if let ServerNotification::Variant41 { params, .. } = notification {
        return Some(&params.turn_id);
    }
    match event(notification) {
        Event::Error(p) => Some(&p.turn_id),
        Event::TurnStarted(p) => Some(&p.turn.id),
        Event::TurnCompleted(p) => Some(&p.turn.id),
        Event::PlanUpdated(p) => Some(&p.turn_id),
        Event::ItemStarted(p) => Some(&p.turn_id),
        Event::ItemCompleted(p) => Some(&p.turn_id),
        Event::AgentMessageDelta(p) => Some(&p.turn_id),
        Event::ThreadStarted(_) | Event::RateLimitsUpdated(_) | Event::Other(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn views_name_every_sample_frame_the_providers_read() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/contracts/subagents.jsonl"
        ))
        .unwrap();
        let kinds: Vec<&'static str> = text
            .lines()
            .map(|l| {
                let n: ServerNotification = serde_json::from_str(l).unwrap();
                match event(&n) {
                    Event::ItemCompleted(p) => match item(&p.item) {
                        Item::CollabAgentToolCall { .. } => "collab",
                        Item::SubAgentActivity { .. } => "activity",
                        Item::AgentMessage { .. } => "message",
                        Item::McpToolCall { .. } => "mcp",
                        Item::DynamicToolCall { .. } => "dynamic",
                        Item::FileChange { .. } => "file",
                        Item::WebSearch { .. } => "search",
                        _ => "other-item",
                    },
                    Event::ItemStarted(_) => "started",
                    Event::ThreadStarted(_) => "thread",
                    Event::TurnCompleted(_) => "turn-completed",
                    Event::Error(_) => "error",
                    _ => "other",
                }
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "collab",
                "activity",
                "thread",
                "message",
                "turn-completed",
                "error",
                "started",
                "mcp",
                "dynamic",
                "file",
                "search"
            ]
        );
    }
}
