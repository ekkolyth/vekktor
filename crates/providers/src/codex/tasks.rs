use super::normalize::CodexNormalizer;
use crate::{
    ProviderEvent, TaskUpdate,
    limits::{cap_task_text, truncate_middle},
    messages::{CODEX_SUBAGENT_ATTACH_FAILED, CODEX_WAKE_PROMPT},
};
use codex_app_server::{
    generated::servernotification::{
        self as notification, CollabAgentStatus, CollabAgentTool, ServerNotification, ThreadItem,
    },
    view::{self, Event, Item},
};
use jiff::Timestamp;
use protocol::TaskStatus;
use serde_json::json;
use std::collections::HashSet;

const WAKE_ARRAY_BYTES: usize = 12 * 1024;
const WAKE_RESULT_BYTES: usize = 1024;

struct Child {
    task_id: String,
    tool_id: Option<String>,
    /// the thread that spawned it
    parent: String,
    /// `None` when the root thread spawned it
    parent_task_id: Option<String>,
    subagent_type: Option<String>,
    description: String,
    status: TaskStatus,
    last_tool: Option<String>,
    summary: Option<String>,
    started_at: Timestamp,
    completed_at: Option<Timestamp>,
    normalizer: Option<CodexNormalizer>,
    turn_id: Option<String>,
    old_turns: HashSet<String>,
    announced: Option<TaskUpdate>,
}

impl Child {
    fn update(&self) -> TaskUpdate {
        TaskUpdate {
            exit_code: None,
            kind: protocol::TaskKind::Subagent,
            process_id: None,
            native_task_id: self.task_id.clone(),
            tool_id: self.tool_id.clone(),
            parent_native_task_id: self.parent_task_id.clone(),
            subagent_type: self.subagent_type.clone(),
            description: self.description.clone(),
            status: self.status,
            background: true,
            last_tool: self.last_tool.clone(),
            summary: self.summary.clone(),
            tool_uses: None,
            tokens: None,
            started_at: self.started_at,
            completed_at: self.completed_at,
        }
    }
}

struct Wake {
    task_id: String,
    status: &'static str,
    result: String,
}

/// Follows the subagent threads a root Codex thread spawns, and the root's own wait calls.
#[derive(Default)]
pub struct CodexTasks {
    children: Vec<Child>,
    wakes: Vec<Wake>,
    waiting: HashSet<String>,
    subscriptions: Vec<String>,
    tool_events: Vec<ProviderEvent>,
}

impl CodexTasks {
    pub fn new() -> Self {
        Self::default()
    }

    /// The root's item frames: spawn, wait and activity calls that create or end subagents.
    pub fn collaboration(
        &mut self,
        root: &str,
        frame: &ServerNotification,
        parent_idle: bool,
        now: Timestamp,
    ) -> Vec<ProviderEvent> {
        let (item, thread_id, started) = match view::event(frame) {
            Event::ItemStarted(params) => (&params.item, &params.thread_id, true),
            Event::ItemCompleted(params) => (&params.item, &params.thread_id, false),
            _ => return Vec::new(),
        };
        self.collaborate(root, item, thread_id, started, parent_idle, now);
        self.flush()
    }

    /// A frame from a thread other than the root's. Frames of unknown threads change nothing.
    pub fn apply(
        &mut self,
        root: &str,
        frame: &ServerNotification,
        parent_idle: bool,
        hydrating: bool,
        now: Timestamp,
    ) -> Vec<ProviderEvent> {
        self.apply_frame(root, frame, parent_idle, hydrating, now);
        self.flush()
    }

    /// Replays a subagent thread's saved last turn through the same path as live frames.
    pub fn hydrate(
        &mut self,
        root: &str,
        thread: &notification::Thread,
        parent_idle: bool,
        now: Timestamp,
    ) -> Vec<ProviderEvent> {
        let Some(index) = self.index_of(&thread.id) else {
            return Vec::new();
        };
        let Some(turn) = thread.turns.last() else {
            return Vec::new();
        };
        let child = &self.children[index];
        let in_progress = matches!(turn.status, notification::TurnStatus::InProgress);
        if child.status != TaskStatus::Running
            || child
                .turn_id
                .as_ref()
                .is_some_and(|known| *known != turn.id || in_progress)
        {
            return Vec::new();
        }
        let thread_id = thread.id.as_str();
        let mut valid = true;
        if child.turn_id.is_none() {
            let started =
                json!({"method": "turn/started", "params": {"threadId": thread_id, "turn": turn}});
            valid &= self.apply_json(root, started, parent_idle, false, now);
        }
        let live_assistant_id = self.children[index]
            .normalizer
            .as_ref()
            .and_then(CodexNormalizer::completed_live_assistant_id)
            .map(str::to_owned);
        let mut after_live_assistant = live_assistant_id.is_none();
        for item in &turn.items {
            match view::item(item) {
                Item::CollabAgentToolCall { .. } | Item::SubAgentActivity { .. } => continue,
                // the live message anchors where newer snapshot text begins
                Item::AgentMessage { id, .. } => {
                    if live_assistant_id.as_deref() == Some(id) {
                        after_live_assistant = true;
                        continue;
                    }
                    if !after_live_assistant {
                        continue;
                    }
                }
                _ => {}
            }
            let item_json = serde_json::to_value(item).unwrap_or_default();
            let frame = if item_json["status"] == "inProgress" {
                json!({"method": "item/started", "params": {"threadId": thread_id, "turnId": turn.id, "item": item_json, "startedAtMs": 0}})
            } else {
                json!({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn.id, "item": item_json, "completedAtMs": 0}})
            };
            valid &= self.apply_json(root, frame, parent_idle, true, now);
        }
        if !in_progress {
            let completed = json!({"method": "turn/completed", "params": {"threadId": thread_id, "turn": turn}});
            valid &= self.apply_json(root, completed, parent_idle, false, now);
        }
        if !valid {
            self.complete(
                root,
                index,
                TaskStatus::Failed,
                parent_idle,
                Some(CODEX_SUBAGENT_ATTACH_FAILED),
                now,
            );
        }
        self.flush()
    }

    pub fn subscription_failed(
        &mut self,
        root: &str,
        id: &str,
        parent_idle: bool,
        error: &str,
        now: Timestamp,
    ) -> Vec<ProviderEvent> {
        if let Some(index) = self.index_of(id)
            && self.children[index].status == TaskStatus::Running
        {
            self.complete(
                root,
                index,
                TaskStatus::Failed,
                parent_idle,
                Some(error),
                now,
            );
        }
        self.flush()
    }

    /// The subagent threads announced since the last call; the caller resumes each to read its turns.
    pub fn take_subscriptions(&mut self) -> Vec<String> {
        std::mem::take(&mut self.subscriptions)
    }

    /// The prompt that wakes the parent with the results of the subagents that finished while it
    /// was idle. Results that do not fit stay queued for the next call.
    pub fn take_wake(&mut self) -> Option<String> {
        if self.wakes.is_empty() {
            return None;
        }
        let entry_budget = WAKE_ARRAY_BYTES - 2;
        let mut remaining = entry_budget;
        let mut entries: Vec<String> = Vec::new();
        for wake in &self.wakes {
            let result = truncate_middle(&wake.result, WAKE_RESULT_BYTES).0;
            let entry = json!({"taskId": wake.task_id, "status": wake.status, "result": result})
                .to_string();
            let bytes = entry.len() + usize::from(!entries.is_empty());
            if bytes > remaining {
                break;
            }
            remaining -= bytes;
            entries.push(entry);
        }
        self.wakes.drain(..entries.len());
        Some(format!("{CODEX_WAKE_PROMPT}\n\n[{}]", entries.join(",")))
    }

    pub fn reset_waiting(&mut self) {
        self.waiting.clear();
    }

    /// The root is inside a wait call.
    pub fn waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    pub fn active(&self) -> bool {
        self.children
            .iter()
            .any(|child| child.status == TaskStatus::Running)
    }

    pub fn has_children(&self) -> bool {
        !self.children.is_empty()
    }

    /// Stops the subagents still running when the turn ends and returns the task updates that
    /// causes. A completed turn leaves them as they are.
    pub fn terminate(&mut self, end: &ProviderEvent, now: Timestamp) -> Vec<ProviderEvent> {
        self.waiting.clear();
        self.wakes.clear();
        for child in &mut self.children {
            child.normalizer = None;
        }
        let status = match end {
            ProviderEvent::Completed => return Vec::new(),
            ProviderEvent::Failed(_) => TaskStatus::Failed,
            _ => TaskStatus::Stopped,
        };
        for child in &mut self.children {
            if child.status == TaskStatus::Running {
                child.status = status;
                child.completed_at = Some(now);
            }
        }
        self.flush()
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        self.children.iter().position(|child| child.task_id == id)
    }

    fn flush(&mut self) -> Vec<ProviderEvent> {
        let mut events = Vec::new();
        for child in &mut self.children {
            let update = child.update();
            if child.announced.as_ref() != Some(&update) {
                events.push(ProviderEvent::TaskUpdated(update.clone()));
                child.announced = Some(update);
            }
        }
        events.append(&mut self.tool_events);
        events
    }

    fn ensure(
        &mut self,
        root: &str,
        parent: &str,
        id: &str,
        description: &str,
        tool_id: Option<&str>,
        now: Timestamp,
    ) -> Option<usize> {
        if id == root || id == parent || (parent != root && self.index_of(parent).is_none()) {
            return None;
        }
        if let Some(index) = self.index_of(id) {
            let child = &mut self.children[index];
            if child.parent != parent {
                return None;
            }
            if let Some(tool_id) = tool_id
                && child.tool_id.is_none()
            {
                child.tool_id = Some(tool_id.to_owned());
                child.description = cap_task_text(description);
            }
            return Some(index);
        }
        self.children.push(Child {
            task_id: id.to_owned(),
            tool_id: tool_id.map(str::to_owned),
            parent: parent.to_owned(),
            parent_task_id: (parent != root).then(|| parent.to_owned()),
            subagent_type: None,
            description: cap_task_text(description),
            status: TaskStatus::Running,
            last_tool: None,
            summary: None,
            started_at: now,
            completed_at: None,
            normalizer: None,
            turn_id: None,
            old_turns: HashSet::new(),
            announced: None,
        });
        self.subscriptions.push(id.to_owned());
        Some(self.children.len() - 1)
    }

    fn complete(
        &mut self,
        root: &str,
        index: usize,
        status: TaskStatus,
        parent_idle: bool,
        summary: Option<&str>,
        now: Timestamp,
    ) {
        let child = &mut self.children[index];
        if let Some(summary) = summary.filter(|summary| !summary.is_empty())
            && (child.status == TaskStatus::Running || child.status == status)
        {
            child.summary = Some(cap_task_text(summary));
        }
        if child.status != TaskStatus::Running || status == TaskStatus::Running {
            return;
        }
        child.status = status;
        child.normalizer = None;
        child.completed_at = Some(now);
        if child.parent == root
            && parent_idle
            && matches!(status, TaskStatus::Completed | TaskStatus::Failed)
        {
            self.wakes.push(Wake {
                task_id: child.task_id.clone(),
                status: if status == TaskStatus::Completed {
                    "completed"
                } else {
                    "failed"
                },
                result: child.summary.clone().unwrap_or_default(),
            });
        }
    }

    /// A subagent thread's `thread/started` names its parent; false when it is not one of ours.
    fn thread(&mut self, root: &str, thread: &notification::Thread, now: Timestamp) -> bool {
        let notification::SessionSource::SubAgent(notification::SubAgentSource::ThreadSpawn {
            parent_thread_id,
            agent_nickname,
            agent_path,
            agent_role,
            ..
        }) = &thread.source
        else {
            return false;
        };
        let description = agent_nickname
            .as_deref()
            .or(agent_path.as_ref().map(|path| path.0.as_str()))
            .unwrap_or("Subagent");
        let Some(index) = self.ensure(
            root,
            &parent_thread_id.0,
            &thread.id,
            description,
            None,
            now,
        ) else {
            return false;
        };
        let child = &mut self.children[index];
        if let Some(role) = agent_role
            && child.subagent_type.is_none()
        {
            child.subagent_type = Some(cap_task_text(role));
        }
        true
    }

    fn collaborate(
        &mut self,
        root: &str,
        item: &ThreadItem,
        thread_id: &str,
        started: bool,
        parent_idle: bool,
        now: Timestamp,
    ) {
        match view::item(item) {
            Item::CollabAgentToolCall {
                id,
                tool,
                sender_thread_id,
                receiver_thread_ids,
                agents_states,
                prompt,
                ..
            } if sender_thread_id == thread_id => {
                if *tool == CollabAgentTool::Wait && root == thread_id {
                    if started {
                        self.waiting.insert(id.to_owned());
                    } else {
                        self.waiting.remove(id);
                    }
                }
                for receiver in receiver_thread_ids {
                    let index = if *tool == CollabAgentTool::SpawnAgent {
                        let description = prompt.filter(|prompt| !prompt.is_empty());
                        self.ensure(
                            root,
                            thread_id,
                            receiver,
                            description.unwrap_or("Subagent"),
                            Some(id),
                            now,
                        )
                    } else {
                        self.index_of(receiver)
                    };
                    let Some(index) = index else { continue };
                    if self.children[index].parent != thread_id {
                        continue;
                    }
                    let Some(state) = agents_states.get(receiver) else {
                        continue;
                    };
                    let status = match state.status {
                        CollabAgentStatus::Errored | CollabAgentStatus::NotFound => {
                            TaskStatus::Failed
                        }
                        CollabAgentStatus::Interrupted | CollabAgentStatus::Shutdown => {
                            TaskStatus::Stopped
                        }
                        _ => continue,
                    };
                    self.complete(
                        root,
                        index,
                        status,
                        parent_idle,
                        state.message.as_deref(),
                        now,
                    );
                }
            }
            // the parent's activity can arrive before the subagent's own transcript does
            Item::SubAgentActivity {
                agent_thread_id,
                agent_path,
                kind: notification::SubAgentActivityKind::Started,
                ..
            } => {
                self.ensure(root, thread_id, agent_thread_id, agent_path, None, now);
            }
            _ => {}
        }
    }

    fn apply_json(
        &mut self,
        root: &str,
        frame: serde_json::Value,
        parent_idle: bool,
        hydrating: bool,
        now: Timestamp,
    ) -> bool {
        match serde_json::from_value::<ServerNotification>(frame) {
            Ok(frame) => {
                self.apply_frame(root, &frame, parent_idle, hydrating, now);
                true
            }
            Err(error) => {
                tracing::warn!(%error, "invalid hydrate frame");
                false
            }
        }
    }

    fn apply_frame(
        &mut self,
        root: &str,
        frame: &ServerNotification,
        parent_idle: bool,
        hydrating: bool,
        now: Timestamp,
    ) {
        if let Event::ThreadStarted(params) = view::event(frame) {
            self.thread(root, &params.thread, now);
            return;
        }
        let (Some(thread_id), Some(turn_id)) = (view::thread_id(frame), view::turn_id(frame))
        else {
            return;
        };
        let Some(index) = self.index_of(thread_id) else {
            return;
        };
        let starts_turn = matches!(view::event(frame), Event::TurnStarted(_));
        let child = &mut self.children[index];
        if child.old_turns.contains(turn_id) {
            return;
        }
        if child.turn_id.as_deref() != Some(turn_id) {
            // a finished or bound child only follows a new turn once the server starts one
            if (child.turn_id.is_some() || child.status != TaskStatus::Running) && !starts_turn {
                return;
            }
            if let Some(previous) = child.turn_id.take() {
                child.old_turns.insert(previous);
            }
            child.turn_id = Some(turn_id.to_owned());
            if child.status != TaskStatus::Running {
                child.status = TaskStatus::Running;
                child.completed_at = None;
                child.summary = None;
                child.last_tool = None;
                child.started_at = now;
            }
            child.normalizer = Some(CodexNormalizer::child());
        } else if child.status != TaskStatus::Running {
            return;
        }
        match view::event(frame) {
            Event::ItemStarted(params) => {
                self.collaborate(
                    root,
                    &params.item,
                    &params.thread_id,
                    true,
                    parent_idle,
                    now,
                );
            }
            Event::ItemCompleted(params) => {
                self.collaborate(
                    root,
                    &params.item,
                    &params.thread_id,
                    false,
                    parent_idle,
                    now,
                );
            }
            _ => {}
        }
        let child = &mut self.children[index];
        let Some(normalizer) = child.normalizer.as_mut() else {
            return;
        };
        let events = normalizer.apply(frame, hydrating, now);
        if !normalizer.content().is_empty() {
            child.summary = Some(cap_task_text(normalizer.content()));
        }
        child.last_tool = normalizer.last_tool().map(str::to_owned);
        let task_id = child.task_id.clone();
        let end = events.last().and_then(|event| match event {
            ProviderEvent::Completed => Some((TaskStatus::Completed, None)),
            ProviderEvent::Interrupted => Some((TaskStatus::Stopped, None)),
            ProviderEvent::Failed(error) => Some((TaskStatus::Failed, Some(error.clone()))),
            _ => None,
        });
        for event in events {
            match event {
                ProviderEvent::ToolStarted(mut start) => {
                    start.task_native_id = Some(task_id.clone());
                    self.tool_events.push(ProviderEvent::ToolStarted(start));
                }
                completed @ (ProviderEvent::ToolCompleted { .. }
                | ProviderEvent::ToolResultDetails { .. }
                | ProviderEvent::ToolOutput { .. }) => self.tool_events.push(completed),
                _ => {}
            }
        }
        if let Some((status, error)) = end {
            self.complete(root, index, status, parent_idle, error.as_deref(), now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_frame_that_does_not_parse_is_reported() {
        let mut tasks = CodexTasks::new();
        let invalid = json!({"method": "turn/started", "params": {}});
        assert!(!tasks.apply_json("root", invalid, false, false, Timestamp::UNIX_EPOCH));
    }
}
