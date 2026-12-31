use super::{normalize::CodexNormalizer, tasks::CodexTasks};
use crate::{
    ChecklistTurn, ProviderEvent,
    checklist::{
        codex::CodexChecklist,
        instructions::{MISSING_CHECKLIST_REMINDER, Reminder, checklist_context},
        projection::Projection,
    },
    messages::{
        CODEX_DIFFERENT_TURN_ID, CODEX_SUBAGENT_ATTACH_FAILED, INVALID_SESSION,
        codex_request_failed,
    },
};
use codex_app_server::{
    RpcError,
    generated::{
        clientrequest::UserInput,
        servernotification::{ServerNotification, Thread},
    },
    params,
    view::{self, Event, Item},
};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use tracing::warn;

/// What the turn asks its driver to send.
pub(super) enum Action {
    Request(Request),
    Initialized,
}

pub(super) struct Request {
    pub tag: u64,
    pub method: &'static str,
    pub params: Value,
}

#[derive(Default)]
pub(super) struct Output {
    pub events: Vec<ProviderEvent>,
    pub actions: Vec<Action>,
}

/// What the first `thread/start` or `thread/resume` and `turn/start` carry.
pub(super) struct Launch {
    pub cwd: String,
    pub model_options: protocol::ModelOptions,
    pub interaction_mode: protocol::InteractionMode,
    pub permission_mode: protocol::PermissionMode,
    pub model: String,
    pub instructions: Option<String>,
    /// the Codex thread to continue; `None` starts one
    pub resume: Option<String>,
    pub fork: Option<(String, String)>,
    pub input: Vec<UserInput>,
    pub checklist: Option<ChecklistTurn>,
}

enum Pending {
    Initialize,
    Thread,
    TurnStart,
    CompactStart,
    TurnInterrupt,
    /// a subagent's thread, resumed to read the turns it ran before we subscribed
    ChildResume(String),
    Steer,
}

/// The turn's Checklist projection and what it needs to keep the model's context current.
struct Wire {
    tracker: CodexChecklist,
    turn_id: String,
    reminder: Reminder,
    native_turn_accepted: bool,
    early_delegation: bool,
    /// native turns that are compacting their context
    compacting: HashSet<String>,
    /// counts the compactions; the context is stale after each
    context_version: u64,
    refused_context_version: Option<u64>,
    context_dirty: bool,
    steering: Option<Steering>,
}

struct Steering {
    expected_turn_id: String,
    /// the context version the steer carries; `None` for a reminder
    context_version: Option<u64>,
}

/// One Codex turn from handshake to end, as a state machine: the driver feeds it replies and
/// notifications and sends the actions it returns. A turn can outlive its first `turn/start`,
/// because the parent thread wakes again when its subagents finish.
pub(super) struct CodexTurn {
    usage: Option<protocol::TurnUsage>,
    last_total: Option<i64>,
    plan: String,
    launch: Launch,
    normalizer: CodexNormalizer,
    tasks: CodexTasks,
    pending: HashMap<u64, Pending>,
    next_tag: u64,
    thread_id: Option<String>,
    turn_id: Option<String>,
    old_turns: HashSet<String>,
    turn_start_pending: bool,
    interrupt_requested: bool,
    interrupt_sent: bool,
    parent_idle: bool,
    continuation_starting: bool,
    waiting_announced: bool,
    request_failure: Option<String>,
    /// the events that end the turn: `UsageLimit` when there is one, then the end event
    terminal: Option<Vec<ProviderEvent>>,
    finished: bool,
    wire: Option<Wire>,
}

impl CodexTurn {
    pub fn new(mut launch: Launch, usage_resets_at: Option<Timestamp>) -> Self {
        let wire = launch.checklist.take().map(|checklist| Wire {
            tracker: CodexChecklist::new(Projection::new(&checklist, protocol::Provider::Codex)),
            turn_id: checklist.turn_id,
            reminder: Reminder::default(),
            native_turn_accepted: false,
            early_delegation: false,
            compacting: HashSet::new(),
            context_version: 0,
            refused_context_version: None,
            context_dirty: false,
            steering: None,
        });
        let mut normalizer = CodexNormalizer::root();
        normalizer.set_usage_resets_at(usage_resets_at);
        Self {
            usage: None,
            last_total: None,
            plan: String::new(),
            launch,
            normalizer,
            tasks: CodexTasks::new(),
            pending: HashMap::new(),
            next_tag: 0,
            thread_id: None,
            turn_id: None,
            old_turns: HashSet::new(),
            turn_start_pending: false,
            interrupt_requested: false,
            interrupt_sent: false,
            parent_idle: false,
            continuation_starting: false,
            waiting_announced: false,
            request_failure: None,
            terminal: None,
            finished: false,
            wire,
        }
    }

    pub fn finished(&self) -> bool {
        self.finished
    }

    pub(super) fn steer_target(&self) -> Option<(String, String)> {
        if self.finished
            || self.interrupt_requested
            || self.turn_start_pending
            || self.terminal.is_some()
            || self.request_failure.is_some()
            || self
                .wire
                .as_ref()
                .is_some_and(|w| !w.compacting.is_empty() || w.steering.is_some())
        {
            return None;
        }
        Some((self.thread_id.clone()?, self.turn_id.clone()?))
    }

    pub(super) fn background_children(&mut self, frame: &ServerNotification) -> Vec<ProviderEvent> {
        let Some(root) = self.thread_id.as_deref() else {
            return vec![];
        };
        if view::thread_id(frame) == Some(root) {
            return vec![];
        }
        self.tasks.apply(root, frame, true, false, Timestamp::now())
    }

    pub(super) fn has_children_running(&self) -> bool {
        self.parent_idle && self.tasks.active()
    }

    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    pub fn usage_resets_at(&self) -> Option<Timestamp> {
        self.normalizer.usage_resets_at()
    }

    fn connect_thread(&mut self, out: &mut Output) {
        let launch = &self.launch;
        let (cwd, model, instructions) = (
            launch.cwd.clone(),
            launch.model.clone(),
            launch.instructions.clone(),
        );
        use codex_app_server::generated::clientrequest::{
            ApprovalsReviewer as Reviewer, AskForApproval as Ask, SandboxMode as Sandbox,
        };
        use protocol::PermissionMode as Mode;
        let (policy, reviewer, sandbox) = match launch.permission_mode {
            Mode::Supervised => (Ask::Untrusted, Reviewer::User, Sandbox::ReadOnly),
            Mode::AutoAcceptEdits => (Ask::OnRequest, Reviewer::User, Sandbox::WorkspaceWrite),
            Mode::Auto => (
                Ask::OnRequest,
                Reviewer::AutoReview,
                Sandbox::WorkspaceWrite,
            ),
            Mode::FullAccess => (
                Ask::Granular {
                    mcp_elicitations: true,
                    request_permissions: false,
                    rules: false,
                    sandbox_approval: false,
                    skill_approval: false,
                },
                Reviewer::User,
                Sandbox::DangerFullAccess,
            ),
        };
        if let Some((thread_id, last_turn_id)) = launch.fork.clone() {
            self.request(
                out,
                "thread/fork",
                Pending::Thread,
                to_value(
                    codex_app_server::generated::clientrequest::ThreadForkParams {
                        thread_id,
                        last_turn_id: Some(last_turn_id),
                        cwd: Some(cwd),
                        model: Some(model),
                        approval_policy: Some(policy),
                        approvals_reviewer: Some(reviewer),
                        sandbox: Some(sandbox),
                        developer_instructions: instructions,
                        base_instructions: None,
                        config: None,
                        ephemeral: None,
                        exclude_turns: Some(false),
                        model_provider: None,
                        service_tier: None,
                        thread_source: None,
                    },
                ),
            );
            return;
        }
        match launch.resume.clone() {
            Some(thread_id) => self.request(
                out,
                "thread/resume",
                Pending::Thread,
                to_value({
                    let mut request =
                        params::thread_resume(thread_id, cwd, model, instructions, None);
                    request.approval_policy = Some(policy);
                    request.approvals_reviewer = Some(reviewer);
                    request.sandbox = Some(sandbox);
                    request
                }),
            ),
            None => self.request(
                out,
                "thread/start",
                Pending::Thread,
                to_value({
                    let mut request = params::thread_start(cwd, model, instructions, None);
                    request.approval_policy = Some(policy);
                    request.approvals_reviewer = Some(reviewer);
                    request.sandbox = Some(sandbox);
                    request
                }),
            ),
        }
    }

    pub(super) fn resume_connection(&mut self) -> Output {
        let mut out = Output::default();
        self.begin_root();
        self.connect_thread(&mut out);
        out
    }

    fn begin_root(&mut self) {
        if let Some(wire) = &mut self.wire {
            wire.tracker.begin_root(&wire.turn_id);
            wire.reminder.reset(&wire.turn_id);
        }
    }

    pub fn start(&mut self) -> Output {
        let mut out = Output::default();
        self.begin_root();
        self.request(
            &mut out,
            "initialize",
            Pending::Initialize,
            to_value(params::initialize()),
        );
        out
    }

    pub fn response(&mut self, tag: u64, reply: Result<Value, RpcError>, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.finished {
            return out;
        }
        if let Some(pending) = self.pending.remove(&tag) {
            self.handle_reply(pending, reply, now, &mut out);
        }
        self.settle(&mut out, now);
        self.flush_checklist(&mut out);
        out
    }

    pub fn notification(&mut self, frame: &ServerNotification, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.finished {
            return out;
        }
        if self.launch.interaction_mode == protocol::InteractionMode::Plan
            && let ServerNotification::Variant36 { params, .. } = frame
            && self.thread_id.as_ref() == Some(&params.thread_id)
            && self.turn_id.as_ref().is_none_or(|id| *id == params.turn_id)
        {
            self.plan.push_str(&params.delta);
            out.events.push(ProviderEvent::Plan(self.plan.clone()));
        }
        self.route(frame, now, &mut out);
        self.subscribe(&mut out);
        self.settle(&mut out, now);
        self.flush_checklist(&mut out);
        out
    }

    /// With subagents running, or waiting to hear from them, only killing the process stops the
    /// turn; otherwise Codex is asked to interrupt once it has named the turn.
    pub fn interrupt(&mut self, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.finished {
            return out;
        }
        self.interrupt_requested = true;
        if let Some(wire) = &mut self.wire {
            wire.tracker.interrupt();
        }
        if self.request_failure.is_none() && self.terminal.is_none() {
            if self.tasks.active() || self.awaiting_parent() || self.tasks.has_children() {
                self.terminal = Some(vec![ProviderEvent::Interrupted]);
            } else {
                self.send_interrupt(&mut out);
            }
        }
        self.settle(&mut out, now);
        self.flush_checklist(&mut out);
        out
    }

    /// Ends the turn with a failure the driver found, such as a stall or an exit.
    pub fn fail(&mut self, message: String, now: Timestamp) -> Output {
        let mut out = Output::default();
        if !self.finished {
            self.terminal
                .get_or_insert_with(|| vec![ProviderEvent::Failed(message)]);
            self.settle(&mut out, now);
            self.flush_checklist(&mut out);
        }
        out
    }

    fn awaiting_parent(&self) -> bool {
        self.turn_id.is_none() && (self.parent_idle || self.continuation_starting)
    }

    /// Puts the Checklist updates the projection produced ahead of the frame's other events.
    fn flush_checklist(&mut self, out: &mut Output) {
        let Some(wire) = &mut self.wire else {
            return;
        };
        let updates = wire
            .tracker
            .take_updates()
            .into_iter()
            .map(ProviderEvent::Checklist);
        out.events.splice(0..0, updates);
    }

    /// Sends the model text into the running native turn; false when that is not possible now.
    fn steer(&mut self, out: &mut Output, text: String, context_version: Option<u64>) -> bool {
        let (Some(thread_id), Some(turn_id)) = (self.thread_id.clone(), self.turn_id.clone())
        else {
            return false;
        };
        let blocked =
            self.interrupt_requested || self.request_failure.is_some() || self.terminal.is_some();
        let Some(wire) = &mut self.wire else {
            return false;
        };
        if blocked
            || !wire.native_turn_accepted
            || !wire.compacting.is_empty()
            || wire.steering.is_some()
        {
            return false;
        }
        wire.steering = Some(Steering {
            expected_turn_id: turn_id.clone(),
            context_version,
        });
        self.request(
            out,
            "turn/steer",
            Pending::Steer,
            to_value(params::turn_steer(thread_id, turn_id, text)),
        );
        true
    }

    /// Re-sends the Checklist after a compaction dropped it from the model's context.
    fn deliver_context(&mut self, out: &mut Output) {
        let Some(wire) = &self.wire else {
            return;
        };
        if !wire.context_dirty || wire.refused_context_version == Some(wire.context_version) {
            return;
        }
        let version = wire.context_version;
        let context = checklist_context(wire.tracker.state());
        if !context.is_empty() {
            self.steer(out, context, Some(version));
        }
    }

    /// Reminds the model once per turn to create a Checklist when it delegates without one.
    fn observe_delegation(&mut self, out: &mut Output) {
        let (blocked, thread_id) = (
            self.interrupt_requested || self.request_failure.is_some(),
            self.thread_id.clone().unwrap_or_default(),
        );
        let Some(wire) = &mut self.wire else {
            return;
        };
        if !wire.native_turn_accepted {
            wire.early_delegation = true;
            return;
        }
        if blocked || wire.tracker.state().checklist.is_some() || !wire.reminder.take(&wire.turn_id)
        {
            return;
        }
        if !self.steer(out, MISSING_CHECKLIST_REMINDER.to_owned(), None) {
            warn!(thread_id, "failed to send Checklist reminder");
        }
    }

    fn turn_params(&self, thread_id: String, input: Vec<UserInput>) -> Value {
        let options = &self.launch.model_options;
        let mut params = params::turn_start(thread_id, input);
        params.effort = options.effort.as_deref().and_then(|s| s.parse().ok());
        params.summary = options.summary.as_deref().and_then(|s| s.parse().ok());
        params.service_tier = options.fast.map(|enabled| {
            if enabled {
                "fast".into()
            } else {
                "default".into()
            }
        });
        let mut value = to_value(params);
        if self.launch.interaction_mode == protocol::InteractionMode::Plan {
            value["collaborationMode"] = json!({"mode":"plan","settings":{"model":self.launch.model,"reasoning_effort":options.effort,"developer_instructions":null}});
        }
        value
    }

    fn request(&mut self, out: &mut Output, method: &'static str, pending: Pending, params: Value) {
        self.next_tag += 1;
        self.pending.insert(self.next_tag, pending);
        out.actions.push(Action::Request(Request {
            tag: self.next_tag,
            method,
            params,
        }));
    }

    fn send_interrupt(&mut self, out: &mut Output) {
        if !self.interrupt_requested || self.interrupt_sent {
            return;
        }
        let (Some(thread_id), Some(turn_id)) = (self.thread_id.clone(), self.turn_id.clone())
        else {
            return;
        };
        self.interrupt_sent = true;
        self.request(
            out,
            "turn/interrupt",
            Pending::TurnInterrupt,
            to_value(params::turn_interrupt(thread_id, turn_id)),
        );
    }

    fn bind_turn(&mut self, turn_id: &str, out: &mut Output) {
        self.turn_id = Some(turn_id.to_owned());
        if let Some(wire) = &mut self.wire
            && wire.native_turn_accepted
        {
            wire.tracker.follow_root(&wire.turn_id, turn_id);
        }
        self.send_interrupt(out);
    }

    /// Asks Codex to resume each subagent thread the tasks just learned of.
    fn subscribe(&mut self, out: &mut Output) {
        for thread_id in self.tasks.take_subscriptions() {
            self.request(
                out,
                "thread/resume",
                Pending::ChildResume(thread_id.clone()),
                json!({ "threadId": thread_id }),
            );
        }
    }

    /// Once the parent is idle, wakes it with the finished subagents' results, or ends the turn
    /// when none are left to wait for.
    fn continue_parent(&mut self, out: &mut Output) {
        let Some(thread_id) = self.thread_id.clone() else {
            return;
        };
        if !self.parent_idle || self.continuation_starting || self.interrupt_requested {
            return;
        }
        if let Some(prompt) = self.tasks.take_wake() {
            self.parent_idle = false;
            self.continuation_starting = true;
            self.turn_start_pending = true;
            self.normalizer.resume();
            self.request(
                out,
                "turn/start",
                Pending::TurnStart,
                self.turn_params(thread_id, vec![params::text(prompt)]),
            );
        } else if !self.tasks.active() {
            self.terminal = Some(vec![ProviderEvent::Completed]);
        }
    }

    fn handle_reply(
        &mut self,
        pending: Pending,
        reply: Result<Value, RpcError>,
        now: Timestamp,
        out: &mut Output,
    ) {
        if let Pending::ChildResume(target) = pending {
            if let Some(root) = self.thread_id.clone() {
                let thread = reply
                    .ok()
                    .and_then(|value| {
                        serde_json::from_value::<Thread>(value["thread"].clone()).ok()
                    })
                    .filter(|thread| thread.id == target);
                let idle = self.awaiting_parent();
                out.events.extend(match thread {
                    Some(thread) => self.tasks.hydrate(&root, &thread, idle, now),
                    None => self.tasks.subscription_failed(
                        &root,
                        &target,
                        idle,
                        CODEX_SUBAGENT_ATTACH_FAILED,
                        now,
                    ),
                });
                self.continue_parent(out);
                self.subscribe(out);
            }
            return;
        }
        if let Pending::Steer = pending {
            self.steer_reply(reply, out);
            return;
        }
        // the turn usually ended as Stop was pressed; its own turn/completed still ends it
        if let (Pending::TurnInterrupt, Err(error)) = (&pending, &reply) {
            warn!(
                thread_id = self.thread_id.as_deref().unwrap_or_default(),
                code = error.code,
                message = %error.message,
                "Turn interrupt refused"
            );
            return;
        }
        let value = match reply {
            Ok(value) => value,
            Err(error) => {
                self.request_failure = Some(codex_request_failed(
                    &error.method,
                    error.code,
                    &error.message,
                ));
                return;
            }
        };
        match pending {
            Pending::Initialize => {
                out.actions.push(Action::Initialized);
                self.connect_thread(out);
            }
            Pending::Thread => {
                let Some(thread_id) = value["thread"]["id"].as_str().map(str::to_owned) else {
                    self.request_failure = Some(INVALID_SESSION.to_owned());
                    return;
                };
                out.events.extend(self.normalizer.bind_session(&thread_id));
                self.thread_id = Some(thread_id.clone());
                if self.interrupt_requested {
                    self.terminal = Some(vec![ProviderEvent::Interrupted]);
                    return;
                }
                self.turn_start_pending = true;
                let mut input = std::mem::take(&mut self.launch.input);
                if matches!(input.as_slice(),[UserInput::TextUserInput{text,..}] if text.trim()=="/compact")
                {
                    self.request(
                        out,
                        "thread/compact/start",
                        Pending::CompactStart,
                        to_value(
                            codex_app_server::generated::clientrequest::ThreadCompactStartParams {
                                thread_id,
                            },
                        ),
                    );
                    return;
                }
                if let Some(wire) = &self.wire {
                    let context = checklist_context(wire.tracker.state());
                    if !context.is_empty() {
                        input.push(params::text(context));
                    }
                }
                self.request(
                    out,
                    "turn/start",
                    Pending::TurnStart,
                    self.turn_params(thread_id, input),
                );
            }
            Pending::TurnStart => {
                self.turn_start_pending = false;
                if let Some(turn_id) = value["turn"]["id"].as_str()
                    && !self.old_turns.contains(turn_id)
                {
                    if self
                        .turn_id
                        .as_deref()
                        .is_some_and(|bound| bound != turn_id)
                    {
                        self.request_failure = Some(CODEX_DIFFERENT_TURN_ID.to_owned());
                        return;
                    }
                    let first = self
                        .wire
                        .as_ref()
                        .is_some_and(|wire| !wire.native_turn_accepted);
                    if first
                        && let (Some(wire), Some(thread_id)) = (&mut self.wire, &self.thread_id)
                    {
                        wire.tracker.attach_root(&wire.turn_id, thread_id, turn_id);
                    }
                    if let Some(wire) = &mut self.wire {
                        wire.native_turn_accepted = true;
                    }
                    self.bind_turn(turn_id, out);
                    out.events.push(ProviderEvent::ReplyId(turn_id.to_owned()));
                    if let Some(wire) = &mut self.wire {
                        // only the first native turn carried the context in its input
                        if first && wire.context_version == 0 {
                            wire.context_dirty = false;
                        }
                        if wire.early_delegation {
                            wire.early_delegation = false;
                            self.observe_delegation(out);
                        }
                    }
                    let resend = self
                        .wire
                        .as_ref()
                        .is_some_and(|wire| !first || wire.context_version > 0);
                    if resend {
                        self.deliver_context(out);
                    }
                }
                self.continuation_starting = false;
                self.continue_parent(out);
            }
            // compact/start returns an empty acknowledgement. The turn id arrives in turn/started.
            Pending::CompactStart
            | Pending::TurnInterrupt
            | Pending::ChildResume(_)
            | Pending::Steer => {}
        }
    }

    fn steer_reply(&mut self, reply: Result<Value, RpcError>, out: &mut Output) {
        let thread_id = self.thread_id.clone().unwrap_or_default();
        let Some(wire) = &mut self.wire else {
            return;
        };
        let Some(sent) = wire.steering.take() else {
            return;
        };
        if self.interrupt_requested {
            return;
        }
        let accepted = reply
            .as_ref()
            .is_ok_and(|value| value["turnId"].as_str() == Some(sent.expected_turn_id.as_str()));
        if !accepted {
            wire.refused_context_version = sent.context_version;
            warn!(thread_id, "Checklist steer refused");
        } else if sent.context_version == Some(wire.context_version) {
            wire.context_dirty = false;
        }
        if sent
            .context_version
            .is_some_and(|version| version != wire.context_version)
        {
            self.deliver_context(out);
        }
    }

    fn route(&mut self, frame: &ServerNotification, now: Timestamp, out: &mut Output) {
        if matches!(view::event(frame), Event::RateLimitsUpdated(_)) {
            self.normalizer.apply(frame, false, now);
            return;
        }
        let Some(root) = self.thread_id.clone() else {
            if let Some(wire) = &mut self.wire {
                wire.tracker.accept(frame);
            }
            return;
        };
        if view::thread_id(frame) != Some(root.as_str()) {
            if let Some(wire) = &mut self.wire {
                wire.tracker.accept(frame);
            }
            let idle = self.awaiting_parent();
            let events = self.tasks.apply(&root, frame, idle, false, now);
            if !events.is_empty() {
                out.events.extend(events);
                self.continue_parent(out);
            }
            return;
        }
        if matches!(view::event(frame), Event::ThreadStarted(_)) {
            if let Some(wire) = &mut self.wire {
                wire.tracker.accept(frame);
            }
        } else {
            let Some(frame_turn) = view::turn_id(frame) else {
                return;
            };
            if let Event::TurnStarted(params) = view::event(frame)
                && self.turn_id.is_none()
                && !self.parent_idle
                && self.turn_start_pending
                && !self.old_turns.contains(frame_turn)
                && params
                    .turn
                    .root_turn_id
                    .as_deref()
                    .is_none_or(|root_turn| root_turn == frame_turn)
            {
                self.bind_turn(frame_turn, out);
            }
            // the Checklist sees the frame after a follow-up turn is bound to its root
            self.observe_compaction(frame, frame_turn, out);
            if self.old_turns.contains(frame_turn) || self.turn_id.as_deref() != Some(frame_turn) {
                return;
            }
        }
        if let ServerNotification::Variant22 { params, .. } = frame {
            let u = &params.token_usage;
            let last = &u.last;
            if self.last_total != Some(u.total.total_tokens) {
                self.last_total = Some(u.total.total_tokens);
                let prev = self.usage.as_ref();
                let add = |base: Option<u64>, v: i64| {
                    base.unwrap_or_default().checked_add(u64::try_from(v).ok()?)
                };
                let usage = protocol::TurnUsage {
                    input: add(prev.and_then(|p| p.input), last.input_tokens),
                    cached: add(prev.and_then(|p| p.cached), last.cached_input_tokens),
                    output: add(prev.and_then(|p| p.output), last.output_tokens),
                    reasoning: add(prev.and_then(|p| p.reasoning), last.reasoning_output_tokens),
                    context_used: last.total_tokens.try_into().ok(),
                    context_limit: u.model_context_window.and_then(|v| v.try_into().ok()),
                };
                self.usage = Some(usage.clone());
                out.events.push(ProviderEvent::Usage(usage));
            }
            return;
        }
        if let Event::ItemCompleted(p) = view::event(frame)
            && matches!(view::item(&p.item), Item::ContextCompaction { .. })
        {
            out.events
                .push(ProviderEvent::Compacted(protocol::Compaction {
                    before: None,
                    after: None,
                }));
        }
        let idle = self.awaiting_parent();
        out.events
            .extend(self.tasks.collaboration(&root, frame, idle, now));
        if let Event::ItemCompleted(params) = view::event(frame)
            && delegates(&params.item, &root)
        {
            self.observe_delegation(out);
        }
        match view::event(frame) {
            Event::Error(params) if !params.will_retry => {
                let (events, end) = split_end(self.normalizer.apply(frame, false, now));
                out.events.extend(events);
                if !end.is_empty() {
                    self.terminal = Some(end);
                }
            }
            Event::TurnCompleted(_) => {
                let (events, end) = split_end(self.normalizer.apply(frame, false, now));
                out.events.extend(events);
                if let Some(turn_id) = self.turn_id.take() {
                    self.old_turns.insert(turn_id);
                }
                self.tasks.reset_waiting();
                if self.interrupt_requested {
                    self.terminal = Some(vec![ProviderEvent::Interrupted]);
                } else if matches!(end.last(), Some(ProviderEvent::Completed)) {
                    self.parent_idle = true;
                    self.continue_parent(out);
                } else if !end.is_empty() {
                    self.terminal = Some(end);
                }
            }
            _ => out.events.extend(self.normalizer.apply(frame, false, now)),
        }
    }

    fn observe_compaction(
        &mut self,
        frame: &ServerNotification,
        frame_turn: &str,
        out: &mut Output,
    ) {
        let Some(wire) = &mut self.wire else {
            return;
        };
        wire.tracker.accept(frame);
        let compaction_item = match view::event(frame) {
            Event::ItemStarted(params) => Some(&params.item),
            Event::ItemCompleted(params) => Some(&params.item),
            _ => None,
        };
        if compaction_item
            .is_some_and(|item| matches!(view::item(item), Item::ContextCompaction { .. }))
        {
            wire.compacting.insert(frame_turn.to_owned());
            wire.context_version += 1;
            wire.context_dirty = true;
        }
        if let Event::TurnCompleted(_) = view::event(frame)
            && wire.compacting.remove(frame_turn)
            && self.turn_id.as_deref() != Some(frame_turn)
        {
            self.deliver_context(out);
        }
    }

    /// Announces whether the parent waits on subagents, or ends the turn once something decided it.
    fn settle(&mut self, out: &mut Output, now: Timestamp) {
        let end = self
            .request_failure
            .take()
            .map(|message| vec![ProviderEvent::Failed(message)])
            .or_else(|| self.terminal.take());
        if let Some(end) = end {
            if let Some(wire) = &mut self.wire {
                wire.tracker.end_root(&wire.turn_id);
            }
            let last = end.last().expect("an end holds its end event");
            out.events.extend(self.tasks.terminate(last, now));
            out.events.extend(end);
            self.finished = true;
            return;
        }
        let waiting = self.has_children_running();
        if waiting != self.waiting_announced {
            self.waiting_announced = waiting;
            out.events.push(ProviderEvent::WaitingOnTasks(waiting));
        }
    }
}

/// The parent started or finished spawning subagents.
fn delegates(
    item: &codex_app_server::generated::servernotification::ThreadItem,
    root: &str,
) -> bool {
    match view::item(item) {
        Item::SubAgentActivity { kind, .. } => matches!(
            kind,
            codex_app_server::generated::servernotification::SubAgentActivityKind::Started
        ),
        Item::CollabAgentToolCall {
            tool,
            status,
            sender_thread_id,
            receiver_thread_ids,
            ..
        } => {
            *tool == codex_app_server::generated::servernotification::CollabAgentTool::SpawnAgent
                && *status
                    == codex_app_server::generated::servernotification::CollabAgentToolCallStatus::Completed
                && sender_thread_id == root
                && !receiver_thread_ids.is_empty()
        }
        _ => false,
    }
}

fn to_value(params: impl serde::Serialize) -> Value {
    serde_json::to_value(params).expect("generated params serialize")
}

/// Splits the end events off the end of a normalizer's output.
fn split_end(mut events: Vec<ProviderEvent>) -> (Vec<ProviderEvent>, Vec<ProviderEvent>) {
    let is_end = |event: &ProviderEvent| {
        matches!(
            event,
            ProviderEvent::Completed | ProviderEvent::Interrupted | ProviderEvent::Failed(_)
        )
    };
    let mut end = Vec::new();
    if events.last().is_some_and(is_end) {
        end.extend(events.pop());
        if let Some(limit) =
            events.pop_if(|event| matches!(event, ProviderEvent::UsageLimit { .. }))
        {
            end.insert(0, limit);
        }
    }
    (events, end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TaskUpdate;
    use protocol::TaskStatus;

    const NOW: Timestamp = Timestamp::UNIX_EPOCH;
    const SPAWN: &str = r#"{"method":"item/completed","params":{"threadId":"root","turnId":"parent-turn","item":{"type":"collabAgentToolCall","id":"spawn","tool":"spawnAgent","senderThreadId":"root","receiverThreadIds":["child"],"status":"completed","prompt":"Inspect source","agentsStates":{"child":{"status":"running","message":null}}},"completedAtMs":1795992600000}}"#;
    const ROOT_COMPLETED: &str = r#"{"method":"turn/completed","params":{"threadId":"root","turn":{"id":"parent-turn","status":"completed","error":null,"items":[]}}}"#;
    const CHILD_ANSWER: &str = r#"{"method":"item/completed","params":{"threadId":"child","turnId":"child-turn","item":{"type":"agentMessage","id":"answer","text":"Inspected source"},"completedAtMs":1795992600000}}"#;
    const CHILD_COMPLETED: &str = r#"{"method":"turn/completed","params":{"threadId":"child","turn":{"id":"child-turn","status":"completed","error":null,"items":[]}}}"#;

    fn frame(json: &str) -> ServerNotification {
        serde_json::from_str(json).expect("a valid notification")
    }

    fn requests(out: &Output) -> Vec<(u64, &'static str, &Value)> {
        out.actions
            .iter()
            .filter_map(|action| match action {
                Action::Request(request) => Some((request.tag, request.method, &request.params)),
                Action::Initialized => None,
            })
            .collect()
    }

    fn task_updates(out: &Output) -> Vec<&TaskUpdate> {
        out.events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::TaskUpdated(update) => Some(update),
                _ => None,
            })
            .collect()
    }

    /// A turn that finished its handshake and runs as `parent-turn` on thread `root`.
    fn running_turn() -> CodexTurn {
        let mut turn = CodexTurn::new(
            Launch {
                cwd: "/".into(),
                model_options: Default::default(),
                interaction_mode: Default::default(),
                permission_mode: Default::default(),
                model: "model".into(),
                instructions: None,
                resume: None,
                fork: None,
                input: Vec::new(),
                checklist: None,
            },
            None,
        );
        let out = turn.start();
        let tag = requests(&out)[0].0;
        let out = turn.response(tag, Ok(json!({})), NOW);
        let tag = requests(&out)[0].0;
        let out = turn.response(tag, Ok(json!({"thread": {"id": "root"}})), NOW);
        let tag = requests(&out)[0].0;
        turn.response(tag, Ok(json!({"turn": {"id": "parent-turn"}})), NOW);
        turn
    }

    #[test]
    fn fork_requests_stop_at_the_selected_native_turn() {
        let mut launch = checklist_launch("empty");
        launch.fork = Some(("source".into(), "boundary".into()));
        let mut turn = CodexTurn::new(launch, None);
        let mut out = Output::default();
        turn.connect_thread(&mut out);
        let (_, method, params) = requests(&out)[0];
        assert_eq!(method, "thread/fork");
        assert_eq!(params["threadId"], "source");
        assert_eq!(params["lastTurnId"], "boundary");
    }

    #[test]
    fn compact_acknowledgement_can_precede_the_native_turn() {
        let mut turn = running_turn();
        turn.turn_id = None;
        turn.launch.input = vec![params::text("/compact")];
        turn.pending.insert(80, Pending::Thread);
        let out = turn.response(80, Ok(json!({"thread":{"id":"root"}})), NOW);
        let (tag, method, params) = requests(&out)[0];
        assert_eq!(method, "thread/compact/start");
        assert_eq!(params, &json!({"threadId":"root"}));
        turn.response(tag, Ok(json!({})), NOW);
        turn.notification(&frame(r#"{"method":"turn/started","params":{"threadId":"root","turn":{"id":"parent-turn","status":"inProgress","items":[]}}}"#),NOW);
        assert!(turn.steer_target().is_none());
        let out=turn.notification(&frame(r#"{"method":"item/completed","params":{"threadId":"root","turnId":"parent-turn","item":{"type":"contextCompaction","id":"compact"},"completedAtMs":1795992600000}}"#),NOW);
        assert!(
            out.events
                .iter()
                .any(|e| matches!(e, ProviderEvent::Compacted(_)))
        );
        let out = turn.notification(&frame(ROOT_COMPLETED), NOW);
        assert!(out.events.contains(&ProviderEvent::Completed));
    }

    #[test]
    fn usage_excludes_prior_turns_and_duplicate_reports() {
        let mut turn = running_turn();
        let frame = frame(
            r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"root","turnId":"parent-turn","tokenUsage":{"last":{"inputTokens":100,"cachedInputTokens":10,"outputTokens":40,"reasoningOutputTokens":30,"totalTokens":140},"total":{"inputTokens":300,"cachedInputTokens":20,"outputTokens":90,"reasoningOutputTokens":40,"totalTokens":390},"modelContextWindow":200000}}}"#,
        );
        let out = turn.notification(&frame, NOW);
        assert!(
            matches!(&out.events[..],[ProviderEvent::Usage(u)] if u.input==Some(100) && u.context_used==Some(140) && u.context_limit==Some(200000))
        );
        assert!(turn.notification(&frame, NOW).events.is_empty());
    }

    #[test]
    fn the_parent_waits_on_a_running_subagent_and_wakes_with_its_result() {
        let mut turn = running_turn();
        let out = turn.notification(&frame(SPAWN), NOW);
        assert_eq!(requests(&out)[0].1, "thread/resume");

        let out = turn.notification(&frame(ROOT_COMPLETED), NOW);
        assert!(!turn.finished(), "a running subagent keeps the turn open");
        assert!(out.events.contains(&ProviderEvent::WaitingOnTasks(true)));
        assert!(!out.events.contains(&ProviderEvent::Completed));

        turn.notification(&frame(CHILD_ANSWER), NOW);
        let out = turn.notification(&frame(CHILD_COMPLETED), NOW);
        let wake = requests(&out);
        assert_eq!(wake.len(), 1);
        assert_eq!(wake[0].1, "turn/start");
        assert_eq!(wake[0].2["threadId"], "root");
        let prompt = wake[0].2["input"][0]["text"].as_str().unwrap();
        assert!(
            prompt.starts_with(crate::messages::CODEX_WAKE_PROMPT),
            "{prompt}"
        );
        assert!(prompt.contains(r#""taskId":"child""#), "{prompt}");
        assert!(
            prompt.contains(r#""result":"Inspected source""#),
            "{prompt}"
        );
        assert!(!turn.finished());
    }

    #[test]
    fn the_turn_completes_once_the_woken_parent_finishes_with_no_subagent_left() {
        let mut turn = running_turn();
        turn.notification(&frame(SPAWN), NOW);
        turn.notification(&frame(ROOT_COMPLETED), NOW);
        turn.notification(&frame(CHILD_ANSWER), NOW);
        let out = turn.notification(&frame(CHILD_COMPLETED), NOW);
        let tag = requests(&out)[0].0;
        turn.response(tag, Ok(json!({"turn": {"id": "wake-turn"}})), NOW);
        let out = turn.notification(
            &frame(
                r#"{"method":"turn/completed","params":{"threadId":"root","turn":{"id":"wake-turn","status":"completed","error":null,"items":[]}}}"#,
            ),
            NOW,
        );
        assert!(turn.finished());
        assert_eq!(out.events.last(), Some(&ProviderEvent::Completed));
    }

    #[test]
    fn interrupting_with_a_running_subagent_stops_it_and_sends_no_turn_interrupt() {
        let mut turn = running_turn();
        turn.notification(&frame(SPAWN), NOW);
        let out = turn.interrupt(NOW);
        assert!(
            requests(&out).is_empty(),
            "only killing the process stops subagents"
        );
        assert!(turn.finished());
        let updates = task_updates(&out);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].native_task_id, "child");
        assert_eq!(updates[0].status, TaskStatus::Stopped);
        assert_eq!(out.events.last(), Some(&ProviderEvent::Interrupted));
    }

    #[test]
    fn interrupting_without_subagents_asks_codex_to_interrupt() {
        let mut turn = running_turn();
        let out = turn.interrupt(NOW);
        assert_eq!(requests(&out)[0].1, "turn/interrupt");
        assert!(!turn.finished());
    }

    #[test]
    fn an_interrupt_refused_because_the_turn_already_ended_does_not_fail_it() {
        let mut turn = running_turn();
        let out = turn.interrupt(NOW);
        let (tag, _, _) = requests(&out)[0];
        let refusal = RpcError {
            method: "turn/interrupt".into(),
            code: -32600,
            message: "no active turn".into(),
        };
        let mut events = turn.response(tag, Err(refusal), NOW).events;
        events.extend(turn.notification(&frame(ROOT_COMPLETED), NOW).events);
        assert!(turn.finished());
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, ProviderEvent::Failed(_))),
            "{events:?}"
        );
    }

    fn child_thread(turns: Value) -> Value {
        json!({"thread": {
            "id": "child",
            "source": {"subAgent": {"thread_spawn": {"parent_thread_id": "root", "depth": 1, "agent_path": "/root/child"}}},
            "cliVersion": "0.172.0",
            "createdAt": 1_795_992_569,
            "cwd": "/",
            "ephemeral": false,
            "modelProvider": "openai",
            "preview": "",
            "projectId": null,
            "sessionId": "root",
            "status": {"type": "idle"},
            "turns": turns,
            "updatedAt": 1_795_992_569
        }})
    }

    #[test]
    fn a_child_thread_resume_reply_hydrates_the_turns_it_ran_before_the_subscription() {
        let mut turn = running_turn();
        let out = turn.notification(&frame(SPAWN), NOW);
        let tag = requests(&out)[0].0;
        let reply = child_thread(json!([{
            "id": "child-turn",
            "status": "completed",
            "error": null,
            "items": [{"type": "agentMessage", "id": "answer", "text": "Inspected source"}]
        }]));
        let out = turn.response(tag, Ok(reply), NOW);
        let updates = task_updates(&out);
        let last = updates.last().expect("the child is announced");
        assert_eq!(last.native_task_id, "child");
        assert_eq!(last.status, TaskStatus::Completed);
        assert_eq!(last.summary.as_deref(), Some("Inspected source"));
    }

    #[test]
    fn a_child_thread_resume_reply_for_another_thread_fails_the_subagent() {
        let mut turn = running_turn();
        let out = turn.notification(&frame(SPAWN), NOW);
        let tag = requests(&out)[0].0;
        let mut reply = child_thread(json!([]));
        reply["thread"]["id"] = json!("someone-else");
        let out = turn.response(tag, Ok(reply), NOW);
        let updates = task_updates(&out);
        let last = updates.last().expect("the child is announced");
        assert_eq!(last.status, TaskStatus::Failed);
        assert_eq!(
            last.summary.as_deref(),
            Some(crate::messages::CODEX_SUBAGENT_ATTACH_FAILED)
        );
    }

    fn checklist_state(name: &str) -> protocol::checklist::ChecklistState {
        let samples: Value = serde_json::from_str(include_str!(
            "../../../protocol/testdata/contracts/checklist/checklist-state.json"
        ))
        .unwrap();
        serde_json::from_value(samples[name].clone()).unwrap()
    }

    fn checklist_launch(state: &str) -> Launch {
        Launch {
            cwd: "/".into(),
            model_options: Default::default(),
            interaction_mode: Default::default(),
            permission_mode: Default::default(),
            model: "model".into(),
            instructions: None,
            resume: None,
            fork: None,
            input: Vec::new(),
            checklist: Some(ChecklistTurn {
                turn_id: "turn-1".into(),
                writer_id: "writer-1".into(),
                thread_id: "thread-1".into(),
                thread_title: "Thread".into(),
                thread_instructions: String::new(),
                state: checklist_state(state),
            }),
        }
    }

    #[test]
    fn a_missing_thread_id_reports_an_invalid_session() {
        let mut turn = CodexTurn::new(checklist_launch("empty"), None);
        let start = turn.start();
        let init = turn.response(requests(&start)[0].0, Ok(json!({})), NOW);
        let out = turn.response(requests(&init)[0].0, Ok(json!({"thread": {}})), NOW);
        assert_eq!(
            out.events.last(),
            Some(&ProviderEvent::Failed(
                "The agent sent an invalid session identifier.".into()
            ))
        );
    }

    /// A Checklist turn whose handshake is done up to the `turn/start` request; returns its tag.
    fn checklist_turn_before_start(state: &str) -> (CodexTurn, u64) {
        let mut turn = CodexTurn::new(checklist_launch(state), None);
        let out = turn.start();
        let tag = requests(&out)[0].0;
        let out = turn.response(tag, Ok(json!({})), NOW);
        let tag = requests(&out)[0].0;
        let out = turn.response(tag, Ok(json!({"thread": {"id": "root"}})), NOW);
        let tag = requests(&out)[0].0;
        (turn, tag)
    }

    fn compaction_turn_frames(turn_id: &str) -> [ServerNotification; 2] {
        [
            frame(&format!(
                r#"{{"method":"item/started","params":{{"item":{{"type":"contextCompaction","id":"compact-{turn_id}"}},"turnId":"{turn_id}","threadId":"root","startedAtMs":1795992600000}}}}"#
            )),
            frame(&format!(
                r#"{{"method":"turn/completed","params":{{"threadId":"root","turn":{{"id":"{turn_id}","status":"completed","error":null,"items":[]}}}}}}"#
            )),
        ]
    }

    fn steers(out: &Output) -> Vec<(u64, &Value)> {
        requests(out)
            .into_iter()
            .filter(|(_, method, _)| *method == "turn/steer")
            .map(|(tag, _, params)| (tag, params))
            .collect()
    }

    fn compact(turn: &mut CodexTurn, turn_id: &str) -> Output {
        let [started, completed] = compaction_turn_frames(turn_id);
        turn.notification(&started, NOW);
        turn.notification(&completed, NOW)
    }

    #[test]
    fn a_finished_compaction_turn_steers_the_checklist_back_into_the_running_turn() {
        let (mut turn, tag) = checklist_turn_before_start("active");
        let context = checklist_context(&checklist_state("active"));
        assert!(!context.is_empty());
        let out = turn.response(tag, Ok(json!({"turn": {"id": "parent-turn"}})), NOW);
        assert!(steers(&out).is_empty(), "turn/start already carried it");

        let [started, completed] = compaction_turn_frames("compact-turn");
        let out = turn.notification(&started, NOW);
        assert!(steers(&out).is_empty(), "no steer while compacting");
        let out = turn.notification(&completed, NOW);
        let sent = steers(&out);
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].1,
            &to_value(params::turn_steer(
                "root".into(),
                "parent-turn".into(),
                context
            ))
        );
    }

    #[test]
    fn a_refused_steer_is_not_retried_until_the_next_compaction() {
        let (mut turn, tag) = checklist_turn_before_start("active");
        turn.response(tag, Ok(json!({"turn": {"id": "parent-turn"}})), NOW);
        let out = compact(&mut turn, "compact-1");
        let (steer, _) = steers(&out)[0];

        let refusal = RpcError {
            method: "turn/steer".into(),
            code: -32600,
            message: "no active turn".into(),
        };
        let out = turn.response(steer, Err(refusal), NOW);
        assert!(
            steers(&out).is_empty(),
            "the refused version is not re-sent"
        );
        turn.notification(&frame(SPAWN), NOW);
        turn.notification(&frame(ROOT_COMPLETED), NOW);
        turn.notification(&frame(CHILD_ANSWER), NOW);
        let out = turn.notification(&frame(CHILD_COMPLETED), NOW);
        let (wake, method, _) = requests(&out)[0];
        assert_eq!(method, "turn/start");
        let out = turn.response(wake, Ok(json!({"turn": {"id": "wake-turn"}})), NOW);
        assert!(
            steers(&out).is_empty(),
            "nor when the woken parent starts a turn"
        );

        let (mut turn, tag) = checklist_turn_before_start("active");
        turn.response(tag, Ok(json!({"turn": {"id": "parent-turn"}})), NOW);
        let out = compact(&mut turn, "compact-1");
        let (steer, _) = steers(&out)[0];
        let out = turn.response(steer, Ok(json!({"turnId": "another-turn"})), NOW);
        assert!(
            steers(&out).is_empty(),
            "a reply for another turn is a refusal"
        );
        let out = compact(&mut turn, "compact-2");
        assert_eq!(steers(&out).len(), 1, "a newer compaction is delivered");
    }

    #[test]
    fn a_compaction_during_a_steer_is_delivered_once_the_older_steer_answers() {
        let (mut turn, tag) = checklist_turn_before_start("active");
        turn.response(tag, Ok(json!({"turn": {"id": "parent-turn"}})), NOW);
        let out = compact(&mut turn, "compact-1");
        let (first, _) = steers(&out)[0];
        let out = compact(&mut turn, "compact-2");
        assert!(steers(&out).is_empty(), "one steer in flight at a time");

        let out = turn.response(first, Ok(json!({"turnId": "parent-turn"})), NOW);
        let retry = steers(&out);
        assert_eq!(retry.len(), 1, "the newer context goes out");
        let out = turn.response(retry[0].0, Ok(json!({"turnId": "parent-turn"})), NOW);
        assert!(steers(&out).is_empty(), "the current version is delivered");
    }

    #[test]
    fn delegating_before_turn_start_answers_reminds_the_model_once_the_turn_is_accepted() {
        let (mut turn, tag) = checklist_turn_before_start("empty");
        turn.notification(
            &frame(
                r#"{"method":"turn/started","params":{"threadId":"root","turn":{"id":"parent-turn","rootTurnId":"parent-turn","items":[],"itemsView":"notLoaded","status":"inProgress","error":null,"startedAt":1795992576,"completedAt":null,"durationMs":null}}}"#,
            ),
            NOW,
        );
        let out = turn.notification(&frame(SPAWN), NOW);
        assert!(steers(&out).is_empty(), "the turn is not accepted yet");

        let out = turn.response(tag, Ok(json!({"turn": {"id": "parent-turn"}})), NOW);
        let sent = steers(&out);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1["input"][0]["text"], MISSING_CHECKLIST_REMINDER);
        assert_eq!(sent[0].1["expectedTurnId"], "parent-turn");

        turn.response(sent[0].0, Ok(json!({"turnId": "parent-turn"})), NOW);
        let out = turn.notification(&frame(SPAWN), NOW);
        assert!(steers(&out).is_empty(), "one reminder per turn");
    }
}
