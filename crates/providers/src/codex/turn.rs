use super::{normalize::CodexNormalizer, tasks::CodexTasks};
use crate::{
    ProviderEvent,
    messages::{
        CODEX_DIFFERENT_TURN_ID, CODEX_SUBAGENT_ATTACH_FAILED, FAILED_TO_RUN_TURN,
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
    view::{self, Event},
};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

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
    pub model: String,
    pub instructions: Option<String>,
    /// the Codex thread to continue; `None` starts one
    pub resume: Option<String>,
    pub input: Vec<UserInput>,
}

enum Pending {
    Initialize,
    Thread,
    TurnStart,
    TurnInterrupt,
    /// a subagent's thread, resumed to read the turns it ran before we subscribed
    ChildResume(String),
}

/// One Codex turn from handshake to end, as a state machine: the driver feeds it replies and
/// notifications and sends the actions it returns. A turn can outlive its first `turn/start`,
/// because the parent thread wakes again when its subagents finish.
pub(super) struct CodexTurn {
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
}

impl CodexTurn {
    pub fn new(launch: Launch, usage_resets_at: Option<Timestamp>) -> Self {
        let mut normalizer = CodexNormalizer::root();
        normalizer.set_usage_resets_at(usage_resets_at);
        Self {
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
        }
    }

    pub fn finished(&self) -> bool {
        self.finished
    }

    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    pub fn usage_resets_at(&self) -> Option<Timestamp> {
        self.normalizer.usage_resets_at()
    }

    pub fn start(&mut self) -> Output {
        let mut out = Output::default();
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
        out
    }

    pub fn notification(&mut self, frame: &ServerNotification, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.finished {
            return out;
        }
        self.route(frame, now, &mut out);
        self.subscribe(&mut out);
        self.settle(&mut out, now);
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
        if self.request_failure.is_none() && self.terminal.is_none() {
            if self.tasks.active() || self.awaiting_parent() || self.tasks.has_children() {
                self.terminal = Some(vec![ProviderEvent::Interrupted]);
            } else {
                self.send_interrupt(&mut out);
            }
        }
        self.settle(&mut out, now);
        out
    }

    /// Ends the turn with a failure the driver found, such as a stall or an exit.
    pub fn fail(&mut self, message: String, now: Timestamp) -> Output {
        let mut out = Output::default();
        if !self.finished {
            self.terminal
                .get_or_insert_with(|| vec![ProviderEvent::Failed(message)]);
            self.settle(&mut out, now);
        }
        out
    }

    fn awaiting_parent(&self) -> bool {
        self.turn_id.is_none() && (self.parent_idle || self.continuation_starting)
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
                to_value(params::turn_start(thread_id, vec![params::text(prompt)])),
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
                let launch = &self.launch;
                let (cwd, model, instructions) = (
                    launch.cwd.clone(),
                    launch.model.clone(),
                    launch.instructions.clone(),
                );
                match launch.resume.clone() {
                    Some(thread_id) => self.request(
                        out,
                        "thread/resume",
                        Pending::Thread,
                        to_value(params::thread_resume(
                            thread_id,
                            cwd,
                            model,
                            instructions,
                            None,
                        )),
                    ),
                    None => self.request(
                        out,
                        "thread/start",
                        Pending::Thread,
                        to_value(params::thread_start(cwd, model, instructions, None)),
                    ),
                }
            }
            Pending::Thread => {
                let Some(thread_id) = value["thread"]["id"].as_str().map(str::to_owned) else {
                    self.request_failure = Some(FAILED_TO_RUN_TURN.to_owned());
                    return;
                };
                out.events.extend(self.normalizer.bind_session(&thread_id));
                self.thread_id = Some(thread_id.clone());
                if self.interrupt_requested {
                    self.terminal = Some(vec![ProviderEvent::Interrupted]);
                    return;
                }
                self.turn_start_pending = true;
                let input = std::mem::take(&mut self.launch.input);
                self.request(
                    out,
                    "turn/start",
                    Pending::TurnStart,
                    to_value(params::turn_start(thread_id, input)),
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
                    self.bind_turn(turn_id, out);
                }
                self.continuation_starting = false;
                self.continue_parent(out);
            }
            Pending::TurnInterrupt | Pending::ChildResume(_) => {}
        }
    }

    fn route(&mut self, frame: &ServerNotification, now: Timestamp, out: &mut Output) {
        if matches!(view::event(frame), Event::RateLimitsUpdated(_)) {
            self.normalizer.apply(frame, false, now);
            return;
        }
        let Some(root) = self.thread_id.clone() else {
            return;
        };
        if view::thread_id(frame) != Some(root.as_str()) {
            let idle = self.awaiting_parent();
            let events = self.tasks.apply(&root, frame, idle, false, now);
            if !events.is_empty() {
                out.events.extend(events);
                self.continue_parent(out);
            }
            return;
        }
        if !matches!(view::event(frame), Event::ThreadStarted(_)) {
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
            if self.old_turns.contains(frame_turn) || self.turn_id.as_deref() != Some(frame_turn) {
                return;
            }
        }
        let idle = self.awaiting_parent();
        out.events
            .extend(self.tasks.collaboration(&root, frame, idle, now));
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

    /// Announces whether the parent waits on subagents, or ends the turn once something decided it.
    fn settle(&mut self, out: &mut Output, now: Timestamp) {
        let end = self
            .request_failure
            .take()
            .map(|message| vec![ProviderEvent::Failed(message)])
            .or_else(|| self.terminal.take());
        if let Some(end) = end {
            let last = end.last().expect("an end holds its end event");
            out.events.extend(self.tasks.terminate(last, now));
            out.events.extend(end);
            self.finished = true;
            return;
        }
        let waiting = self.tasks.active() && (self.parent_idle || self.tasks.waiting());
        if waiting != self.waiting_announced {
            self.waiting_announced = waiting;
            out.events.push(ProviderEvent::WaitingOnTasks(waiting));
        }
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
                model: "model".into(),
                instructions: None,
                resume: None,
                input: Vec::new(),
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
}
