#![allow(dead_code)]

use providers::ProviderEvent;

pub fn describe(event: &ProviderEvent) -> String {
    let head = |s: &str| s.lines().next().unwrap_or("").to_string();
    match event {
        ProviderEvent::SessionId(id) => format!("session {id}"),
        ProviderEvent::Usage(u) => format!(
            "usage input={:?} output={:?} context={:?}",
            u.input, u.output, u.context_used
        ),
        ProviderEvent::Plan(t) => format!("plan {}B", t.len()),
        ProviderEvent::Text(t) => format!("text {}B {}", t.len(), head(t)),
        ProviderEvent::Thinking(t) => format!("thinking {}B", t.len()),
        ProviderEvent::ToolStarted(s) => format!(
            "tool_started {} {} {} task={:?}",
            s.tool_id,
            s.name,
            s.preview.as_deref().map_or("-".to_string(), head),
            s.task_native_id
        ),
        ProviderEvent::ToolResultDetails {
            tool_id,
            exit_code,
            diff,
        } => format!(
            "result {tool_id} exit={exit_code:?} diff={:?}",
            diff.as_deref().and_then(|s| s.lines().last())
        ),
        ProviderEvent::ToolCompleted { tool_id, output } => format!(
            "tool_completed {tool_id} {}B",
            output.as_deref().map_or(0, str::len)
        ),
        ProviderEvent::TaskUpdated(t) => format!(
            "task {} {:?} bg={} tool={:?} last={:?} uses={:?} tokens={:?} summary={:?}",
            t.native_task_id,
            t.status,
            t.background,
            t.tool_id,
            t.last_tool,
            t.tool_uses,
            t.tokens,
            t.summary
        ),
        ProviderEvent::UsageLimit { resets_at } => format!(
            "usage_limit {}",
            resets_at
                .map(|t| t.to_string())
                .unwrap_or_else(|| "-".into())
        ),
        ProviderEvent::WaitingOnTasks(w) => format!("waiting {w}"),
        ProviderEvent::Completed => "completed".into(),
        ProviderEvent::Interrupted => "interrupted".into(),
        ProviderEvent::Failed(e) => format!("failed {}B {}", e.len(), head(e)),
        other => format!("{other:?}"),
    }
}

/// Keeps the last of each run of consecutive `Text` events; the daemon coalesces writes the same way.
pub fn collapse_text(events: Vec<ProviderEvent>) -> Vec<ProviderEvent> {
    let mut collapsed: Vec<ProviderEvent> = Vec::new();
    for event in events {
        if matches!(event, ProviderEvent::Text(_))
            && matches!(collapsed.last(), Some(ProviderEvent::Text(_)))
        {
            collapsed.pop();
        }
        collapsed.push(event);
    }
    collapsed
}
