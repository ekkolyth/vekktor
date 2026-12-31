//! Projects Claude's native task tools (`TaskCreate`, `TaskUpdate`) and sub-agent frames into
//! checklist changes for one root turn. A task is only projected once its tool result confirms it.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use claude_agent_sdk::message::{
    AssistantBlock, AssistantMessage, Message, SystemMessage, TaskStarted, ToolResultContent,
    UserBlock, UserContent, UserMessageFrame,
};
use protocol::checklist::{
    AgentKind, ChecklistAgentRunRecord, ChecklistChange, ChecklistProvider, ChecklistTaskRecord,
    ChecklistUpdate, NativeAgentBinding, NativeAgentKey, NativeAttemptBinding, NativeAttemptKey,
    NativeStatus, NativeTaskBinding, NativeTaskOperation, worker_run_id,
};
use protocol::{BlockedOn, ChecklistTaskStatus, ExecutionState};
use regex::Regex;
use serde_json::{Map, Value};

use super::projection::Projection;
use super::state::is_open_run;

type Run = ChecklistAgentRunRecord;

static TASK_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").expect("task ref pattern"));
static NATIVE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+$").expect("native id pattern"));
static CREATION_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)^Task #([0-9]+) created successfully: (.+)$").expect("creation pattern")
});
static UPDATE_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Updated task #([0-9]+) ([A-Za-z]+(?:, [A-Za-z]+)*)$").expect("update pattern")
});
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[\[vktr:assign=([A-Za-z0-9_-]{1,64})\]\]$").expect("assignment pattern")
});
static SELECT_TASK_TOOLS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^select:Task(?:Create|Update)(?:,Task(?:Create|Update))*$")
        .expect("select pattern")
});

const UPDATE_FIELDS: [&str; 8] = [
    "subject",
    "description",
    "activeForm",
    "status",
    "metadata",
    "addBlocks",
    "addBlockedBy",
    "owner",
];
const NO_SUCH_TOOL: &str = "<tool_use_error>Error: No such tool available: TaskCreate.";

/// A metadata field a tool call may leave out, clear with `null`, or set.
#[derive(Clone, Debug, PartialEq)]
enum Field<T> {
    Absent,
    Null,
    Set(T),
}

impl<T> Field<T> {
    fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum StatusOverride {
    Blocked,
    Cancelled,
}

#[derive(Clone, Debug)]
struct Metadata {
    task_ref: Option<String>,
    parent_task_ref: Field<String>,
    position: Option<u64>,
    status: Field<StatusOverride>,
    reason: Field<String>,
    blocked_on: Field<()>,
}

fn nonempty(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn task_ref(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| TASK_REF.is_match(text))
        .map(str::to_owned)
}

fn nullish<T>(
    map: &Map<String, Value>,
    key: &str,
    read: impl Fn(&Value) -> Option<T>,
) -> Option<Field<T>> {
    match map.get(key) {
        None => Some(Field::Absent),
        Some(Value::Null) => Some(Field::Null),
        Some(value) => read(value).map(Field::Set),
    }
}

fn parse_metadata(value: &Value) -> Option<Metadata> {
    let map = value.as_object()?;
    let position = match map.get("vktrPosition") {
        None => None,
        Some(value) => {
            let number = value.as_f64()?;
            if number < 0.0 || number.fract() != 0.0 {
                return None;
            }
            Some(number as u64)
        }
    };
    Some(Metadata {
        task_ref: match map.get("vktrTaskRef") {
            None => None,
            Some(value) => Some(task_ref(value)?),
        },
        parent_task_ref: nullish(map, "vktrParentTaskRef", task_ref)?,
        position,
        status: nullish(map, "vktrStatus", |value| match value.as_str()? {
            "blocked" => Some(StatusOverride::Blocked),
            "cancelled" => Some(StatusOverride::Cancelled),
            _ => None,
        })?,
        reason: nullish(map, "vktrReason", nonempty)?,
        blocked_on: nullish(map, "vktrBlockedOn", |value| {
            (value == "user_input").then_some(())
        })?,
    })
}

fn native_status(text: &str) -> Option<NativeStatus> {
    match text {
        "pending" => Some(NativeStatus::Pending),
        "in_progress" => Some(NativeStatus::InProgress),
        "completed" => Some(NativeStatus::Completed),
        "deleted" => Some(NativeStatus::Deleted),
        _ => None,
    }
}

fn assignment_ref(prompt: Option<&Value>) -> Option<String> {
    let first_line = prompt?
        .as_str()?
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(ASSIGNMENT.captures(first_line)?[1].to_owned())
}

struct Creation {
    id: String,
    subject: String,
    metadata: Metadata,
    task_ref: String,
}

fn read_creation(
    input: &Map<String, Value>,
    result: Option<&Value>,
    text: Option<&str>,
) -> Option<Creation> {
    let subject = nonempty(input.get("subject")?)?;
    let metadata = parse_metadata(input.get("metadata")?)?;
    let task_ref = metadata.task_ref.clone()?;
    let structured = result.and_then(|result| {
        let object = result.as_object()?;
        if object
            .get("success")
            .is_some_and(|success| success != &Value::Bool(true))
        {
            return None;
        }
        let task = object.get("task")?.as_object()?;
        let id = task
            .get("id")?
            .as_str()
            .filter(|id| NATIVE_ID.is_match(id))?;
        Some((id.to_owned(), nonempty(task.get("subject")?)?))
    });
    let (id, acknowledged_subject) = match structured {
        Some(pair) => pair,
        None => {
            let captures = CREATION_TEXT.captures(text?)?;
            (captures[1].to_owned(), captures[2].to_owned())
        }
    };
    (acknowledged_subject == subject).then_some(Creation {
        id,
        subject,
        metadata,
        task_ref,
    })
}

struct Update {
    id: String,
    subject: Option<String>,
    status: Option<NativeStatus>,
    metadata: Option<Metadata>,
}

fn read_update(
    input: &Map<String, Value>,
    result: Option<&Value>,
    text: Option<&str>,
) -> Option<Update> {
    struct Ack {
        task_id: String,
        fields: Vec<String>,
        status_change: Option<NativeStatus>,
    }
    let structured = result.and_then(|result| {
        let object = result.as_object()?;
        if object.get("success") != Some(&Value::Bool(true)) {
            return None;
        }
        let task_id = object
            .get("taskId")?
            .as_str()
            .filter(|id| NATIVE_ID.is_match(id))?;
        let fields = object
            .get("updatedFields")?
            .as_array()?
            .iter()
            .map(|field| field.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        let status_change = match object.get("statusChange") {
            None => None,
            Some(change) => Some(native_status(change.as_object()?.get("to")?.as_str()?)?),
        };
        Some(Ack {
            task_id: task_id.to_owned(),
            fields,
            status_change,
        })
    });
    let ack = match structured {
        Some(ack) => ack,
        None => {
            let captures = UPDATE_TEXT.captures(text?)?;
            Ack {
                task_id: captures[1].to_owned(),
                fields: captures[2].split(", ").map(str::to_owned).collect(),
                status_change: None,
            }
        }
    };
    if input.get("taskId").and_then(Value::as_str) != Some(ack.task_id.as_str())
        || ack.fields.is_empty()
    {
        return None;
    }
    let mut fields: Vec<String> = Vec::new();
    for field in &ack.fields {
        if fields.contains(field) {
            return None;
        }
        fields.push(field.clone());
    }
    let status_input = input.get("status").and_then(Value::as_str);
    if fields.iter().any(|field| field == "deleted") {
        if fields.len() != 1 || status_input != Some("deleted") {
            return None;
        }
        fields = vec!["status".to_owned()];
    } else if fields.iter().any(|field| field == "status") && status_input == Some("deleted") {
        return None;
    }
    if fields
        .iter()
        .any(|field| !UPDATE_FIELDS.contains(&field.as_str()) || !input.contains_key(field))
    {
        return None;
    }
    let present = |name: &str| {
        fields
            .iter()
            .any(|field| field == name)
            .then(|| &input[name])
    };
    let subject = match present("subject") {
        None => None,
        Some(value) => Some(nonempty(value)?),
    };
    let status = match present("status") {
        None => None,
        Some(value) => Some(native_status(value.as_str()?)?),
    };
    let metadata = match present("metadata") {
        None => None,
        Some(value) => Some(parse_metadata(value)?),
    };
    if ack
        .status_change
        .is_some_and(|change| Some(change) != status)
    {
        return None;
    }
    Some(Update {
        id: ack.task_id,
        subject,
        status,
        metadata,
    })
}

struct TaskState {
    status: ChecklistTaskStatus,
    status_explanation: Option<String>,
    blocked_on: Option<BlockedOn>,
}

fn effective_status(
    base: NativeStatus,
    metadata: Option<&Metadata>,
    previous: Option<&ChecklistTaskRecord>,
    status_changed: bool,
) -> Option<TaskState> {
    let no_status = Field::Absent;
    let no_reason = Field::Absent;
    let no_marker = Field::Absent;
    let (meta_status, meta_reason, meta_blocked_on) = match metadata {
        Some(metadata) => (&metadata.status, &metadata.reason, &metadata.blocked_on),
        None => (&no_status, &no_reason, &no_marker),
    };
    if base == NativeStatus::Deleted {
        if matches!(meta_blocked_on, Field::Set(())) {
            return None;
        }
        let kept = previous
            .filter(|previous| previous.status == ChecklistTaskStatus::Cancelled)
            .and_then(|previous| previous.status_explanation.clone())
            .filter(|text| !text.is_empty());
        return Some(TaskState {
            status: ChecklistTaskStatus::Cancelled,
            status_explanation: Some(kept.unwrap_or_else(|| "Deleted in Claude".to_owned())),
            blocked_on: None,
        });
    }
    let previous_override = previous.and_then(|previous| match previous.status {
        ChecklistTaskStatus::Blocked => Some(StatusOverride::Blocked),
        ChecklistTaskStatus::Cancelled => Some(StatusOverride::Cancelled),
        _ => None,
    });
    let status_override = match meta_status {
        Field::Absent => {
            if status_changed {
                None
            } else {
                previous_override
            }
        }
        Field::Null => None,
        Field::Set(value) => Some(*value),
    };
    let reason: Option<String> =
        if meta_reason.is_absent() && meta_status.is_absent() && !status_changed {
            previous.and_then(|previous| previous.status_explanation.clone())
        } else {
            match meta_reason {
                Field::Set(text) => Some(text.clone()),
                _ => None,
            }
        };
    if status_override.is_some() && reason.as_deref().is_none_or(str::is_empty) {
        return None;
    }
    let marker_set = matches!(meta_blocked_on, Field::Set(()));
    if marker_set && status_override != Some(StatusOverride::Blocked) {
        return None;
    }
    let preserve_marker = meta_blocked_on.is_absent()
        && !status_changed
        && previous.is_some_and(|previous| previous.blocked_on.is_some());
    if status_override == Some(StatusOverride::Blocked) && (marker_set || preserve_marker) {
        return Some(TaskState {
            status: ChecklistTaskStatus::Blocked,
            status_explanation: reason,
            blocked_on: Some(BlockedOn::UserInput),
        });
    }
    let status = match status_override {
        Some(StatusOverride::Blocked) => ChecklistTaskStatus::Blocked,
        Some(StatusOverride::Cancelled) => ChecklistTaskStatus::Cancelled,
        None => match base {
            NativeStatus::Pending | NativeStatus::Deleted => ChecklistTaskStatus::Pending,
            NativeStatus::InProgress => ChecklistTaskStatus::InProgress,
            NativeStatus::Completed => ChecklistTaskStatus::Completed,
        },
    };
    Some(TaskState {
        status,
        status_explanation: if status_override.is_some() {
            reason
        } else {
            None
        },
        blocked_on: None,
    })
}

#[derive(Clone)]
struct PendingTool {
    run_id: String,
    name: String,
    input: Map<String, Value>,
}

struct Launch {
    run_id: String,
    task_ref: Option<String>,
}

#[derive(Clone, Default)]
struct Snapshot {
    tasks: Vec<ChecklistTaskRecord>,
    bindings: Vec<NativeTaskBinding>,
}

/// The identifying fields of a message frame.
struct Origin<'a> {
    session_id: Option<&'a str>,
    agent_id: Option<&'a str>,
    parent_tool_use_id: Option<&'a str>,
}

fn non_blank(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|text| !text.is_empty())
}

fn json_key(parts: &[Value]) -> String {
    serde_json::to_string(parts).expect("key serializes")
}

pub struct ClaudeChecklist {
    projection: Projection,
    turn_id: Option<String>,
    session_id: Option<String>,
    root_ended: bool,
    pending: HashMap<String, PendingTool>,
    launches: HashMap<String, Launch>,
    native_runs: HashMap<String, HashSet<String>>,
    assignments: Vec<(String, String)>,
    staged: HashMap<String, Snapshot>,
    staged_receipts: HashMap<String, HashSet<String>>,
    diagnosed: HashSet<&'static str>,
}

impl ClaudeChecklist {
    pub fn new(projection: Projection) -> Self {
        Self {
            projection,
            turn_id: None,
            session_id: None,
            root_ended: true,
            pending: HashMap::new(),
            launches: HashMap::new(),
            native_runs: HashMap::new(),
            assignments: Vec::new(),
            staged: HashMap::new(),
            staged_receipts: HashMap::new(),
            diagnosed: HashSet::new(),
        }
    }

    pub fn state(&self) -> &protocol::checklist::ChecklistState {
        self.projection.state()
    }

    pub fn take_updates(&mut self) -> Vec<ChecklistUpdate> {
        self.projection.take_updates()
    }

    pub fn begin_root(&mut self, turn_id: &str) {
        if self.turn_id.is_some() {
            self.finish_root();
        }
        self.projection.claim_root(turn_id);
        self.turn_id = Some(turn_id.to_owned());
        self.root_ended = false;
        self.diagnosed.clear();
    }

    pub fn end_root(&mut self, turn_id: &str) {
        if self.turn_id.as_deref() == Some(turn_id) {
            self.finish_root();
            self.projection.finish_root(turn_id);
        }
    }

    pub fn interrupt(&mut self) {
        self.projection.interrupt();
        self.finish_root();
    }

    pub fn accept(&mut self, message: &Message) {
        if self.turn_id.is_none() {
            return;
        }
        match message {
            Message::System(SystemMessage::Init(init)) => self.attach_root(&init.session_id),
            Message::System(SystemMessage::TaskStarted(started)) => self.register_worker(started),
            Message::System(SystemMessage::TaskUpdated(updated)) => self.finish_worker(
                &updated.task_id,
                updated.run_id.as_deref(),
                updated.session_id.as_deref(),
                updated.patch.status.as_deref(),
            ),
            Message::System(SystemMessage::TaskNotification(notification)) => self.finish_worker(
                &notification.task_id,
                notification.run_id.as_deref(),
                notification.session_id.as_deref(),
                Some(&notification.status),
            ),
            // The root stays open after a result: the parent may follow up once its subagents
            // finish. `end_root` closes it with the runner turn.
            Message::Result(result) => {
                if self.session_id.is_none() || self.session_id == result.session_id {
                    if let Some(session) = &result.session_id {
                        self.attach_root(session);
                    }
                }
            }
            Message::Assistant(frame) => {
                let origin = Origin {
                    session_id: non_blank(&frame.session_id),
                    agent_id: non_blank(&frame.agent_id),
                    parent_tool_use_id: non_blank(&frame.parent_tool_use_id),
                };
                self.attach_from_root_frame(&origin);
                self.remember(frame, &origin);
            }
            Message::User(frame) => {
                let origin = Origin {
                    session_id: non_blank(&frame.session_id),
                    agent_id: non_blank(&frame.agent_id),
                    parent_tool_use_id: non_blank(&frame.parent_tool_use_id),
                };
                self.attach_from_root_frame(&origin);
                self.consume(frame, &origin);
            }
            _ => {}
        }
    }

    fn attach_from_root_frame(&mut self, origin: &Origin<'_>) {
        if let Some(session) = origin.session_id
            && !self.root_ended
            && origin.agent_id.is_none()
            && origin.parent_tool_use_id.is_none()
            && self
                .session_id
                .as_deref()
                .is_none_or(|current| current == session)
        {
            self.attach_root(session);
        }
    }

    fn reject(&mut self, kind: &'static str) {
        if self.diagnosed.insert(kind) {
            if kind == "capability" {
                tracing::warn!("failed to access Checklist tools");
            } else {
                tracing::warn!("ignored invalid Checklist task");
            }
        }
    }

    fn find_attempt(
        &self,
        agent_id: &str,
        native_run_id: &str,
        root_session_id: &str,
    ) -> Option<NativeAttemptBinding> {
        let wanted = NativeAttemptKey::Claude {
            root_session_id: root_session_id.to_owned(),
            agent_id: agent_id.to_owned(),
            native_run_id: native_run_id.to_owned(),
        };
        self.projection
            .state()
            .identity
            .attempts
            .iter()
            .find(|attempt| attempt.key.as_ref() == Some(&wanted))
            .cloned()
    }

    fn find_agent(
        &self,
        native_agent_id: &str,
        root_session_id: &str,
    ) -> Option<NativeAgentBinding> {
        self.projection
            .state()
            .identity
            .agents
            .iter()
            .find(|agent| {
                agent.key.provider == ChecklistProvider::Claude
                    && agent.key.root_session_id == root_session_id
                    && agent.key.native_agent_id == native_agent_id
            })
            .cloned()
    }

    fn get_run(&self, run_id: &str) -> Option<Run> {
        self.projection
            .state()
            .runs
            .iter()
            .find(|run| run.id == run_id)
            .cloned()
    }

    fn attempt_of(&self, run_id: &str) -> Option<NativeAttemptBinding> {
        self.projection
            .state()
            .identity
            .attempts
            .iter()
            .find(|attempt| attempt.run_id == run_id)
            .cloned()
    }

    fn attach_root(&mut self, root_session_id: &str) {
        let Some(turn_id) = self.turn_id.clone() else {
            return;
        };
        if self.root_ended || root_session_id.is_empty() || self.get_run(&turn_id).is_some() {
            return;
        }
        self.session_id = Some(root_session_id.to_owned());
        let state = self.projection.state();
        let agent_id = state
            .identity
            .agents
            .iter()
            .find(|agent| agent.kind == AgentKind::Root)
            .map(|agent| agent.agent_id.clone())
            .unwrap_or_else(|| json_key(&["claude".into(), root_session_id.into()]));
        let checklist_id = state
            .checklist
            .as_ref()
            .map(|checklist| checklist.id.clone())
            .or_else(|| state.runs.first().map(|run| run.checklist_id.clone()))
            .unwrap_or_else(|| self.projection.thread_id().to_owned());
        let change = ChecklistChange::AttachRoot {
            run: Run {
                id: turn_id.clone(),
                agent_id: agent_id.clone(),
                checklist_id,
                provider: ChecklistProvider::Claude,
                parent_agent_id: None,
                assigned_task_id: None,
                execution_state: ExecutionState::Running,
            },
            agent: NativeAgentBinding {
                key: NativeAgentKey {
                    provider: ChecklistProvider::Claude,
                    root_session_id: root_session_id.to_owned(),
                    native_agent_id: root_session_id.to_owned(),
                },
                agent_id,
                parent_agent_id: None,
                agent_path: None,
                kind: AgentKind::Root,
                forwarded_parent_tool_use_ids: Vec::new(),
            },
            attempt: NativeAttemptBinding {
                run_id: turn_id.clone(),
                key: Some(NativeAttemptKey::Claude {
                    root_session_id: root_session_id.to_owned(),
                    agent_id: root_session_id.to_owned(),
                    native_run_id: turn_id.clone(),
                }),
                writer_id: self.projection.writer_id().to_owned(),
                origin_turn_id: turn_id.clone(),
                launching_run_id: None,
                launch_id: None,
            },
        };
        self.projection.publish(&turn_id, change);
    }

    fn try_assign(&mut self, run_id: &str, task_id: &str) {
        let Some(run) = self.get_run(run_id) else {
            return;
        };
        let Some(launching) = self
            .attempt_of(run_id)
            .and_then(|attempt| attempt.launching_run_id)
        else {
            return;
        };
        let snapshot = self.staged.get(run_id).cloned().unwrap_or_default();
        let change = ChecklistChange::AssignWorker {
            run_id: run.id,
            task_id: task_id.to_owned(),
            initial_tasks: snapshot.tasks,
            bindings: snapshot.bindings,
        };
        if !self.projection.accepts(&launching, &change) {
            return;
        }
        self.projection.publish(&launching, change);
        if self
            .get_run(run_id)
            .is_some_and(|run| run.assigned_task_id.as_deref() == Some(task_id))
        {
            self.assignments.retain(|(worker, _)| worker != run_id);
            self.staged.remove(run_id);
        }
    }

    fn register_worker(&mut self, frame: &TaskStarted) {
        let (Some(session_id), Some(tool_use_id)) =
            (frame.session_id.as_deref(), non_blank(&frame.tool_use_id))
        else {
            return;
        };
        if frame
            .task_type
            .as_deref()
            .is_some_and(|kind| !kind.is_empty() && kind != "local_agent")
        {
            return;
        }
        let task_id = frame.task_id.as_str();
        let run_id_native = non_blank(&frame.run_id);
        let launch_key = json_key(&[session_id.into(), tool_use_id.into()]);
        let Some((parent_run_id, launch_ref)) = self
            .launches
            .get(&launch_key)
            .map(|launch| (launch.run_id.clone(), launch.task_ref.clone()))
        else {
            return;
        };
        let Some(parent) = self.get_run(&parent_run_id) else {
            return;
        };
        let Some(parent_attempt) = self.attempt_of(&parent.id) else {
            return;
        };
        if !is_open_run(&parent)
            || (self.root_ended && self.turn_id.as_deref() == Some(parent.id.as_str()))
        {
            return;
        }
        let existing = self.find_agent(task_id, session_id);
        let native_attempt =
            run_id_native.and_then(|native| self.find_attempt(task_id, native, session_id));
        let task_ref = assignment_ref(
            frame
                .prompt
                .as_ref()
                .map(|prompt| Value::String(prompt.clone()))
                .as_ref(),
        );
        let valid_grant = task_ref.filter(|task_ref| Some(task_ref) == launch_ref.as_ref());
        if let Some(native_attempt) = native_attempt {
            if native_attempt.launching_run_id.as_deref() == Some(parent.id.as_str())
                && native_attempt.launch_id.as_deref() == Some(tool_use_id)
                && let Some(grant) = valid_grant
            {
                self.try_assign(&native_attempt.run_id, &grant);
            }
            return;
        }
        let run_id = worker_run_id(self.projection.writer_id(), &parent.id, tool_use_id);
        let agent = NativeAgentBinding {
            key: NativeAgentKey {
                provider: ChecklistProvider::Claude,
                root_session_id: session_id.to_owned(),
                native_agent_id: task_id.to_owned(),
            },
            agent_id: existing.as_ref().map_or_else(
                || json_key(&["claude".into(), session_id.into(), task_id.into()]),
                |agent| agent.agent_id.clone(),
            ),
            parent_agent_id: Some(parent.agent_id.clone()),
            kind: AgentKind::Worker,
            agent_path: None,
            forwarded_parent_tool_use_ids: existing.as_ref().map_or_else(
                || vec![tool_use_id.to_owned()],
                |agent| agent.forwarded_parent_tool_use_ids.clone(),
            ),
        };
        let attempt_key = run_id_native.map(|native| NativeAttemptKey::Claude {
            root_session_id: session_id.to_owned(),
            agent_id: task_id.to_owned(),
            native_run_id: native.to_owned(),
        });
        let open_attempts: Vec<String> = self
            .projection
            .state()
            .runs
            .iter()
            .filter(|run| run.agent_id == agent.agent_id && is_open_run(run))
            .map(|run| run.id.clone())
            .collect();
        let agent_id = agent.agent_id.clone();
        match (self.get_run(&run_id), attempt_key) {
            (Some(_), Some(key)) => {
                self.projection.publish(
                    &parent.id,
                    ChecklistChange::BindWorkerAttempt {
                        run_id: run_id.clone(),
                        key,
                    },
                );
            }
            (_, key) => {
                self.projection.publish(
                    &parent.id,
                    ChecklistChange::RegisterWorker {
                        run: Run {
                            id: run_id.clone(),
                            agent_id: agent.agent_id.clone(),
                            checklist_id: parent.checklist_id.clone(),
                            provider: ChecklistProvider::Claude,
                            parent_agent_id: Some(parent.agent_id.clone()),
                            assigned_task_id: None,
                            execution_state: ExecutionState::Running,
                        },
                        agent,
                        attempt: NativeAttemptBinding {
                            run_id: run_id.clone(),
                            key,
                            writer_id: self.projection.writer_id().to_owned(),
                            origin_turn_id: parent_attempt.origin_turn_id,
                            launching_run_id: Some(parent.id.clone()),
                            launch_id: Some(tool_use_id.to_owned()),
                        },
                    },
                );
            }
        }
        if self
            .get_run(&run_id)
            .is_none_or(|run| run.agent_id != agent_id)
        {
            return;
        }
        for previous in open_attempts {
            if self
                .get_run(&previous)
                .is_some_and(|current| !is_open_run(&current))
            {
                self.clear_pending(&previous);
            }
        }
        if let Some(native) = run_id_native {
            if self
                .find_attempt(task_id, native, session_id)
                .is_none_or(|attempt| attempt.run_id != run_id)
            {
                return;
            }
            self.native_runs
                .entry(agent_id)
                .or_default()
                .insert(native.to_owned());
        }
        if let Some(grant) = valid_grant {
            self.assignments.retain(|(worker, _)| worker != &run_id);
            self.assignments.push((run_id.clone(), grant.clone()));
            self.try_assign(&run_id, &grant);
        }
    }

    fn resolve_run(&self, origin: &Origin<'_>) -> Option<Run> {
        if origin.agent_id.is_none() && origin.parent_tool_use_id.is_none() {
            let turn_id = self.turn_id.as_ref()?;
            if !self.root_ended && origin.session_id == self.session_id.as_deref() {
                return self.get_run(turn_id);
            }
            return None;
        }
        let (agent_id, session_id, parent) = (
            origin.agent_id?,
            origin.session_id?,
            origin.parent_tool_use_id?,
        );
        let agent = self.find_agent(agent_id, session_id)?;
        if !agent
            .forwarded_parent_tool_use_ids
            .iter()
            .any(|id| id == parent)
        {
            return None;
        }
        let active = self.native_runs.get(&agent.agent_id)?;
        if active.len() != 1 {
            return None;
        }
        let native_run_id = active.iter().next()?;
        let attempt = self.find_attempt(agent_id, native_run_id, session_id)?;
        (attempt.writer_id == self.projection.writer_id()).then(|| self.get_run(&attempt.run_id))?
    }

    fn publish_task(
        &mut self,
        run: &Run,
        task: ChecklistTaskRecord,
        binding: NativeTaskBinding,
        tool_use_id: &str,
    ) {
        if run.parent_agent_id.is_some() && run.assigned_task_id.is_none() {
            if self.root_ended {
                return;
            }
            let Some(parent) = self
                .attempt_of(&run.id)
                .and_then(|attempt| attempt.launching_run_id)
            else {
                return;
            };
            let previous = self.staged.get(&run.id).cloned().unwrap_or_default();
            let mut snapshot = Snapshot {
                tasks: previous
                    .tasks
                    .into_iter()
                    .filter(|item| item.id != task.id)
                    .collect(),
                bindings: previous
                    .bindings
                    .into_iter()
                    .filter(|item| item.task_id != task.id)
                    .collect(),
            };
            snapshot.tasks.push(task);
            snapshot.bindings.push(binding);
            let explicit = self
                .assignments
                .iter()
                .find(|(worker, _)| worker == &run.id)
                .map(|(_, task_id)| task_id.clone());
            let assignable = self.projection.state().tasks.iter().any(|target| {
                explicit
                    .as_ref()
                    .is_none_or(|explicit| &target.id == explicit)
                    && self.projection.accepts(
                        &parent,
                        &ChecklistChange::AssignWorker {
                            run_id: run.id.clone(),
                            task_id: target.id.clone(),
                            initial_tasks: snapshot.tasks.clone(),
                            bindings: snapshot.bindings.clone(),
                        },
                    )
            });
            if !assignable {
                return;
            }
            self.staged.insert(run.id.clone(), snapshot);
            self.staged_receipts
                .entry(run.id.clone())
                .or_default()
                .insert(tool_use_id.to_owned());
            if let Some(explicit) = explicit {
                self.try_assign(&run.id, &explicit);
            }
            return;
        }
        let change = ChecklistChange::Tasks {
            tasks: vec![task],
            bindings: vec![binding],
            native_operation: NativeTaskOperation::Claude {
                tool_use_id: tool_use_id.to_owned(),
            },
        };
        if !self.projection.accepts(&run.id, &change) {
            return self.reject("tasks");
        }
        self.projection.publish(&run.id, change);
        for (worker, task_id) in self.assignments.clone() {
            self.try_assign(&worker, &task_id);
        }
    }

    fn process_tool(
        &mut self,
        run: &Run,
        request: &PendingTool,
        block: &ToolResult<'_>,
        frame: &UserMessageFrame,
        single_result: bool,
    ) {
        let Some(session) = non_blank(&frame.session_id) else {
            return;
        };
        let text_content = match block.content {
            ToolResultContent::Text(text) => Some(text.as_str()),
            ToolResultContent::Items(_) => None,
        };
        if block.is_error || text_content == Some("Task not found") {
            if run.parent_agent_id.is_some()
                && request.name == "TaskCreate"
                && text_content.is_some_and(|text| text.starts_with(NO_SUCH_TOOL))
            {
                self.reject("capability");
            }
            return;
        }
        if self
            .staged_receipts
            .get(&run.id)
            .is_some_and(|receipts| receipts.contains(block.tool_use_id))
        {
            return;
        }
        let state = self.projection.state();
        if state
            .identity
            .accepted_tools
            .iter()
            .any(|receipt| receipt.run_id == run.id && receipt.tool_use_id == block.tool_use_id)
        {
            return;
        }
        let has_structured = frame.tool_use_result.is_some();
        if has_structured && !single_result {
            return self.reject("tasks");
        }
        let text = if !has_structured && run.parent_agent_id.is_some() {
            text_content
        } else {
            None
        };
        let staged = self.staged.get(&run.id).cloned().unwrap_or_default();
        let all_tasks: Vec<ChecklistTaskRecord> = staged
            .tasks
            .iter()
            .chain(state.tasks.iter())
            .cloned()
            .collect();
        let all_bindings: Vec<NativeTaskBinding> = staged
            .bindings
            .iter()
            .chain(state.bindings.iter())
            .cloned()
            .collect();
        let result = frame.tool_use_result.as_ref();

        if request.name == "TaskCreate" {
            let Some(created) = read_creation(&request.input, result, text) else {
                return self.reject("tasks");
            };
            if all_tasks.iter().any(|task| task.id == created.task_ref)
                || all_bindings.iter().any(|binding| {
                    binding.session_id == session && binding.native_task_id == created.id
                })
            {
                return;
            }
            let parent_task_id = match &created.metadata.parent_task_ref {
                Field::Set(parent) => Some(parent.clone()),
                _ => None,
            };
            let position = created.metadata.position.unwrap_or_else(|| {
                all_tasks
                    .iter()
                    .filter(|task| task.parent_task_id == parent_task_id)
                    .fold(0, |next, task| next.max(task.position + 1))
            });
            let Some(status) =
                effective_status(NativeStatus::Pending, Some(&created.metadata), None, false)
            else {
                return self.reject("tasks");
            };
            let task = ChecklistTaskRecord {
                id: created.task_ref.clone(),
                title: created.subject,
                checklist_id: run.checklist_id.clone(),
                owner_agent_id: run.agent_id.clone(),
                parent_task_id,
                position,
                status: status.status,
                status_explanation: status.status_explanation,
                blocked_on: status.blocked_on,
            };
            let binding = NativeTaskBinding {
                provider: ChecklistProvider::Claude,
                session_id: session.to_owned(),
                native_task_id: created.id,
                task_id: created.task_ref,
                native_status: NativeStatus::Pending,
            };
            return self.publish_task(run, task, binding, block.tool_use_id);
        }

        let Some(update) = read_update(&request.input, result, text) else {
            return self.reject("tasks");
        };
        let Some(binding) = all_bindings
            .iter()
            .find(|item| item.session_id == session && item.native_task_id == update.id)
            .filter(|binding| binding.native_status != NativeStatus::Deleted)
        else {
            return;
        };
        let Some(previous) = all_tasks
            .iter()
            .find(|task| task.id == binding.task_id)
            .filter(|previous| previous.owner_agent_id == run.agent_id)
        else {
            return;
        };
        if update
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.task_ref.as_ref())
            .is_some_and(|task_ref| task_ref != &previous.id)
        {
            return self.reject("tasks");
        }
        if update.subject.is_none() && update.status.is_none() && update.metadata.is_none() {
            return;
        }
        let next_base = update.status.unwrap_or(binding.native_status);
        let Some(status) = effective_status(
            next_base,
            update.metadata.as_ref(),
            Some(previous),
            update.status.is_some(),
        ) else {
            return self.reject("tasks");
        };
        let metadata = update.metadata.as_ref();
        let task = ChecklistTaskRecord {
            id: previous.id.clone(),
            checklist_id: previous.checklist_id.clone(),
            owner_agent_id: previous.owner_agent_id.clone(),
            title: update
                .subject
                .clone()
                .unwrap_or_else(|| previous.title.clone()),
            parent_task_id: match metadata.map(|metadata| &metadata.parent_task_ref) {
                None | Some(Field::Absent) => previous.parent_task_id.clone(),
                Some(Field::Null) => None,
                Some(Field::Set(parent)) => Some(parent.clone()),
            },
            position: metadata
                .and_then(|metadata| metadata.position)
                .unwrap_or(previous.position),
            status: status.status,
            status_explanation: status.status_explanation,
            blocked_on: status.blocked_on,
        };
        let binding = NativeTaskBinding {
            native_status: next_base,
            ..binding.clone()
        };
        self.publish_task(run, task, binding, block.tool_use_id);
    }

    fn request_key(origin: &Origin<'_>, tool_use_id: &str) -> String {
        json_key(&[
            origin.session_id.into(),
            origin.agent_id.into(),
            origin.parent_tool_use_id.into(),
            tool_use_id.into(),
        ])
    }

    fn remember(&mut self, frame: &AssistantMessage, origin: &Origin<'_>) {
        let Some(run) = self.resolve_run(origin).filter(is_open_run) else {
            return;
        };
        for block in &frame.message.content {
            let AssistantBlock::ToolUse { id, name, input } = block else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            if name == "Agent" || name == "SendMessage" {
                let launch_key = json_key(&[origin.session_id.into(), id.as_str().into()]);
                let prompt = input.get(if name == "Agent" { "prompt" } else { "message" });
                self.launches.entry(launch_key).or_insert_with(|| Launch {
                    run_id: run.id.clone(),
                    task_ref: assignment_ref(prompt),
                });
            }
            if name != "TaskCreate"
                && name != "TaskUpdate"
                && !(run.parent_agent_id.is_some() && name == "ToolSearch")
            {
                continue;
            }
            self.pending
                .entry(Self::request_key(origin, id))
                .or_insert_with(|| PendingTool {
                    run_id: run.id.clone(),
                    name: name.clone(),
                    input: input.as_object().cloned().unwrap_or_default(),
                });
        }
    }

    fn consume(&mut self, frame: &UserMessageFrame, origin: &Origin<'_>) {
        if frame.is_replay == Some(true) {
            return;
        }
        let UserContent::Blocks(content) = &frame.message.content else {
            return;
        };
        let blocks: Vec<ToolResult<'_>> = content
            .iter()
            .filter_map(|block| match block {
                UserBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => Some(ToolResult {
                    tool_use_id,
                    content,
                    is_error: *is_error == Some(true),
                }),
                _ => None,
            })
            .collect();
        for block in &blocks {
            let Some(request) = self
                .pending
                .remove(&Self::request_key(origin, block.tool_use_id))
            else {
                continue;
            };
            let Some(run) = self.get_run(&request.run_id) else {
                continue;
            };
            if !is_open_run(&run)
                || (self.root_ended && self.turn_id.as_deref() == Some(run.id.as_str()))
            {
                continue;
            }
            if blocks
                .iter()
                .filter(|item| item.tool_use_id == block.tool_use_id)
                .count()
                != 1
            {
                continue;
            }
            if request.name == "ToolSearch" {
                let query = request.input.get("query").and_then(Value::as_str);
                if matches!(block.content, ToolResultContent::Text(text) if text == "No matching deferred tools found")
                    && query.is_some_and(|query| SELECT_TASK_TOOLS.is_match(query))
                {
                    self.reject("capability");
                }
                continue;
            }
            self.process_tool(&run, &request, block, frame, blocks.len() == 1);
        }
    }

    fn clear_pending(&mut self, run_id: &str) {
        self.pending.retain(|_, request| request.run_id != run_id);
    }

    fn finish_worker(
        &mut self,
        task_id: &str,
        run_id: Option<&str>,
        session_id: Option<&str>,
        status: Option<&str>,
    ) {
        let (Some(native_run), Some(session)) = (run_id.filter(|id| !id.is_empty()), session_id)
        else {
            return;
        };
        let execution_state = match status {
            Some("completed") => ExecutionState::Completed,
            Some("failed") => ExecutionState::Failed,
            Some("stopped" | "killed") => ExecutionState::Interrupted,
            _ => return,
        };
        let Some(run) = self
            .find_attempt(task_id, native_run, session)
            .and_then(|attempt| self.get_run(&attempt.run_id))
        else {
            return;
        };
        if let Some(active) = self.native_runs.get_mut(&run.agent_id) {
            active.remove(native_run);
            if active.is_empty() {
                self.native_runs.remove(&run.agent_id);
            }
        }
        self.projection.publish(
            &run.id,
            ChecklistChange::Execution {
                run_id: run.id.clone(),
                execution_state,
            },
        );
        self.clear_pending(&run.id);
        self.launches.retain(|_, launch| launch.run_id != run.id);
        self.staged_receipts.remove(&run.id);
    }

    fn finish_root(&mut self) {
        self.root_ended = true;
        for run_id in self.staged.keys() {
            self.staged_receipts.remove(run_id);
        }
        self.staged.clear();
        self.assignments.clear();
        if let Some(turn_id) = self.turn_id.clone() {
            self.clear_pending(&turn_id);
            self.launches.retain(|_, launch| launch.run_id != turn_id);
        }
    }
}

struct ToolResult<'a> {
    tool_use_id: &'a str,
    content: &'a ToolResultContent,
    is_error: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checklist::instructions::checklist_instructions;

    #[test]
    fn instruction_examples_parse_as_task_metadata_and_assignment() {
        let instructions = checklist_instructions(protocol::Provider::Claude);
        let examples: Vec<_> = instructions
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| parse_metadata(&serde_json::from_str(line).unwrap()).unwrap())
            .collect();
        let [parent, child, choice] = examples.as_slice() else {
            panic!("unexpected examples: {examples:?}")
        };
        let brief = instructions
            .split_whitespace()
            .find(|word| word.starts_with("[[vktr:assign=") && !word.contains("<ref>"))
            .unwrap();
        let assigned = assignment_ref(Some(&Value::from(brief.trim_end_matches(',')))).unwrap();
        assert_eq!(parent.task_ref.as_ref(), Some(&assigned));
        assert_eq!(child.parent_task_ref, Field::Set(assigned));
        assert_eq!(choice.status, Field::Set(StatusOverride::Blocked));
        assert_eq!(choice.reason, Field::Set("Awaiting input".into()));
        assert_eq!(choice.blocked_on, Field::Set(()));
    }
}
