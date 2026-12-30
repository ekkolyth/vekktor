use crate::{
    ProviderEvent, TaskUpdate,
    limits::cap_task_text,
    messages::TRACKING_ENDED_NOTE,
    snapshot::{Snapshot, ToolSnap, diff},
};
use claude_agent_sdk::message::{
    AssistantBlock, AssistantMessage, BackgroundTasks, Message, ResultMessage, SystemMessage,
    TaskNotification, TaskProgress, TaskStarted, TaskUpdated, ToolResultContent, UserBlock,
    UserContent, UserMessageFrame,
};
use jiff::Timestamp;
use protocol::TaskStatus;
use std::collections::{HashMap, HashSet};

// the CLI adds " for tool use]" when Stop lands during a tool call, and just "]" otherwise
const INTERRUPT_NOTE: &str = "[Request interrupted by user";

/// A run id per task id; `None` until the first frame that names a run.
type RunMap = HashMap<String, Option<String>>;

#[derive(Clone)]
struct ToolRecord {
    tool_id: String,
    name: String,
    background: bool,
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

    fn snapshot(&self, task: Option<&str>) -> ToolSnap {
        ToolSnap {
            tool_id: self.tool_id.clone(),
            name: self.name.clone(),
            preview: self.preview.clone(),
            task: task.map(str::to_owned),
            complete: self.complete,
            output: self.output.clone(),
        }
    }
}

struct TaskRecord {
    exit_code: Option<i32>,
    kind: protocol::TaskKind,
    task_id: String,
    tool_id: Option<String>,
    parent_task_id: Option<String>,
    subagent_type: Option<String>,
    description: String,
    status: TaskStatus,
    background: bool,
    last_tool: Option<String>,
    summary: Option<String>,
    tool_uses: Option<i64>,
    tokens: Option<i64>,
    started_at: Timestamp,
    completed_at: Option<Timestamp>,
    events: Vec<ToolRecord>,
}

fn task_kind(name: Option<&str>) -> Option<protocol::TaskKind> {
    match name {
        Some("local_agent") => Some(protocol::TaskKind::Subagent),
        Some("local_bash" | "bash") => Some(protocol::TaskKind::Command),
        Some("local_monitor" | "monitor") => Some(protocol::TaskKind::Monitor),
        _ => None,
    }
}

impl TaskRecord {
    fn new(task_id: &str, description: &str, started_at: Timestamp) -> Self {
        Self {
            exit_code: None,
            kind: protocol::TaskKind::Subagent,
            task_id: task_id.to_owned(),
            tool_id: None,
            parent_task_id: None,
            subagent_type: None,
            description: cap_task_text(description),
            status: TaskStatus::Running,
            background: false,
            last_tool: None,
            summary: None,
            tool_uses: None,
            tokens: None,
            started_at,
            completed_at: None,
            events: Vec::new(),
        }
    }
}

enum TurnEnd {
    Completed,
    Interrupted,
    Failed {
        error: String,
        /// `Some` when the CLI reported a usage limit; the inner value is when it resets
        usage_limit: Option<Option<Timestamp>>,
    },
}

/// Turns the frames of one Claude turn into `ProviderEvent`s. A turn ends at the first end event;
/// frames after it are ignored.
pub struct ClaudeNormalizer {
    child_transcript: bool,
    content: String,
    thinking: String,
    session: Option<String>,
    context_used: Option<u64>,
    last_model: Option<String>,
    turn_end: Option<TurnEnd>,
    interrupted: bool,
    limited: bool,
    rejected: bool,
    limit_resets_at: Option<i64>,
    terminal_follow_up: RunMap,
    awaiting_follow_up: Option<RunMap>,
    background: RunMap,
    excluded: RunMap,
    foreground: HashSet<String>,
    progress_tool_at: HashMap<String, Timestamp>,
    events: Vec<ToolRecord>,
    tasks: Vec<TaskRecord>,
    runs: HashMap<String, String>,
    tool_tasks: HashMap<String, String>,
    children: HashMap<String, ClaudeNormalizer>,
    previous: Snapshot,
}

impl Default for ClaudeNormalizer {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeNormalizer {
    pub fn new() -> Self {
        Self::with_transcript(false)
    }

    /// Follows the frames of one subagent; its tool calls and text go to its task.
    fn with_transcript(child_transcript: bool) -> Self {
        Self {
            child_transcript,
            content: String::new(),
            thinking: String::new(),
            session: None,
            context_used: None,
            last_model: None,
            turn_end: None,
            interrupted: false,
            limited: false,
            rejected: false,
            limit_resets_at: None,
            terminal_follow_up: HashMap::new(),
            awaiting_follow_up: None,
            background: HashMap::new(),
            excluded: HashMap::new(),
            foreground: HashSet::new(),
            progress_tool_at: HashMap::new(),
            events: Vec::new(),
            tasks: Vec::new(),
            runs: HashMap::new(),
            tool_tasks: HashMap::new(),
            children: HashMap::new(),
            previous: Snapshot::default(),
        }
    }

    /// The events this frame adds, ending with the turn's end event when the frame ends the turn.
    pub fn apply(&mut self, message: &Message, now: Timestamp) -> Vec<ProviderEvent> {
        if self.turn_end.is_some() {
            return Vec::new();
        }
        self.apply_message(message, now);
        let mut events = self.advance();
        match message {
            Message::Assistant(frame) if frame.parent_tool_use_id.is_none() => {
                if let Some(u) = &frame.message.usage {
                    self.context_used = claude_input(u).and_then(|n| {
                        n.checked_add(u["output_tokens"].as_u64().unwrap_or_default())
                    });
                    self.last_model = frame.message.model.clone();
                }
            }
            Message::System(SystemMessage::CompactBoundary { compact_metadata }) => {
                let before = compact_metadata
                    .as_ref()
                    .and_then(|v| v["pre_tokens"].as_u64())
                    .or(self.context_used.take());
                events.push(ProviderEvent::Compacted(protocol::Compaction {
                    before,
                    after: compact_metadata
                        .as_ref()
                        .and_then(|v| v["post_tokens"].as_u64()),
                }));
            }
            Message::Result(frame) if frame.usage.is_some() => {
                if let Some(u) = &frame.usage {
                    let model = frame
                        .model_usage
                        .as_ref()
                        .and_then(|m| m.as_object())
                        .and_then(|models| {
                            self.last_model
                                .as_ref()
                                .and_then(|key| models.get(key))
                                .or_else(|| {
                                    if models.len() == 1 {
                                        models.values().next()
                                    } else {
                                        None
                                    }
                                })
                        });
                    events.push(ProviderEvent::Usage(protocol::TurnUsage {
                        input: claude_input(u),
                        cached: u["cache_read_input_tokens"].as_u64(),
                        output: u["output_tokens"].as_u64(),
                        reasoning: u["output_tokens_details"]["thinking_tokens"].as_u64(),
                        context_used: self.context_used,
                        context_limit: model.and_then(|v| v["contextWindow"].as_u64()),
                    }));
                }
            }
            Message::System(SystemMessage::TaskProgress(progress)) => {
                if let (Some(id), Some(text)) = (&progress.tool_use_id, &progress.summary) {
                    events.push(ProviderEvent::ToolOutput {
                        tool_id: id.clone(),
                        output: text.clone(),
                    });
                }
            }
            Message::User(frame) => {
                if let (Some(result), UserContent::Blocks(blocks)) =
                    (&frame.tool_use_result, &frame.message.content)
                {
                    let exit_code = result["exitCode"]
                        .as_i64()
                        .or_else(|| result["exit_code"].as_i64())
                        .and_then(|n| i32::try_from(n).ok());
                    let diff = edit_diff(result);
                    if (exit_code.is_some() || diff.is_some())
                        && let Some(UserBlock::ToolResult { tool_use_id, .. }) = blocks
                            .iter()
                            .find(|b| matches!(b, UserBlock::ToolResult { .. }))
                    {
                        events.push(ProviderEvent::ToolResultDetails {
                            tool_id: tool_use_id.clone(),
                            exit_code,
                            diff,
                        });
                    }
                }
            }
            _ => {}
        }
        match &self.turn_end {
            Some(TurnEnd::Completed) => events.push(ProviderEvent::Completed),
            Some(TurnEnd::Interrupted) => events.push(ProviderEvent::Interrupted),
            Some(TurnEnd::Failed { error, usage_limit }) => {
                if let Some(resets_at) = usage_limit {
                    events.push(ProviderEvent::UsageLimit {
                        resets_at: *resets_at,
                    });
                }
                events.push(ProviderEvent::Failed(error.clone()));
            }
            None => {}
        }
        events
    }

    /// Stops the tasks still running when the turn ends, and returns the task updates that causes.
    /// `end` is the turn's end event; it decides the status the tasks stop with.
    pub fn terminate(&mut self, end: &ProviderEvent, now: Timestamp) -> Vec<ProviderEvent> {
        self.awaiting_follow_up = None;
        self.terminal_follow_up.clear();
        self.children.clear();
        let status = if matches!(end, ProviderEvent::Failed(_)) {
            TaskStatus::Failed
        } else {
            TaskStatus::Stopped
        };
        for task in &mut self.tasks {
            if task.status != TaskStatus::Running {
                continue;
            }
            if matches!(end, ProviderEvent::Completed) {
                let summary = match &task.summary {
                    Some(summary) => format!("{TRACKING_ENDED_NOTE}\n\n{summary}"),
                    None => TRACKING_ENDED_NOTE.to_owned(),
                };
                task.summary = Some(cap_task_text(&summary));
            }
            task.status = status;
            task.completed_at = Some(now);
        }
        self.advance()
    }

    pub fn has_tasks(&self) -> bool {
        self.active() || self.awaiting_follow_up.is_some() || !self.terminal_follow_up.is_empty()
    }

    fn advance(&mut self) -> Vec<ProviderEvent> {
        let next = self.snapshot();
        let events = diff(&self.previous, &next);
        self.previous = next;
        events
    }

    fn snapshot(&self) -> Snapshot {
        let mut tools: Vec<ToolSnap> = self
            .events
            .iter()
            .map(|event| event.snapshot(None))
            .collect();
        let mut tasks = Vec::new();
        for task in &self.tasks {
            tools.extend(
                task.events
                    .iter()
                    .map(|event| event.snapshot(Some(&task.task_id))),
            );
            tasks.push(self.task_update(task));
        }
        Snapshot {
            session: self.session.clone(),
            content: self.content.clone(),
            thinking: self.thinking.clone(),
            tools,
            tasks,
            waiting: (self.awaiting_follow_up.is_some() && self.active())
                || self.foreground_blocked(),
        }
    }

    fn task_update(&self, task: &TaskRecord) -> TaskUpdate {
        // a subagent tool call newer than the last progress label becomes the label
        let mut last_tool = task.last_tool.clone();
        let mut label_at = self.progress_tool_at.get(&task.task_id).copied();
        for event in task.events.iter().rev() {
            let at = event.activity_at();
            if label_at.is_none_or(|label| at > label) {
                last_tool = Some(event.name.clone());
                label_at = Some(at);
            }
        }
        TaskUpdate {
            exit_code: task.exit_code,
            kind: task.kind,
            process_id: None,
            native_task_id: task.task_id.clone(),
            tool_id: task.tool_id.clone(),
            parent_native_task_id: task.parent_task_id.clone(),
            subagent_type: task.subagent_type.clone(),
            description: task.description.clone(),
            status: task.status,
            background: task.background,
            last_tool,
            summary: task.summary.clone(),
            tool_uses: task.tool_uses,
            tokens: task.tokens,
            started_at: task.started_at,
            completed_at: task.completed_at,
        }
    }

    fn child_text(&self, text: &str) -> String {
        if self.child_transcript {
            cap_task_text(text)
        } else {
            text.to_owned()
        }
    }

    fn task_index(&self, task_id: &str) -> Option<usize> {
        self.tasks.iter().position(|task| task.task_id == task_id)
    }

    fn is_active(&self, task: &TaskRecord) -> bool {
        let excluded_run = self.excluded.get(&task.task_id);
        task.status == TaskStatus::Running
            && !excluded_run.is_some_and(|run| run.as_ref() == self.runs.get(&task.task_id))
    }

    pub(super) fn background_ids(&self) -> impl Iterator<Item = String> + '_ {
        self.tasks
            .iter()
            .filter(|t| t.background && self.is_active(t))
            .map(|t| t.task_id.clone())
    }

    fn active(&self) -> bool {
        self.tasks.iter().any(|task| self.is_active(task))
    }

    fn active_runs(&self) -> Vec<(String, Option<String>)> {
        self.tasks
            .iter()
            .filter(|task| self.is_active(task))
            .map(|task| (task.task_id.clone(), self.runs.get(&task.task_id).cloned()))
            .collect()
    }

    fn foreground_blocked(&self) -> bool {
        self.tasks.iter().any(|task| {
            self.is_active(task)
                && !task.background
                && task.parent_task_id.is_none()
                && self.foreground.contains(&task.task_id)
                && task.tool_id.as_ref().is_some_and(|tool_id| {
                    self.events
                        .iter()
                        .any(|event| &event.tool_id == tool_id && !event.complete)
                })
        })
    }

    fn set_run(&mut self, id: &str, run: &str) {
        if !self.runs.contains_key(id) {
            let memberships = [
                Some(&mut self.background),
                Some(&mut self.excluded),
                self.awaiting_follow_up.as_mut(),
                Some(&mut self.terminal_follow_up),
            ];
            for membership in memberships.into_iter().flatten() {
                if let Some(value) = membership.get_mut(id)
                    && value.is_none()
                {
                    *value = Some(run.to_owned());
                }
            }
        }
        self.runs.insert(id.to_owned(), run.to_owned());
    }

    fn register(&mut self, task: TaskRecord, run: Option<&str>) {
        let id = task.task_id.clone();
        let previous_run = self.runs.get(&id).cloned();
        if let (Some(previous), Some(run)) = (&previous_run, run)
            && run < previous.as_str()
        {
            return;
        }
        if let Some(run) = run {
            self.set_run(&id, run);
        }
        let previous_index = self.task_index(&id);
        let newer_run =
            matches!((&previous_run, run), (Some(previous), Some(run)) if run > previous.as_str());
        if let Some(index) = previous_index
            && !newer_run
        {
            let previous = &mut self.tasks[index];
            if let Some(tool_id) = task.tool_id {
                previous.tool_id = Some(tool_id.clone());
                self.tool_tasks.insert(tool_id, id);
            }
            if previous.status == TaskStatus::Running {
                if previous.tool_id.is_some() && task.kind != protocol::TaskKind::Subagent {
                    previous.kind = task.kind;
                    previous.description = task.description;
                }
                previous.background |= task.background;
                if previous.parent_task_id.is_none() {
                    previous.parent_task_id = task.parent_task_id;
                }
                if previous.subagent_type.is_none() {
                    previous.subagent_type = task.subagent_type;
                }
            }
            return;
        }
        if let Some(index) = previous_index
            && self.tasks[index].status == TaskStatus::Running
            && let (Some(previous), Some(run)) = (&previous_run, run)
            && let Some(awaiting) = &mut self.awaiting_follow_up
            && awaiting
                .get(&id)
                .is_some_and(|value| value.as_deref() == Some(previous.as_str()))
        {
            awaiting.insert(id.clone(), Some(run.to_owned()));
        }
        self.children.remove(&id);
        if let Some(index) = previous_index
            && let Some(tool_id) = &self.tasks[index].tool_id
        {
            self.tool_tasks.remove(tool_id);
        }
        self.progress_tool_at.remove(&id);
        self.foreground.remove(&id);
        if let Some(tool_id) = &task.tool_id {
            self.tool_tasks.insert(tool_id.clone(), id);
        }
        match previous_index {
            Some(index) => self.tasks[index] = task,
            None => self.tasks.push(task),
        }
    }

    fn remember_terminal_follow_up(&mut self, index: usize) {
        if !self.is_active(&self.tasks[index]) {
            return;
        }
        let id = self.tasks[index].task_id.clone();
        let run = self.runs.get(&id).cloned();
        let awaiting_this_run = self
            .awaiting_follow_up
            .as_ref()
            .is_some_and(|awaiting| awaiting.get(&id) == Some(&run));
        if awaiting_this_run && let Some(awaiting) = &mut self.awaiting_follow_up {
            awaiting.remove(&id);
        }
        if self.tasks[index].background || awaiting_this_run {
            self.terminal_follow_up.insert(id, run);
        }
    }

    fn apply_message(&mut self, message: &Message, now: Timestamp) {
        let parent = match message {
            Message::Assistant(frame) => frame.parent_tool_use_id.as_deref(),
            Message::User(frame) => frame.parent_tool_use_id.as_deref(),
            _ => None,
        };
        if let Some(parent) = parent
            && !self.child_transcript
        {
            self.apply_child(message, parent, now);
            return;
        }
        let session = match message {
            Message::System(SystemMessage::Init(init)) => Some(&init.session_id),
            Message::Assistant(frame) => frame.session_id.as_ref(),
            Message::User(frame) => frame.session_id.as_ref(),
            Message::Result(frame) => frame.session_id.as_ref(),
            Message::StreamEvent(frame) => frame.session_id.as_ref(),
            Message::RateLimitEvent(frame) => frame.session_id.as_ref(),
            Message::System(_) => None,
        };
        if let Some(session) = session {
            self.session = Some(session.clone());
        }
        match message {
            Message::System(system) => self.apply_system(system, now),
            Message::RateLimitEvent(frame) => {
                // the turn can carry on past this, so it only marks the limit once the CLI's
                // rate_limit error ends the turn
                let info = &frame.rate_limit_info;
                if info.status == "rejected" {
                    self.rejected = true;
                    self.limit_resets_at = info.resets_at.or(self.limit_resets_at);
                }
            }
            Message::Assistant(frame) => self.apply_assistant(frame, now),
            Message::User(frame) => self.apply_user(frame, now),
            Message::Result(frame) => self.apply_result(frame),
            Message::StreamEvent(_) => {}
        }
    }

    fn apply_assistant(&mut self, frame: &AssistantMessage, now: Timestamp) {
        let limit_info = frame
            .api_error_params
            .as_ref()
            .and_then(|params| params.rate_limit_info.as_ref());
        // without limit info a rate_limit error is plain throttling
        if frame.error.as_deref() == Some("rate_limit") && (self.rejected || limit_info.is_some()) {
            self.limited = true;
            self.limit_resets_at = limit_info
                .and_then(|info| info.resets_at)
                .or(self.limit_resets_at);
        }
        // a reply past the rejection means it no longer blocks the turn
        if frame.error.is_none() {
            self.rejected = false;
        }
        self.terminal_follow_up.clear();
        self.awaiting_follow_up = None;
        let at = frame_time(frame.timestamp.as_deref(), now);
        let mut text: Option<String> = None;
        for block in &frame.message.content {
            match block {
                AssistantBlock::Text { text: block_text } => {
                    text.get_or_insert_default()
                        .push_str(&self.child_text(block_text));
                }
                AssistantBlock::Thinking { thinking, .. } if !self.child_transcript => {
                    self.thinking.push_str(thinking);
                }
                AssistantBlock::ToolUse { id, name, input }
                    if !self.events.iter().any(|event| &event.tool_id == id) =>
                {
                    let preview = ["command", "file_path"]
                        .iter()
                        .find_map(|key| input.get(key)?.as_str());
                    self.events.push(ToolRecord {
                        tool_id: id.clone(),
                        name: self.child_text(name),
                        background: input["run_in_background"] == true || name == "Monitor",
                        preview: preview.map(|preview| self.child_text(preview)),
                        output: None,
                        complete: false,
                        started_at: at,
                        completed_at: None,
                    });
                }
                _ => {}
            }
        }
        if let Some(text) = text {
            self.content = self.child_text(&text);
        }
    }

    fn apply_user(&mut self, frame: &UserMessageFrame, now: Timestamp) {
        let at = frame_time(frame.timestamp.as_deref(), now);
        let blocks = match &frame.message.content {
            UserContent::Text(text) => {
                self.interrupted |= text.starts_with(INTERRUPT_NOTE);
                return;
            }
            UserContent::Blocks(blocks) => blocks,
        };
        for block in blocks {
            match block {
                UserBlock::Text { text } => self.interrupted |= text.starts_with(INTERRUPT_NOTE),
                UserBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => {
                    if let Some(event) = self
                        .events
                        .iter_mut()
                        .find(|event| &event.tool_id == tool_use_id)
                    {
                        event.complete = true;
                        event.output = Some(result_text(content));
                        event.completed_at = Some(at);
                    }
                }
                UserBlock::Other => {}
            }
        }
    }

    fn apply_result(&mut self, frame: &ResultMessage) {
        if frame.subtype == "success" && !frame.is_error {
            if self.content.is_empty() {
                self.content = frame.result.clone().unwrap_or_default();
            }
            if self.active() || !self.terminal_follow_up.is_empty() {
                let active = self.active_runs();
                let awaiting = self.awaiting_follow_up.get_or_insert_default();
                for (id, run) in active {
                    awaiting.entry(id).or_insert(run);
                }
            } else if self.awaiting_follow_up.is_none() {
                self.turn_end = Some(TurnEnd::Completed);
            }
        } else if self.interrupted {
            self.turn_end = Some(TurnEnd::Interrupted);
        } else {
            let error = if frame.subtype == "success" {
                frame.result.clone().unwrap_or_default()
            } else {
                frame.errors.clone().unwrap_or_default().join("\n")
            };
            let usage_limit = self.limited.then(|| {
                self.limit_resets_at
                    .and_then(|seconds| Timestamp::from_second(seconds).ok())
            });
            self.turn_end = Some(TurnEnd::Failed { error, usage_limit });
        }
    }

    fn apply_child(&mut self, message: &Message, parent_tool: &str, now: Timestamp) {
        let Some(task_id) = self.tool_tasks.get(parent_tool).cloned() else {
            return;
        };
        let Some(index) = self.task_index(&task_id) else {
            return;
        };
        if self.tasks[index].status != TaskStatus::Running {
            return;
        }
        let child = self
            .children
            .entry(task_id)
            .or_insert_with(|| ClaudeNormalizer::with_transcript(true));
        child.apply_message(message, now);
        let events = child.events.clone();
        let content = child.content.clone();
        let task = &mut self.tasks[index];
        task.events = events;
        if !content.is_empty() {
            task.summary = Some(cap_task_text(&content));
        }
    }

    fn apply_system(&mut self, system: &SystemMessage, now: Timestamp) {
        match system {
            SystemMessage::BackgroundTasksChanged(changed) => {
                self.apply_background_tasks(changed, now);
            }
            SystemMessage::TaskStarted(frame) => self.apply_task_started(frame, now),
            SystemMessage::TaskNotification(frame) => self.apply_task_notification(frame, now),
            SystemMessage::TaskProgress(frame) => self.apply_task_progress(frame, now),
            SystemMessage::TaskUpdated(frame) => self.apply_task_updated(frame, now),
            SystemMessage::Init(_)
            | SystemMessage::CompactBoundary { .. }
            | SystemMessage::Other => {}
        }
    }

    fn apply_background_tasks(&mut self, changed: &BackgroundTasks, now: Timestamp) {
        let mut next: RunMap = HashMap::new();
        let mut ambient: RunMap = HashMap::new();
        for task in &changed.tasks {
            let Some(kind) = task_kind(task.task_type.as_deref()) else {
                continue;
            };
            let id = &task.task_id;
            let prior = self.runs.get(id).cloned();
            if let (Some(prior), Some(run)) = (&prior, &task.run_id)
                && run < prior
            {
                if self.background.contains_key(id) {
                    next.insert(id.clone(), Some(prior.clone()));
                }
                continue;
            }
            if task.ambient == Some(true) {
                if prior.is_none()
                    && let Some(run) = &task.run_id
                    && self.task_index(id).is_some()
                {
                    self.set_run(id, run);
                }
                let run = task.run_id.clone().or(prior);
                ambient.insert(id.clone(), run.clone());
                self.excluded.insert(id.clone(), run);
                continue;
            }
            next.insert(id.clone(), task.run_id.clone().or(prior));
            self.excluded.remove(id);
            let mut record = TaskRecord::new(id, &task.description, now);
            record.subagent_type = task.subagent_type.as_deref().map(cap_task_text);
            record.parent_task_id = task.parent_task_id.clone();
            record.kind = kind;
            record.background = true;
            self.register(record, task.run_id.as_deref());
        }
        self.background = next;
        if self.awaiting_follow_up.is_none() {
            return;
        }
        for (id, run) in &ambient {
            let running = self
                .task_index(id)
                .is_some_and(|index| self.tasks[index].status == TaskStatus::Running);
            if let Some(awaiting) = &mut self.awaiting_follow_up
                && running
                && awaiting.get(id) == Some(run)
            {
                awaiting.remove(id);
            }
        }
        let active = self.active_runs();
        if let Some(awaiting) = &mut self.awaiting_follow_up {
            for (id, run) in active {
                awaiting.entry(id).or_insert(run);
            }
            if awaiting.is_empty() && self.terminal_follow_up.is_empty() {
                self.awaiting_follow_up = None;
                self.turn_end = Some(TurnEnd::Completed);
            }
        }
    }

    fn apply_task_started(&mut self, frame: &TaskStarted, now: Timestamp) {
        let tool = self
            .events
            .iter()
            .find(|t| Some(&t.tool_id) == frame.tool_use_id.as_ref());
        let background = frame.is_backgrounded.unwrap_or_else(|| {
            self.background.contains_key(&frame.task_id) || tool.is_some_and(|t| t.background)
        });
        let kind = if tool.is_some_and(|t| t.name == "Monitor") {
            Some(protocol::TaskKind::Monitor)
        } else {
            task_kind(frame.task_type.as_deref())
        };
        if frame.ambient == Some(true)
            || frame.skip_transcript == Some(true)
            || (kind.is_none() && frame.subagent_type.is_none())
            || (matches!(
                kind,
                Some(protocol::TaskKind::Command | protocol::TaskKind::Monitor)
            ) && !background)
        {
            return;
        }
        let id = &frame.task_id;
        let at = frame_time(frame.timestamp.as_deref(), now);
        let mut record = TaskRecord::new(id, frame.description.as_deref().unwrap_or_default(), at);
        record.kind = kind.unwrap_or_default();
        record.tool_id = frame.tool_use_id.clone();
        record.subagent_type = frame.subagent_type.as_deref().map(cap_task_text);
        record.parent_task_id = frame.parent_task_id.clone();
        record.background = background;
        if matches!(
            kind,
            Some(protocol::TaskKind::Monitor | protocol::TaskKind::Command)
        ) && let Some(command) = tool.and_then(|t| t.preview.as_ref())
        {
            record.description = cap_task_text(command);
        }
        self.register(record, frame.run_id.as_deref());
        let current = self.runs.get(id).map(String::as_str);
        if frame.is_backgrounded == Some(false)
            && (frame.run_id.is_none() || current == frame.run_id.as_deref())
        {
            self.foreground.insert(id.clone());
        }
    }

    /// The task a frame addresses, when the frame is not from an older run of it. Records the
    /// frame's run as the task's current one.
    fn addressed_task(&mut self, id: &str, run: Option<&str>) -> Option<usize> {
        let index = self.task_index(id)?;
        let current = self.runs.get(id).map(String::as_str);
        if let (Some(run), Some(current)) = (run, current)
            && run != current
        {
            return None;
        }
        if let Some(run) = run {
            self.set_run(id, run);
        }
        Some(index)
    }

    fn apply_task_notification(&mut self, frame: &TaskNotification, now: Timestamp) {
        let Some(index) = self.addressed_task(&frame.task_id, frame.run_id.as_deref()) else {
            return;
        };
        let status = match frame.status.as_str() {
            "completed" => TaskStatus::Completed,
            "failed" => TaskStatus::Failed,
            _ => TaskStatus::Stopped,
        };
        if self.tasks[index].status != TaskStatus::Running && self.tasks[index].status != status {
            return;
        }
        self.remember_terminal_follow_up(index);
        self.children.remove(&frame.task_id);
        let at = frame_time(frame.timestamp.as_deref(), now);
        let task = &mut self.tasks[index];
        task.status = status;
        task.exit_code = frame
            .exit_code
            .or_else(|| {
                frame
                    .summary
                    .as_ref()?
                    .rsplit_once("(exit code ")?
                    .1
                    .strip_suffix(')')?
                    .parse()
                    .ok()
            })
            .or(task.exit_code);
        if let Some(output) = &frame.output {
            task.summary = Some(cap_task_text(output));
        }
        task.completed_at.get_or_insert(at);
        if let Some(summary) = &frame.summary {
            task.summary = Some(cap_task_text(summary));
        }
        if let Some(usage) = &frame.usage {
            task.tool_uses = Some(usage.tool_uses);
            task.tokens = Some(usage.total_tokens);
        }
    }

    fn apply_task_progress(&mut self, frame: &TaskProgress, now: Timestamp) {
        let Some(index) = self.addressed_task(&frame.task_id, frame.run_id.as_deref()) else {
            return;
        };
        if self.tasks[index].status != TaskStatus::Running {
            return;
        }
        let at = frame_time(frame.timestamp.as_deref(), now);
        let id = &frame.task_id;
        if let Some(last_tool) = &frame.last_tool_name
            && self.progress_tool_at.get(id).is_none_or(|seen| at >= *seen)
        {
            self.tasks[index].last_tool = Some(cap_task_text(last_tool));
            self.progress_tool_at.insert(id.clone(), at);
        }
        let task = &mut self.tasks[index];
        task.description = cap_task_text(&frame.description);
        if let Some(summary) = &frame.summary {
            task.summary = Some(cap_task_text(summary));
        }
        task.tool_uses = Some(frame.usage.tool_uses);
        task.tokens = Some(frame.usage.total_tokens);
        if let Some(tool_id) = &frame.tool_use_id {
            task.tool_id.get_or_insert_with(|| tool_id.clone());
            self.tool_tasks.insert(tool_id.clone(), id.clone());
        }
    }

    fn apply_task_updated(&mut self, frame: &TaskUpdated, now: Timestamp) {
        let Some(index) = self.addressed_task(&frame.task_id, frame.run_id.as_deref()) else {
            return;
        };
        if self.tasks[index].status != TaskStatus::Running {
            return;
        }
        let patch = &frame.patch;
        let ended = match patch.status.as_deref() {
            Some("completed") => Some(TaskStatus::Completed),
            Some("failed") => Some(TaskStatus::Failed),
            Some("killed") => Some(TaskStatus::Stopped),
            _ => None,
        };
        let task = &mut self.tasks[index];
        task.exit_code = patch.exit_code.or(task.exit_code);
        if let Some(output) = &patch.output {
            task.summary = Some(cap_task_text(output));
        }
        task.background = patch.is_backgrounded.unwrap_or(task.background);
        if let Some(description) = &patch.description {
            task.description = cap_task_text(description);
        }
        if ended.is_some() {
            self.remember_terminal_follow_up(index);
            self.children.remove(&frame.task_id);
        }
        let task = &mut self.tasks[index];
        if let Some(status) = ended {
            task.status = status;
            task.completed_at = Some(
                patch
                    .end_time
                    .and_then(|millis| Timestamp::from_millisecond(millis).ok())
                    .unwrap_or_else(|| frame_time(frame.timestamp.as_deref(), now)),
            );
            if let Some(error) = &patch.error {
                task.summary = Some(cap_task_text(error));
            }
        }
    }
}

fn frame_time(timestamp: Option<&str>, now: Timestamp) -> Timestamp {
    timestamp
        .and_then(|text| text.parse::<Timestamp>().ok())
        .unwrap_or(now)
}

fn claude_input(u: &serde_json::Value) -> Option<u64> {
    u["input_tokens"]
        .as_u64()?
        .checked_add(u["cache_read_input_tokens"].as_u64().unwrap_or_default())?
        .checked_add(
            u["cache_creation_input_tokens"]
                .as_u64()
                .unwrap_or_default(),
        )
}

fn edit_diff(result: &serde_json::Value) -> Option<String> {
    let path = result["filePath"].as_str()?;
    let mut lines = Vec::new();
    if result["type"] == "create" {
        let content = result["content"].as_str()?;
        lines.push(format!("@@ -0,0 +1,{} @@", content.lines().count()));
        lines.extend(content.lines().map(|l| format!("+{l}")));
    } else {
        for h in result["structuredPatch"].as_array()? {
            lines.push(format!(
                "@@ -{},{} +{},{} @@",
                h["oldStart"], h["oldLines"], h["newStart"], h["newLines"]
            ));
            lines.extend(
                h["lines"]
                    .as_array()?
                    .iter()
                    .filter_map(|line| line.as_str().map(str::to_owned)),
            );
        }
    }
    (!lines.is_empty()).then(|| format!("--- a/{path}\n+++ b/{path}\n{}", lines.join("\n")))
}

fn result_text(content: &ToolResultContent) -> String {
    match content {
        ToolResultContent::Text(text) => text.clone(),
        ToolResultContent::Items(items) => items
            .iter()
            .filter_map(|item| match item["type"].as_str()? {
                "text" => item["text"].as_str(),
                "tool_reference" => item["tool_name"].as_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}
