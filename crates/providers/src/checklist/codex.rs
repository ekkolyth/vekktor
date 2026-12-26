//! Projects Codex notifications (`turn/plan/updated` steps carrying `[[vktr:…]]` markers, sub-agent
//! items, turn completions) into checklist changes for one root turn.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use codex_app_server::generated::servernotification::{
    self as notification, CollabAgentTool, CollabAgentToolCallStatus, ServerNotification,
    SubAgentActivityKind, TurnPlanStep, TurnPlanStepStatus, TurnStatus,
};
use codex_app_server::view::{self, Event, Item};
use protocol::checklist::{
    AgentKind, ChecklistAgentRunRecord, ChecklistChange, ChecklistProvider, ChecklistTaskRecord,
    ChecklistUpdate, NativeAgentBinding, NativeAgentKey, NativeAttemptBinding, NativeAttemptKey,
    NativeTaskOperation, worker_run_id,
};
use protocol::{BlockedOn, ChecklistTaskStatus, ExecutionState};
use regex::Regex;

use super::projection::Projection;
use super::state::is_open_run;

type Run = ChecklistAgentRunRecord;

static STEP_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r" \[\[vktr:task=([A-Za-z0-9_-]{1,64})(?:;parent=([A-Za-z0-9_-]{1,64}))?(?:;status=(blocked|cancelled);reason=([^\s;\[\]]+)(?:;blockedOn=(user_input))?)?\]\]$")
        .expect("step suffix pattern")
});
static ASSIGNMENT_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[\[vktr:assign=([A-Za-z0-9_-]{1,64});agent=([^\s;\[\]]+)\]\]$")
        .expect("assignment marker pattern")
});
static ASSIGNMENT_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[\[vktr:assign=([A-Za-z0-9_-]{1,64})\]\]$").expect("assignment line pattern")
});
static URI_COMPONENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z0-9_.!~*'()-]|%[0-9A-Fa-f]{2})+$").expect("uri component pattern")
});

const MARKER_PREFIX: &str = "[[vktr:";

#[derive(Clone)]
struct RootAttachment {
    turn_id: String,
    native_session_id: String,
    native_turn_id: String,
}

#[derive(Clone)]
struct NativeKey {
    root_session_id: String,
    thread_id: String,
    native_turn_id: String,
}

impl NativeKey {
    fn attempt_key(&self) -> NativeAttemptKey {
        NativeAttemptKey::Codex {
            root_session_id: self.root_session_id.clone(),
            thread_id: self.thread_id.clone(),
            native_turn_id: self.native_turn_id.clone(),
        }
    }
}

struct WorkerLaunch<'a> {
    id: &'a str,
    thread_id: &'a str,
    path: Option<&'a str>,
}

struct Snapshot {
    signature: String,
    tasks: Vec<ChecklistTaskRecord>,
}

/// Percent-decodes a URI component; `None` for anything that is not one, or decodes to blank.
fn decode_component(value: &str) -> Option<String> {
    if !URI_COMPONENT.is_match(value) {
        return None;
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let pair = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            decoded.push(u8::from_str_radix(pair, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let text = String::from_utf8(decoded).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

fn read_tasks(plan: &[TurnPlanStep], run: &Run) -> Option<Vec<ChecklistTaskRecord>> {
    let mut seen = HashSet::new();
    let mut tasks = Vec::new();
    for (position, step) in plan.iter().enumerate() {
        let Some(suffix) = STEP_SUFFIX.captures(&step.step) else {
            if step.step.contains(MARKER_PREFIX) {
                return None;
            }
            continue;
        };
        let whole = suffix.get(0).expect("group 0");
        let id = suffix[1].to_owned();
        let parent = suffix.get(2).map(|m| m.as_str().to_owned());
        let override_status = suffix.get(3).map(|m| m.as_str());
        let reason = suffix.get(4).and_then(|m| decode_component(m.as_str()));
        let blocked_on = suffix.get(5).is_some();
        let title = step.step[..whole.start()].trim().to_owned();
        if title.is_empty()
            || title.contains(MARKER_PREFIX)
            || !seen.insert(id.clone())
            || (override_status.is_some() && reason.is_none())
            || (blocked_on && override_status != Some("blocked"))
        {
            return None;
        }
        let status = match override_status {
            Some("blocked") => ChecklistTaskStatus::Blocked,
            Some(_) => ChecklistTaskStatus::Cancelled,
            None => match step.status {
                TurnPlanStepStatus::InProgress => ChecklistTaskStatus::InProgress,
                TurnPlanStepStatus::Completed => ChecklistTaskStatus::Completed,
                TurnPlanStepStatus::Pending => ChecklistTaskStatus::Pending,
            },
        };
        tasks.push(ChecklistTaskRecord {
            id,
            checklist_id: run.checklist_id.clone(),
            parent_task_id: parent,
            owner_agent_id: run.agent_id.clone(),
            title,
            position: position as u64,
            status_explanation: reason,
            status,
            blocked_on: blocked_on.then_some(BlockedOn::UserInput),
        });
    }
    Some(tasks)
}

/// A staged batch must chain every task to a parent, and no chain may loop.
fn has_valid_staged_ancestry(tasks: &[ChecklistTaskRecord]) -> bool {
    let parents: HashMap<&str, Option<&str>> = tasks
        .iter()
        .map(|task| (task.id.as_str(), task.parent_task_id.as_deref()))
        .collect();
    let mut checked: HashSet<&str> = HashSet::new();
    for task in tasks {
        let mut path: HashSet<&str> = HashSet::new();
        let mut current = task.id.as_str();
        while !checked.contains(current) {
            let Some(parent) = parents.get(current) else {
                break;
            };
            let Some(parent) = parent else {
                return false;
            };
            if path.contains(current) {
                return false;
            }
            path.insert(current);
            current = parent;
        }
        checked.extend(path);
    }
    true
}

/// The thread and turn a notification belongs to, when it names both.
fn thread_and_turn(notification: &ServerNotification) -> Option<(String, String)> {
    if let (Some(thread), Some(turn)) = (view::thread_id(notification), view::turn_id(notification))
    {
        return Some((thread.to_owned(), turn.to_owned()));
    }
    let value = serde_json::to_value(notification).ok()?;
    let params = value.get("params")?;
    let thread = params.get("threadId")?.as_str()?;
    let turn = params
        .get("turnId")
        .and_then(|turn| turn.as_str())
        .or_else(|| params.get("turn")?.get("id")?.as_str())?;
    Some((thread.to_owned(), turn.to_owned()))
}

pub struct CodexChecklist {
    projection: Projection,
    root_turn_id: Option<String>,
    root: Option<RootAttachment>,
    root_ended: bool,
    /// Native turns the parent ran for this root: the first, then one per follow-up it starts
    /// after its subagents finish.
    root_native_turns: HashSet<String>,
    before_attachment: Vec<ServerNotification>,
    accepted: HashMap<String, String>,
    staged: HashMap<String, Snapshot>,
    diagnosed: HashSet<&'static str>,
}

impl CodexChecklist {
    pub fn new(projection: Projection) -> Self {
        Self {
            projection,
            root_turn_id: None,
            root: None,
            root_ended: false,
            root_native_turns: HashSet::new(),
            before_attachment: Vec::new(),
            accepted: HashMap::new(),
            staged: HashMap::new(),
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
        self.projection.claim_root(turn_id);
        self.root_turn_id = Some(turn_id.to_owned());
        self.root = None;
        self.root_ended = false;
        self.root_native_turns.clear();
        self.before_attachment.clear();
        self.staged.clear();
        self.diagnosed.clear();
    }

    pub fn attach_root(&mut self, turn_id: &str, native_session_id: &str, native_turn_id: &str) {
        if self.root.is_some()
            || self.root_ended
            || self.root_turn_id.as_deref() != Some(turn_id)
            || native_session_id.is_empty()
            || native_turn_id.is_empty()
        {
            return;
        }
        let attachment = RootAttachment {
            turn_id: turn_id.to_owned(),
            native_session_id: native_session_id.to_owned(),
            native_turn_id: native_turn_id.to_owned(),
        };
        self.root = Some(attachment);
        self.root_native_turns.insert(native_turn_id.to_owned());
        let state = self.projection.state();
        let agent_id = state
            .identity
            .agents
            .iter()
            .find(|agent| agent.kind == AgentKind::Root)
            .map(|agent| agent.agent_id.clone())
            .unwrap_or_else(|| {
                serde_json::to_string(&["codex", native_session_id]).expect("agent id")
            });
        let checklist_id = state
            .checklist
            .as_ref()
            .map(|checklist| checklist.id.clone())
            .or_else(|| state.runs.first().map(|run| run.checklist_id.clone()))
            .unwrap_or_else(|| self.projection.thread_id().to_owned());
        let key = self.native_key(native_session_id, native_turn_id);
        let change = ChecklistChange::AttachRoot {
            agent: NativeAgentBinding {
                key: NativeAgentKey {
                    provider: ChecklistProvider::Codex,
                    root_session_id: native_session_id.to_owned(),
                    native_agent_id: native_session_id.to_owned(),
                },
                agent_id: agent_id.clone(),
                parent_agent_id: None,
                agent_path: None,
                kind: AgentKind::Root,
                forwarded_parent_tool_use_ids: Vec::new(),
            },
            run: Run {
                id: turn_id.to_owned(),
                agent_id,
                checklist_id,
                provider: ChecklistProvider::Codex,
                parent_agent_id: None,
                assigned_task_id: None,
                execution_state: ExecutionState::Running,
            },
            attempt: NativeAttemptBinding {
                run_id: turn_id.to_owned(),
                key: key.map(|key| key.attempt_key()),
                writer_id: self.projection.writer_id().to_owned(),
                origin_turn_id: turn_id.to_owned(),
                launching_run_id: None,
                launch_id: None,
            },
        };
        self.projection.publish(turn_id, change);
        for frame in std::mem::take(&mut self.before_attachment) {
            self.project(&frame);
        }
    }

    pub fn follow_root(&mut self, turn_id: &str, native_turn_id: &str) {
        if self.root.is_some()
            && !self.root_ended
            && self.root_turn_id.as_deref() == Some(turn_id)
            && !native_turn_id.is_empty()
        {
            self.root_native_turns.insert(native_turn_id.to_owned());
        }
    }

    pub fn end_root(&mut self, turn_id: &str) {
        if self.root_turn_id.as_deref() == Some(turn_id) {
            self.finish_root();
            self.projection.finish_root(turn_id);
        }
    }

    pub fn interrupt(&mut self) {
        self.projection.interrupt();
        self.finish_root();
        self.before_attachment.clear();
    }

    pub fn accept(&mut self, frame: &ServerNotification) {
        if matches!(view::event(frame), Event::ThreadStarted(_)) || self.root_turn_id.is_none() {
            return;
        }
        if self.root.is_some() {
            self.project(frame);
        } else if !self.root_ended {
            self.before_attachment.push(frame.clone());
        }
    }

    fn reject(&mut self, kind: &'static str) {
        if self.diagnosed.insert(kind) {
            tracing::warn!(annotation = kind, "ignored invalid Checklist annotation");
        }
    }

    fn finish_root(&mut self) {
        self.root_ended = true;
        self.root_native_turns.clear();
        self.staged.clear();
        if let Some(turn_id) = &self.root_turn_id {
            self.accepted.remove(turn_id);
        }
    }

    fn native_key(&self, thread_id: &str, native_turn_id: &str) -> Option<NativeKey> {
        let root = self.root.as_ref()?;
        if thread_id.is_empty() || native_turn_id.is_empty() {
            return None;
        }
        // The root attempt is keyed by its first native turn, so a follow-up turn writes through
        // that key.
        let is_root_turn =
            thread_id == root.native_session_id && self.root_native_turns.contains(native_turn_id);
        Some(NativeKey {
            root_session_id: root.native_session_id.clone(),
            thread_id: thread_id.to_owned(),
            native_turn_id: if is_root_turn {
                root.native_turn_id.clone()
            } else {
                native_turn_id.to_owned()
            },
        })
    }

    fn find_attempt(&self, key: &NativeKey) -> Option<NativeAttemptBinding> {
        let wanted = key.attempt_key();
        self.projection
            .state()
            .identity
            .attempts
            .iter()
            .find(|attempt| attempt.key.as_ref() == Some(&wanted))
            .cloned()
    }

    fn find_agent(&self, thread_id: &str) -> Option<NativeAgentBinding> {
        let root = self.root.as_ref()?;
        self.projection
            .state()
            .identity
            .agents
            .iter()
            .find(|agent| {
                agent.key.provider == ChecklistProvider::Codex
                    && agent.key.root_session_id == root.native_session_id
                    && agent.key.native_agent_id == thread_id
            })
            .cloned()
    }

    fn latest_run(&self, agent_id: &str) -> Option<Run> {
        self.projection
            .state()
            .runs
            .iter()
            .rfind(|run| run.agent_id == agent_id)
            .cloned()
    }

    fn worker_run(&self, thread_id: &str) -> Option<Run> {
        let agent = self.find_agent(thread_id)?;
        (agent.kind == AgentKind::Worker)
            .then(|| self.latest_run(&agent.agent_id))
            .flatten()
    }

    fn resolve_run(&mut self, key: &NativeKey) -> Option<Run> {
        let root = self.root.clone()?;
        let saved = self.find_attempt(key);
        if key.thread_id == root.native_session_id {
            if !self.root_ended
                && saved.is_some_and(|saved| saved.run_id == root.turn_id)
                && key.native_turn_id == root.native_turn_id
            {
                let agent = self.find_agent(&key.thread_id)?;
                return self.latest_run(&agent.agent_id);
            }
            return None;
        }
        let run = self.worker_run(&key.thread_id)?;
        if !is_open_run(&run) {
            return None;
        }
        let attempt = self
            .projection
            .state()
            .identity
            .attempts
            .iter()
            .find(|attempt| attempt.run_id == run.id)
            .cloned()?;
        if attempt.writer_id != self.projection.writer_id() {
            return None;
        }
        if let Some(saved) = saved {
            return (saved.run_id == run.id).then_some(run);
        }
        let launching = attempt.launching_run_id.clone()?;
        if attempt.key.is_some() || self.root_ended {
            return None;
        }
        self.projection.publish(
            &launching,
            ChecklistChange::BindWorkerAttempt {
                run_id: run.id.clone(),
                key: key.attempt_key(),
            },
        );
        (self.find_attempt(key)?.run_id == run.id).then_some(run)
    }

    fn register_worker(&mut self, parent: &Run, launch: WorkerLaunch<'_>) -> Option<Run> {
        let root = self.root.clone()?;
        if launch.thread_id.is_empty()
            || launch.id.is_empty()
            || launch.thread_id == root.native_session_id
        {
            return None;
        }
        let existing = self.find_agent(launch.thread_id);
        let previous = existing
            .as_ref()
            .and_then(|agent| self.latest_run(&agent.agent_id));
        let run_id = worker_run_id(self.projection.writer_id(), &parent.id, launch.id);
        let repeated = self
            .projection
            .state()
            .identity
            .attempts
            .iter()
            .any(|attempt| attempt.run_id == run_id);
        if repeated {
            return previous.filter(|previous| previous.id == run_id);
        }
        let agent = NativeAgentBinding {
            key: NativeAgentKey {
                provider: ChecklistProvider::Codex,
                root_session_id: root.native_session_id.clone(),
                native_agent_id: launch.thread_id.to_owned(),
            },
            agent_id: existing.as_ref().map_or_else(
                || {
                    serde_json::to_string(&["codex", &root.native_session_id, launch.thread_id])
                        .expect("agent id")
                },
                |agent| agent.agent_id.clone(),
            ),
            kind: AgentKind::Worker,
            agent_path: launch
                .path
                .map(str::to_owned)
                .or_else(|| existing.as_ref().and_then(|agent| agent.agent_path.clone())),
            parent_agent_id: Some(parent.agent_id.clone()),
            forwarded_parent_tool_use_ids: Vec::new(),
        };
        let change = ChecklistChange::RegisterWorker {
            run: Run {
                id: run_id.clone(),
                agent_id: agent.agent_id.clone(),
                checklist_id: parent.checklist_id.clone(),
                provider: ChecklistProvider::Codex,
                parent_agent_id: Some(parent.agent_id.clone()),
                assigned_task_id: None,
                execution_state: ExecutionState::Running,
            },
            attempt: NativeAttemptBinding {
                run_id: run_id.clone(),
                key: None,
                writer_id: self.projection.writer_id().to_owned(),
                origin_turn_id: root.turn_id,
                launching_run_id: Some(parent.id.clone()),
                launch_id: Some(launch.id.to_owned()),
            },
            agent,
        };
        self.projection.publish(&parent.id, change);
        let current = self.worker_run(launch.thread_id)?;
        if current.id != run_id
            || current.parent_agent_id.as_deref() != Some(parent.agent_id.as_str())
        {
            return None;
        }
        if let Some(previous) = previous.filter(|previous| previous.id != current.id) {
            self.staged.remove(&previous.id);
            self.accepted.remove(&previous.id);
        }
        Some(current)
    }

    fn assign(&mut self, parent: &Run, worker: &Run, task_id: &str) {
        if self.root_ended || worker.assigned_task_id.as_deref() == Some(task_id) {
            return;
        }
        let snapshot = self.staged.get(&worker.id);
        let change = ChecklistChange::AssignWorker {
            run_id: worker.id.clone(),
            task_id: task_id.to_owned(),
            initial_tasks: snapshot
                .map(|snapshot| snapshot.tasks.clone())
                .unwrap_or_default(),
            bindings: Vec::new(),
        };
        let signature = snapshot.map(|snapshot| snapshot.signature.clone());
        if !self.projection.accepts(&parent.id, &change) {
            return self.reject("assignment");
        }
        self.projection.publish(&parent.id, change);
        let assigned = self
            .latest_run(&worker.agent_id)
            .is_some_and(|run| run.assigned_task_id.as_deref() == Some(task_id));
        if assigned {
            if let Some(signature) = signature.filter(|_| is_open_run(worker)) {
                self.accepted.insert(worker.id.clone(), signature);
            }
            self.staged.remove(&worker.id);
        }
    }

    fn confirm_assignment(&mut self, parent: &Run, explanation: Option<&str>) {
        let Some(explanation) = explanation.filter(|text| text.contains("[[vktr:assign")) else {
            return;
        };
        let Some(marker) = ASSIGNMENT_MARKER.captures(explanation) else {
            return self.reject("assignment");
        };
        let Some(path) = decode_component(&marker[2]) else {
            return self.reject("assignment");
        };
        let root_session = self
            .root
            .as_ref()
            .map(|root| root.native_session_id.clone());
        let state = self.projection.state();
        let candidates: Vec<Run> = state
            .identity
            .agents
            .iter()
            .filter(|agent| {
                agent.kind == AgentKind::Worker
                    && agent.key.provider == ChecklistProvider::Codex
                    && Some(&agent.key.root_session_id) == root_session.as_ref()
                    && agent.parent_agent_id.as_deref() == Some(parent.agent_id.as_str())
                    && agent.agent_path.as_deref() == Some(path.as_str())
            })
            .filter_map(|agent| {
                let worker = self.latest_run(&agent.agent_id)?;
                state
                    .identity
                    .attempts
                    .iter()
                    .any(|attempt| {
                        attempt.run_id == worker.id
                            && attempt.launching_run_id.as_deref() == Some(parent.id.as_str())
                    })
                    .then_some(worker)
            })
            .collect();
        let [worker] = candidates.as_slice() else {
            return self.reject("assignment");
        };
        let worker = worker.clone();
        self.assign(parent, &worker, &marker[1]);
    }

    fn project_tasks(&mut self, run: &Run, key: &NativeKey, plan: &[TurnPlanStep]) {
        let Some(tasks) = read_tasks(plan, run) else {
            return self.reject("tasks");
        };
        let signature = serde_json::to_string(&tasks).expect("tasks serialize");
        if run.parent_agent_id.is_some() && run.assigned_task_id.is_none() {
            if self.root_ended
                || self
                    .staged
                    .get(&run.id)
                    .is_some_and(|staged| staged.signature == signature)
            {
                return;
            }
            if !has_valid_staged_ancestry(&tasks) {
                return self.reject("tasks");
            }
            self.staged
                .insert(run.id.clone(), Snapshot { signature, tasks });
            return;
        }
        if self.accepted.get(&run.id) == Some(&signature) {
            return;
        }
        if tasks.is_empty() {
            self.accepted.insert(run.id.clone(), signature);
            return;
        }
        let change = ChecklistChange::Tasks {
            tasks,
            bindings: Vec::new(),
            native_operation: NativeTaskOperation::Codex {
                thread_id: key.thread_id.clone(),
                native_turn_id: key.native_turn_id.clone(),
            },
        };
        if !self.projection.accepts(&run.id, &change) {
            return self.reject("tasks");
        }
        self.projection.publish(&run.id, change);
        self.accepted.insert(run.id.clone(), signature);
    }

    fn can_resume_worker(&self, parent: &Run, thread_id: Option<&str>) -> bool {
        thread_id
            .and_then(|thread_id| self.worker_run(thread_id))
            .is_some_and(|previous| {
                previous.parent_agent_id.as_deref() == Some(parent.agent_id.as_str())
                    && !is_open_run(&previous)
            })
    }

    fn project(&mut self, frame: &ServerNotification) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let event = view::event(frame);
        if matches!(event, Event::ThreadStarted(_) | Event::RateLimitsUpdated(_)) {
            return;
        }
        let Some((thread_id, native_turn_id)) = thread_and_turn(frame) else {
            return;
        };
        let Some(key) = self.native_key(&thread_id, &native_turn_id) else {
            return;
        };
        let turn = match &event {
            Event::TurnStarted(started) => Some(&started.turn),
            Event::TurnCompleted(completed) => Some(&completed.turn),
            _ => None,
        };
        if let Some(root_turn_id) = turn.and_then(|turn| turn.root_turn_id.as_ref())
            && !self.root_native_turns.contains(root_turn_id)
        {
            return;
        }
        // The root stays open after a native turn completes: the parent may start a follow-up
        // turn. `end_root` closes it with the runner turn.
        if matches!(event, Event::TurnCompleted(_))
            && key.thread_id == root.native_session_id
            && key.native_turn_id == root.native_turn_id
        {
            return;
        }
        let Some(run) = self.resolve_run(&key) else {
            return;
        };
        match event {
            Event::PlanUpdated(updated) => {
                self.project_tasks(&run, &key, &updated.plan);
                self.confirm_assignment(&run, updated.explanation.as_deref());
            }
            Event::TurnCompleted(completed) => {
                let state = match completed.turn.status {
                    TurnStatus::Completed => Some(ExecutionState::Completed),
                    TurnStatus::Failed => Some(ExecutionState::Failed),
                    TurnStatus::Interrupted => Some(ExecutionState::Interrupted),
                    TurnStatus::InProgress => None,
                };
                if let Some(execution_state) = state {
                    self.projection.publish(
                        &run.id,
                        ChecklistChange::Execution {
                            run_id: run.id.clone(),
                            execution_state,
                        },
                    );
                    self.accepted.remove(&run.id);
                }
            }
            Event::ItemCompleted(completed) => self.project_item(&run, &key, &completed.item),
            _ => {}
        }
    }

    fn project_item(&mut self, run: &Run, key: &NativeKey, item: &notification::ThreadItem) {
        match view::item(item) {
            Item::SubAgentActivity {
                id,
                agent_path,
                agent_thread_id,
                kind,
            } if matches!(kind, SubAgentActivityKind::Started)
                || (matches!(kind, SubAgentActivityKind::Interacted)
                    && self.can_resume_worker(run, Some(agent_thread_id))) =>
            {
                self.register_worker(
                    run,
                    WorkerLaunch {
                        id,
                        thread_id: agent_thread_id,
                        path: (!agent_path.is_empty()).then_some(agent_path),
                    },
                );
            }
            Item::CollabAgentToolCall {
                id,
                tool,
                status,
                sender_thread_id,
                receiver_thread_ids,
                prompt,
                ..
            } if (matches!(tool, CollabAgentTool::SpawnAgent)
                || (matches!(tool, CollabAgentTool::ResumeAgent)
                    && self.can_resume_worker(
                        run,
                        receiver_thread_ids.first().map(String::as_str),
                    )))
                && matches!(status, CollabAgentToolCallStatus::Completed)
                && sender_thread_id == key.thread_id
                && receiver_thread_ids.len() == 1 =>
            {
                let worker = self.register_worker(
                    run,
                    WorkerLaunch {
                        id,
                        thread_id: &receiver_thread_ids[0],
                        path: None,
                    },
                );
                let first_line = prompt
                    .and_then(|prompt| prompt.lines().map(str::trim).find(|line| !line.is_empty()))
                    .unwrap_or("");
                if let (Some(worker), Some(marker)) = (worker, ASSIGNMENT_LINE.captures(first_line))
                {
                    self.assign(run, &worker, &marker[1]);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checklist::instructions::checklist_instructions;

    #[test]
    fn instruction_examples_parse_as_tasks_and_assignments() {
        let instructions = checklist_instructions(protocol::Provider::Codex);
        let plan: Vec<_> = instructions
            .lines()
            .filter(|line| line.contains("[[vktr:task="))
            .map(|line| TurnPlanStep {
                step: line.to_owned(),
                status: TurnPlanStepStatus::Pending,
            })
            .collect();
        let run = Run {
            id: "turn".into(),
            agent_id: "root".into(),
            checklist_id: "checklist".into(),
            provider: ChecklistProvider::Codex,
            parent_agent_id: None,
            assigned_task_id: None,
            execution_state: ExecutionState::Running,
        };
        let tasks = read_tasks(&plan, &run).unwrap();
        let [parent, child, choice] = tasks.as_slice() else {
            panic!("unexpected examples: {tasks:?}")
        };
        assert_eq!(child.parent_task_id.as_ref(), Some(&parent.id));
        assert_eq!(choice.status, ChecklistTaskStatus::Blocked);
        assert_eq!(choice.blocked_on, Some(BlockedOn::UserInput));
        assert_eq!(choice.status_explanation.as_deref(), Some("Awaiting input"));

        let markers: Vec<_> = instructions
            .split_whitespace()
            .map(|word| word.trim_end_matches(['.', ',']))
            .filter(|word| word.starts_with("[[vktr:assign=") && !word.contains("<ref>"))
            .collect();
        let [brief, explanation] = markers.as_slice() else {
            panic!("unexpected assignments: {markers:?}")
        };
        assert_eq!(ASSIGNMENT_LINE.captures(brief).unwrap()[1], parent.id);
        let marker = ASSIGNMENT_MARKER.captures(explanation).unwrap();
        assert_eq!(marker[1], parent.id);
        assert_eq!(
            decode_component(&marker[2]).as_deref(),
            Some("/root/parser_worker")
        );
    }
}
