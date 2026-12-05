use crate::{ProviderEvent, TaskUpdate, ToolStart};

/// What a normalizer holds of one message so far; `diff` turns two of them into events.
#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub session: Option<String>,
    pub content: String,
    pub thinking: String,
    pub tools: Vec<ToolSnap>,
    pub tasks: Vec<TaskUpdate>,
    pub waiting: bool,
}

#[derive(Clone, PartialEq)]
pub(crate) struct ToolSnap {
    pub tool_id: String,
    pub name: String,
    pub preview: Option<String>,
    pub task: Option<String>,
    pub complete: bool,
    pub output: Option<String>,
}

/// Tasks come before tools so a tool that names its task finds it already announced.
pub(crate) fn diff(previous: &Snapshot, next: &Snapshot) -> Vec<ProviderEvent> {
    let mut events = Vec::new();
    if previous.session.is_none()
        && let Some(session) = &next.session
    {
        events.push(ProviderEvent::SessionId(session.clone()));
    }
    for task in &next.tasks {
        let before = previous
            .tasks
            .iter()
            .find(|old| old.native_task_id == task.native_task_id);
        if before != Some(task) {
            events.push(ProviderEvent::TaskUpdated(task.clone()));
        }
    }
    for tool in &next.tools {
        let before = previous
            .tools
            .iter()
            .find(|old| old.tool_id == tool.tool_id);
        if before.is_none() {
            events.push(ProviderEvent::ToolStarted(ToolStart {
                tool_id: tool.tool_id.clone(),
                name: tool.name.clone(),
                preview: tool.preview.clone(),
                task_native_id: tool.task.clone(),
            }));
        }
        if tool.complete && !before.is_some_and(|old| old.complete) {
            events.push(ProviderEvent::ToolCompleted {
                tool_id: tool.tool_id.clone(),
                output: tool.output.clone(),
            });
        }
    }
    if next.thinking != previous.thinking {
        events.push(ProviderEvent::Thinking(next.thinking.clone()));
    }
    if next.content != previous.content {
        events.push(ProviderEvent::Text(next.content.clone()));
    }
    if next.waiting != previous.waiting {
        events.push(ProviderEvent::WaitingOnTasks(next.waiting));
    }
    events
}
