use crate::checklist::{
    claude::ClaudeChecklist,
    instructions::{
        MISSING_CHECKLIST_REMINDER, Reminder, checklist_context, checklist_instructions,
    },
    projection::Projection,
};
use crate::{
    ChecklistTurn, ProcessIdentity, Prompt, Provider, ProviderEvent, Session, SessionConfig,
    messages::{AGENT_EXITED, AGENT_OVERSIZED_FRAME, AGENT_STOPPED_RESPONDING, FAILED_TO_RUN_TURN},
    questions::{
        self, AskHandler, AskReply, AskRequest, DISMISSED_MESSAGE, QUESTION_INVALID,
        QUESTIONS_UNAVAILABLE, UNANSWERED_CAPABILITY,
    },
    skills::{self, CLAUDE_ROOT},
};
use claude_agent_sdk::{
    CanUseTool, Error, HookEvent, HookMatcher, Message, Options, PermissionMode, PermissionResult,
    Query, ToolPermissionContext, UserMessage, hooks::HookCallback, message::SystemMessage,
};
use futures::{
    FutureExt as _, StreamExt as _,
    future::BoxFuture,
    stream::{self, BoxStream},
};
use normalize::ClaudeNormalizer;
use protocol::checklist::ChecklistState;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

pub mod normalize;
mod prompt;
mod routes;

const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const STDERR_LINES: usize = 20;
const STDERR_LINE_CHARS: usize = 16 * 1024;
const STDERR_TAIL_CHARS: usize = 2_000;

fn key_entry(root: &std::path::Path) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new("Vekktor Claude API key", &root.to_string_lossy())
}

pub async fn api_key(root: PathBuf) -> Option<String> {
    tokio::task::spawn_blocking(move || key_entry(&root)?.get_password())
        .await
        .ok()?
        .ok()
}

pub async fn change_key(root: PathBuf, key: Option<String>) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || {
        let entry = key_entry(&root)?;
        match key {
            Some(value) => entry.set_password(&value),
            None => match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                other => other,
            },
        }
    })
    .await??;
    Ok(())
}

pub struct ClaudeProvider {
    pub bin: PathBuf,
    /// how long the CLI may stay silent during a turn
    pub stall: Duration,
    /// where `.claude/skills` is looked up; `None` is `$HOME`
    pub home: Option<PathBuf>,
}

impl ClaudeProvider {
    pub const STALL: Duration = Duration::from_secs(900);

    pub fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            stall: Self::STALL,
            home: None,
        }
    }
}

impl Provider for ClaudeProvider {
    fn kind(&self) -> protocol::Provider {
        protocol::Provider::Claude
    }

    fn open(&self, config: SessionConfig) -> BoxFuture<'static, anyhow::Result<Box<dyn Session>>> {
        let bin = self.bin.clone();
        let stall = self.stall;
        let home = self.home.clone();
        let skills_root = self
            .home
            .clone()
            .or_else(platform::user_home)
            .map(|home| home.join(CLAUDE_ROOT));
        async move {
            let mut session = ClaudeSession::open(
                bin.clone(),
                stall,
                skills_root.clone(),
                home.clone(),
                config.clone(),
            )
            .await?;
            if session.query.is_none()
                && config.permission_mode == protocol::PermissionMode::FullAccess
                && config.interaction_mode != protocol::InteractionMode::Plan
                && bypass_refused(&stderr_tail_or(&session.stderr, ""))
            {
                Box::new(session).close().await;
                tracing::warn!(
                    "Claude refused full access at startup, retrying with supervised permissions"
                );
                let mut supervised = config;
                supervised.permission_mode = protocol::PermissionMode::Supervised;
                session = ClaudeSession::open(bin, stall, skills_root, home, supervised).await?;
            }
            Ok(Box::new(session) as Box<dyn Session>)
        }
        .boxed()
    }
}

type Messages = BoxStream<'static, claude_agent_sdk::Result<Message>>;
type StderrTail = Arc<Mutex<VecDeque<String>>>;

/// What the checklist hooks read of the turn that streams: the CLI calls them out of band.
struct HookTurn {
    turn_id: String,
    state: ChecklistState,
    thread_instructions: String,
    reminder: Reminder,
}

type HookTurnSlot = Arc<Mutex<Option<HookTurn>>>;

const ASK_USER_QUESTION: &str = "AskUserQuestion";

/// What `can_use_tool` reads of the turn that streams: the CLI calls it out of band.
#[derive(Default)]
struct Questions {
    planning: bool,
    plan: Mutex<Option<String>>,
    handler: Mutex<Option<Arc<dyn AskHandler>>>,
    /// questions the handler has not answered yet; the CLI is silent while it waits
    open: AtomicUsize,
    /// from the latest `system/init`
    capabilities: Mutex<Vec<String>>,
}

impl Questions {
    fn clear_handler(&self) {
        *self.handler.lock().expect("questions lock") = None;
        *self.plan.lock().expect("plan lock") = None;
    }
}

/// Counts a question as open until it is dropped, including when the request is cancelled.
struct OpenQuestion<'a>(&'a AtomicUsize);

impl<'a> OpenQuestion<'a> {
    fn new(open: &'a AtomicUsize) -> Self {
        open.fetch_add(1, Ordering::SeqCst);
        Self(open)
    }
}

impl Drop for OpenQuestion<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct ClaudeSession {
    hook_turn: HookTurnSlot,
    questions: Arc<Questions>,
    /// `None` when the CLI exited before it answered `initialize`
    query: Option<Query>,
    routes: Arc<Mutex<routes::Routes>>,
    first: Mutex<Option<Messages>>,
    shared: Arc<Shared>,
    stderr: StderrTail,
    temp_dirs: Arc<Mutex<Vec<PathBuf>>>,
    stall: Duration,
    skills_root: Option<PathBuf>,
}

struct Shared {
    reusable: AtomicBool,
    turn: Mutex<Option<Arc<TurnControl>>>,
}

/// What `interrupt()` needs to reach the turn that is streaming.
struct TurnControl {
    stop: Notify,
    has_tasks: AtomicBool,
    interrupted: AtomicBool,
    group: Arc<platform::ProcessGroup>,
}

impl ClaudeSession {
    async fn open(
        bin: PathBuf,
        stall: Duration,
        skills_root: Option<PathBuf>,
        home: Option<PathBuf>,
        config: SessionConfig,
    ) -> anyhow::Result<Self> {
        let stderr = StderrTail::default();
        let temp_dirs = Arc::new(Mutex::new(Vec::new()));
        let wrap_dirs = Arc::clone(&temp_dirs);
        let (sandbox, policy, cwd) = (
            Arc::clone(&config.sandbox),
            config.policy.clone(),
            config.cwd.clone(),
        );
        let ring = Arc::clone(&stderr);
        let hook_turn = HookTurnSlot::default();
        let planning = config.interaction_mode == protocol::InteractionMode::Plan;
        let questions = Arc::new(Questions {
            planning,
            ..Default::default()
        });
        let selected = config.model_options;
        let model = if selected.context_tokens == Some(1_000_000) && !config.model.ends_with("[1m]")
        {
            format!("{}[1m]", config.model)
        } else {
            config.model
        };
        let mut servers = serde_json::Map::new();
        for (name, url) in std::iter::once(("vekktor", config.mcp.url.clone())).chain(
            config
                .mcp
                .servers
                .iter()
                .map(|name| (name.as_str(), format!("{}/up/{name}", config.mcp.url))),
        ) {
            servers.insert(name.to_owned(),serde_json::json!({"type":"http","url":url,"headers":{"Authorization":"Bearer ${VKTR_MCP_BEARER}"}}));
        }
        let mut options = Options {
            cli_path: bin,
            cwd: config.cwd,
            model: Some(model),
            resume: config.resume,
            fork: config.fork,
            append_system_prompt: (!config.instructions.is_empty()).then_some(config.instructions),
            mcp_config: Some(serde_json::json!({"mcpServers":servers})),
            hooks: checklist_hooks(&hook_turn),
            can_use_tool: Some(can_use_tool(&questions)),
            // without the first, the first request goes out before the MCP servers connect and
            // Claude Code reports them as disconnected
            env: [
                ("MCP_CONNECTION_NONBLOCKING", "0"),
                ("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"),
            ]
            .map(|(name, value)| (name.into(), value.into()))
            .into(),
            wrap: Some(Box::new(move |program, mut args| {
                let mut settings = serde_json::Map::new();
                if let Some(effort) = &selected.effort {
                    args.push(format!("--effort={effort}").into());
                }
                if let Some(fast) = selected.fast {
                    settings.insert("fastMode".into(), json!(fast));
                }
                if let Some(thinking) = selected.thinking {
                    settings.insert("alwaysThinkingEnabled".into(), json!(thinking));
                }
                if selected.thinking != Some(false) {
                    args.push("--thinking-display=summarized".into());
                }
                if !settings.is_empty() {
                    args.push("--settings".into());
                    args.push(Value::Object(settings).to_string().into());
                }
                let wrapped = sandbox.wrap(&program, &args, &cwd, &policy)?;
                if let Some(dir) = wrapped.temp_dir {
                    wrap_dirs.lock().expect("temp dirs lock").push(dir);
                }
                Ok(claude_agent_sdk::WrappedCli {
                    program: wrapped.program,
                    args: wrapped.args,
                    env_remove: wrapped.env_remove,
                })
            })),
            permission_mode: Some(if planning {
                PermissionMode::Plan
            } else {
                match config.permission_mode {
                    protocol::PermissionMode::Supervised => PermissionMode::Default,
                    protocol::PermissionMode::AutoAcceptEdits => PermissionMode::AcceptEdits,
                    protocol::PermissionMode::Auto => PermissionMode::Auto,
                    protocol::PermissionMode::FullAccess => PermissionMode::BypassPermissions,
                }
            }),
            forward_subagent_text: true,
            max_buffer_size: MAX_FRAME_BYTES,
            stderr: Some(Arc::new(move |line| {
                let mut lines = ring.lock().expect("stderr lock");
                lines.push_back(protocol::text::last_chars(line, STDERR_LINE_CHARS));
                if lines.len() > STDERR_LINES {
                    lines.pop_front();
                }
            })),
        };

        options
            .env
            .push(("VKTR_MCP_BEARER".into(), config.mcp.bearer.into()));
        if let Some(home) = home {
            if let Some(key) = api_key(home.clone()).await {
                options.env.push(("ANTHROPIC_API_KEY".into(), key.into()));
            }
            options
                .env
                .extend(crate::home_env(protocol::Provider::Claude, &home));
        }
        let (query, messages) = match Query::start(options).await {
            Ok(query) => {
                let messages = query.messages().boxed();
                (Some(query), messages)
            }
            // the CLI died at start; the turn then fails with the CLI's own stderr
            Err(Error::ProcessExited { .. }) => (None, stream::empty().boxed()),
            Err(error) => return Err(error.into()),
        };
        let routes = routes::Routes::start(messages);
        let first = Some(routes.lock().expect("Claude routes").subscribe());
        Ok(Self {
            hook_turn,
            questions,
            shared: Arc::new(Shared {
                reusable: AtomicBool::new(query.is_some()),
                turn: Mutex::new(None),
            }),
            query,
            routes,
            first: Mutex::new(first),
            stderr,
            temp_dirs,
            stall,
            skills_root,
        })
    }

    /// The skills scan reads the disk, so it runs off the async threads.
    async fn build_user_message(
        &self,
        prompt: Prompt,
        context: String,
    ) -> Result<Result<UserMessage, &'static str>, tokio::task::JoinError> {
        let skills_root = self.skills_root.clone();
        tokio::task::spawn_blocking(move || {
            let skills = skills_root
                .map(|root| skills::scan(&root))
                .unwrap_or_default();
            prompt::user_message(&prompt, &skills, &context)
        })
        .await
    }

    fn failed_stream(&self, message: String) -> BoxStream<'static, ProviderEvent> {
        stream::iter([ProviderEvent::Failed(message)]).boxed()
    }
}

impl Session for ClaudeSession {
    fn send(
        &mut self,
        prompt: Prompt,
    ) -> BoxFuture<'_, anyhow::Result<BoxStream<'static, ProviderEvent>>> {
        async move {
            let Some(query) = &self.query else {
                return Ok(self.failed_stream(stderr_tail_or(&self.stderr, AGENT_EXITED)));
            };
            let context = prompt
                .checklist
                .as_ref()
                .map(|turn| checklist_context(&turn.state))
                .unwrap_or_default();
            let checklist_turn = prompt.checklist.clone();
            *self.questions.handler.lock().expect("questions lock") = prompt.questions.clone();
            let built = self.build_user_message(prompt, context).await?;
            let message = match built {
                Ok(message) => message,
                Err(failure) => return Ok(self.failed_stream(failure.to_owned())),
            };
            let messages = self
                .first
                .get_mut()
                .expect("first Claude stream")
                .take()
                .unwrap_or_else(|| self.routes.lock().expect("Claude routes").subscribe());
            if let Err(error) = query.send(message).await {
                self.shared.reusable.store(false, Ordering::SeqCst);
                let failure = match error {
                    Error::ProcessExited { .. } => stderr_tail_or(&self.stderr, AGENT_EXITED),
                    _ => FAILED_TO_RUN_TURN.to_owned(),
                };
                return Ok(self.failed_stream(failure));
            }
            let control = Arc::new(TurnControl {
                stop: Notify::new(),
                has_tasks: AtomicBool::new(false),
                interrupted: AtomicBool::new(false),
                group: query.process_group(),
            });
            *self.shared.turn.lock().expect("turn lock") = Some(Arc::clone(&control));
            let checklist = checklist_turn
                .map(|checklist_turn| TurnChecklist::start(checklist_turn, &self.hook_turn));
            let turn = Turn {
                checklist,
                messages,
                routes: self.routes.clone(),
                detached: false,
                normalizer: ClaudeNormalizer::new(),
                pending: VecDeque::new(),
                done: false,
                stall: self.stall,
                control,
                shared: Arc::clone(&self.shared),
                stderr: Arc::clone(&self.stderr),
                questions: Arc::clone(&self.questions),
            };
            Ok(stream::unfold(turn, |mut turn| async move {
                loop {
                    if let Some(event) = turn.pending.pop_front() {
                        return Some((event, turn));
                    }
                    if turn.done {
                        return None;
                    }
                    turn.advance().await;
                }
            })
            .boxed())
        }
        .boxed()
    }

    fn task_control(&self) -> crate::StopTasks {
        let stop = Arc::new(self.query.as_ref().map(Query::task_stopper));
        Box::new(move |ids| {
            let stop = stop.clone();
            async move {
                let stop = stop
                    .as_ref()
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Claude session ended"))?;
                for id in ids {
                    stop(id).await?;
                }
                Ok(())
            }
            .boxed()
        })
    }

    fn stop_background(&mut self, ids: Vec<String>) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            let query = self
                .query
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Claude session ended"))?;
            for id in ids {
                query.stop_task(&id).await?;
            }
            Ok(())
        }
        .boxed()
    }

    fn interrupt(&mut self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            let turn = self.shared.turn.lock().expect("turn lock").clone();
            if let Some(turn) = &turn {
                turn.interrupted.store(true, Ordering::SeqCst);
            }
            if let Some(turn) = turn
                && turn.has_tasks.load(Ordering::SeqCst)
            {
                // an interrupt request would stop only the foreground work, so subagents keep
                // running; the lineage goes with its process group
                self.shared.reusable.store(false, Ordering::SeqCst);
                turn.group.kill().ok();
                turn.stop.notify_one();
                return Ok(());
            }
            match &self.query {
                Some(query) => Ok(query.interrupt().await?),
                None => Ok(()),
            }
        }
        .boxed()
    }

    fn steer(&mut self, prompt: Prompt) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            let Some(query) = &self.query else {
                anyhow::bail!("the agent has exited");
            };
            // between turns the CLI would start a reply nobody reads
            if self.shared.turn.lock().expect("turn lock").is_none() {
                anyhow::bail!("no reply is streaming");
            }
            let message = self
                .build_user_message(prompt, String::new())
                .await?
                .map_err(anyhow::Error::msg)?;
            // the CLI may have written its result before this lands, leaving a reply on the
            // pipe that the next turn would read as its own
            self.shared.reusable.store(false, Ordering::SeqCst);
            Ok(query.send(message).await?)
        }
        .boxed()
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        async move {
            let session = *self;
            if let Some(query) = session.query {
                query.close().await;
            }
            let dirs = std::mem::take(&mut *session.temp_dirs.lock().expect("temp dirs lock"));
            for dir in dirs {
                remove_dir(&dir).await;
            }
        }
        .boxed()
    }

    fn is_reusable(&self) -> bool {
        self.shared.reusable.load(Ordering::SeqCst)
            && self
                .query
                .as_ref()
                .is_some_and(|query| query.pid().is_some())
    }

    fn process_group_id(&self) -> Option<ProcessIdentity> {
        self.query.as_ref()?.process_group().identity()
    }
}

/// One turn's stream: pulls frames until the turn ends, the CLI goes silent past `stall`, or
/// `interrupt()` stops the lineage.
struct Turn {
    checklist: Option<TurnChecklist>,
    messages: Messages,
    routes: Arc<Mutex<routes::Routes>>,
    detached: bool,
    normalizer: ClaudeNormalizer,
    pending: VecDeque<ProviderEvent>,
    done: bool,
    stall: Duration,
    control: Arc<TurnControl>,
    shared: Arc<Shared>,
    stderr: StderrTail,
    questions: Arc<Questions>,
}

enum Step {
    Stopped,
    Silent,
    Frame(Option<claude_agent_sdk::Result<Message>>),
}

impl Turn {
    async fn advance(&mut self) {
        if self.control.interrupted.load(Ordering::SeqCst)
            && let Some(checklist) = &mut self.checklist
        {
            checklist.interrupt();
        }
        let step = tokio::select! {
            biased;
            () = self.control.stop.notified() => Step::Stopped,
            frame = timeout(self.stall, self.messages.next()) => match frame {
                Ok(frame) => Step::Frame(frame),
                Err(_) => Step::Silent,
            },
        };
        let now = jiff::Timestamp::now();
        if !self.detached
            && let Some(plan) = self.questions.plan.lock().expect("plan lock").take()
        {
            self.pending.push_back(ProviderEvent::Plan(plan));
        }
        match step {
            Step::Stopped => {
                if let Some(checklist) = &mut self.checklist {
                    checklist.interrupt();
                }
                self.finish(ProviderEvent::Interrupted, false);
            }
            // the CLI waits on the user's answer, so its silence is not a stall
            Step::Silent if self.detached || self.questions.open.load(Ordering::SeqCst) > 0 => {}
            Step::Silent => {
                self.control.group.kill().ok();
                self.finish(
                    ProviderEvent::Failed(AGENT_STOPPED_RESPONDING.to_owned()),
                    false,
                );
            }
            Step::Frame(None | Some(Err(Error::ProcessExited { .. }))) => {
                let failure = stderr_tail_or(&self.stderr, AGENT_EXITED);
                self.finish(ProviderEvent::Failed(failure), false);
            }
            Step::Frame(Some(Err(Error::OversizedFrame { .. }))) => {
                self.finish(
                    ProviderEvent::Failed(AGENT_OVERSIZED_FRAME.to_owned()),
                    false,
                );
            }
            Step::Frame(Some(Err(Error::Json { line, source }))) => {
                tracing::warn!(%source, bytes = line.len(), "invalid frame");
            }
            Step::Frame(Some(Err(_))) => {
                let failure = stderr_tail_or(&self.stderr, AGENT_EXITED);
                self.finish(ProviderEvent::Failed(failure), false);
            }
            Step::Frame(Some(Ok(mut message))) => {
                // Claude can report the exit code in a notification just after the terminal patch.
                if self.detached
                    && let Message::System(SystemMessage::TaskUpdated(patch)) = &message
                    && matches!(patch.patch.status.as_deref(), Some("completed" | "failed"))
                    && let Ok(Some(next)) =
                        timeout(Duration::from_millis(200), self.messages.next()).await
                {
                    match next {
                        Ok(Message::System(SystemMessage::TaskNotification(note)))
                            if note.task_id == patch.task_id =>
                        {
                            message = Message::System(SystemMessage::TaskNotification(note));
                        }
                        frame => {
                            let rest =
                                std::mem::replace(&mut self.messages, stream::empty().boxed());
                            self.messages = stream::iter([frame]).chain(rest).boxed();
                        }
                    }
                }
                if let Message::System(SystemMessage::Init(init)) = &message {
                    *self
                        .questions
                        .capabilities
                        .lock()
                        .expect("capabilities lock") = init.capabilities.clone();
                }
                let had_tasks = self.normalizer.has_tasks();
                if let Some(checklist) = &mut self.checklist {
                    let updates = checklist.accept(&message);
                    self.pending.extend(updates);
                }
                let mut events = self.normalizer.apply(&message, now);
                if let Message::Assistant(frame) = &message
                    && frame.parent_tool_use_id.is_none()
                    && frame.agent_id.is_none()
                    && let Some(id) = &frame.uuid
                {
                    events.push(ProviderEvent::ReplyId(id.clone()));
                }
                self.control
                    .has_tasks
                    .store(self.normalizer.has_tasks(), Ordering::SeqCst);
                let ended = events.last().is_some_and(is_end);
                if ended {
                    let end = events.pop().expect("an ended turn has an end event");
                    let reusable = matches!(end, ProviderEvent::Completed) || !had_tasks;
                    // UsageLimit must stay directly in front of Failed
                    let limit =
                        events.pop_if(|event| matches!(event, ProviderEvent::UsageLimit { .. }));
                    events.extend(self.normalizer.terminate(&end, now));
                    events.extend(limit);
                    events.push(end);
                    self.close_turn(reusable);
                }
                if !self.detached
                    && !ended
                    && events.contains(&ProviderEvent::WaitingOnTasks(true))
                    && self.normalizer.background_ids().next().is_some()
                {
                    self.routes
                        .lock()
                        .expect("Claude routes")
                        .detach(self.normalizer.background_ids());
                    self.close_turn(true);
                    self.checklist = None;
                    self.detached = true;
                    self.done = false;
                }
                if self.detached && self.normalizer.background_ids().next().is_none() {
                    self.done = true;
                }
                self.pending.extend(events);
            }
        }
    }

    fn finish(&mut self, end: ProviderEvent, reusable: bool) {
        let now = jiff::Timestamp::now();
        self.pending.extend(self.normalizer.terminate(&end, now));
        self.pending.push_back(end);
        self.close_turn(reusable);
    }

    fn close_turn(&mut self, reusable: bool) {
        self.done = true;
        if self.detached {
            return;
        }
        if !reusable {
            self.shared.reusable.store(false, Ordering::SeqCst);
        }
        *self.shared.turn.lock().expect("turn lock") = None;
        self.questions.clear_handler();
        if let Some(checklist) = &mut self.checklist {
            checklist.end();
        }
    }
}

impl Drop for Turn {
    // a stream dropped before its turn ended leaves the CLI mid-turn
    fn drop(&mut self) {
        if !self.done && !self.detached {
            self.shared.reusable.store(false, Ordering::SeqCst);
            *self.shared.turn.lock().expect("turn lock") = None;
            self.questions.clear_handler();
            if let Some(checklist) = &mut self.checklist {
                checklist.end();
            }
        }
    }
}

fn can_use_tool(questions: &Arc<Questions>) -> CanUseTool {
    let questions = Arc::clone(questions);
    Arc::new(move |tool_name, input, context| {
        let questions = Arc::clone(&questions);
        async move { decide(&questions, tool_name, input, context).await }.boxed()
    })
}

async fn decide(
    questions: &Questions,
    tool_name: String,
    input: Value,
    context: ToolPermissionContext,
) -> anyhow::Result<PermissionResult> {
    let deny = |message: &str| PermissionResult::Deny {
        message: message.to_owned(),
        interrupt: false,
    };
    let handler = questions.handler.lock().expect("questions lock").clone();
    let Some(handler) = handler else {
        return Ok(deny(QUESTIONS_UNAVAILABLE));
    };
    if tool_name == "ExitPlanMode" && questions.planning {
        if let Some(plan) = input["plan"].as_str().filter(|s| !s.trim().is_empty()) {
            *questions.plan.lock().expect("plan lock") = Some(plan.to_owned());
            return Ok(deny(
                "Vekktor captured the plan. Stop here and wait for the user.",
            ));
        }
        return Ok(deny(
            "Include the proposed plan as Markdown in the plan field.",
        ));
    }
    if tool_name != ASK_USER_QUESTION {
        use protocol::{ApprovalDecision as D, ApprovalKind as K};
        let rules: Vec<_> = context
            .permission_suggestions
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|suggestion| {
                suggestion["type"] == "addRules" && suggestion["behavior"] == "allow"
            })
            .map(|suggestion| {
                let mut rule = suggestion.clone();
                rule["destination"] = json!("session");
                rule
            })
            .collect();
        let mut choices = vec![D::Accept, D::Decline, D::Cancel];
        if !rules.is_empty() {
            choices.insert(1, D::AcceptAlways);
        }
        let _open = OpenQuestion::new(&questions.open);
        let (decision, feedback) = handler
            .approve(questions::ApprovalRequest {
                tool_use_id: context.tool_use_id.unwrap_or_default(),
                subagent: context.agent_id,
                kind: match tool_name.as_str() {
                    "Bash" | "PowerShell" => K::Command,
                    "Read" | "Grep" | "Glob" => K::FileRead,
                    "Write" | "Edit" | "NotebookEdit" => K::FileChange,
                    _ => K::Permission,
                },
                prompt: format!("Allow {tool_name}?"),
                details: Some(input.to_string()),
                choices,
            })
            .await;
        return Ok(match decision {
            D::Accept => PermissionResult::Allow {
                updated_input: None,
                updated_permissions: None,
            },
            D::AcceptAlways if !rules.is_empty() => PermissionResult::Allow {
                updated_input: None,
                updated_permissions: Some(rules),
            },
            D::Decline => deny(feedback.as_deref().unwrap_or("Permission denied.")),
            _ => PermissionResult::Deny {
                message: "Approval cancelled.".into(),
                interrupt: true,
            },
        });
    }
    let Some(asked) = questions::claude_questions(&input) else {
        return Ok(deny(QUESTION_INVALID));
    };
    let reply = {
        let _open = OpenQuestion::new(&questions.open);
        handler
            .ask(AskRequest {
                tool_use_id: context.tool_use_id.unwrap_or_default(),
                questions: asked.clone(),
            })
            .await
    };
    let mut updated = input;
    match reply {
        AskReply::Answered(answers) => {
            updated["answers"] = Value::Object(questions::claude_answers(&asked, &answers));
        }
        AskReply::Dismissed | AskReply::Expired => {
            let can_leave_unanswered = questions
                .capabilities
                .lock()
                .expect("capabilities lock")
                .iter()
                .any(|capability| capability == UNANSWERED_CAPABILITY);
            if !can_leave_unanswered {
                return Ok(deny(DISMISSED_MESSAGE));
            }
            let dismissed = |value: Value| {
                asked
                    .iter()
                    .map(|question| (question.question.clone(), value.clone()))
                    .collect::<serde_json::Map<_, _>>()
            };
            updated["answers"] = Value::Object(dismissed(json!(DISMISSED_MESSAGE)));
            updated["annotations"] = Value::Object(dismissed(json!({"unanswered": "dismissed"})));
        }
    }
    Ok(PermissionResult::Allow {
        updated_permissions: None,
        updated_input: Some(updated),
    })
}

fn is_end(event: &ProviderEvent) -> bool {
    matches!(
        event,
        ProviderEvent::Completed | ProviderEvent::Interrupted | ProviderEvent::Failed(_)
    )
}

fn bypass_refused(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    (text.contains("bypasspermissions") || text.contains("--dangerously-skip-permissions"))
        && ["disabled", "not allowed", "cannot be used", "not permitted"]
            .iter()
            .any(|phrase| text.contains(phrase))
}

fn stderr_tail_or(stderr: &StderrTail, fallback: &str) -> String {
    let lines: Vec<String> = stderr
        .lock()
        .expect("stderr lock")
        .iter()
        .cloned()
        .collect();
    let tail = protocol::text::last_chars(lines.join("\n").trim_end(), STDERR_TAIL_CHARS);
    if tail.is_empty() {
        fallback.to_owned()
    } else {
        tail
    }
}

async fn remove_dir(dir: &std::path::Path) {
    if let Err(error) = tokio::fs::remove_dir_all(dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "failed to remove sandbox temp dir");
    }
}

/// The checklist projection of the turn that streams, plus the state its hooks read.
struct TurnChecklist {
    tracker: ClaudeChecklist,
    turn_id: String,
    hook_turn: HookTurnSlot,
}

impl TurnChecklist {
    fn start(turn: ChecklistTurn, hook_turn: &HookTurnSlot) -> Self {
        let mut tracker = ClaudeChecklist::new(Projection::new(&turn, protocol::Provider::Claude));
        tracker.begin_root(&turn.turn_id);
        let mut reminder = Reminder::default();
        reminder.reset(&turn.turn_id);
        *hook_turn.lock().expect("hook turn lock") = Some(HookTurn {
            turn_id: turn.turn_id.clone(),
            state: turn.state,
            thread_instructions: turn.thread_instructions,
            reminder,
        });
        Self {
            tracker,
            turn_id: turn.turn_id,
            hook_turn: Arc::clone(hook_turn),
        }
    }

    fn accept(&mut self, message: &Message) -> Vec<ProviderEvent> {
        self.tracker.accept(message);
        self.take_updates()
    }

    fn take_updates(&mut self) -> Vec<ProviderEvent> {
        let updates = self.tracker.take_updates();
        if !updates.is_empty()
            && let Some(hook_turn) = self.hook_turn.lock().expect("hook turn lock").as_mut()
        {
            hook_turn.state = self.tracker.state().clone();
        }
        updates.into_iter().map(ProviderEvent::Checklist).collect()
    }

    fn interrupt(&mut self) {
        self.tracker.interrupt();
        if let Some(hook_turn) = self.hook_turn.lock().expect("hook turn lock").as_mut() {
            hook_turn.turn_id.clear();
        }
    }

    fn end(&mut self) {
        self.tracker.end_root(&self.turn_id);
        *self.hook_turn.lock().expect("hook turn lock") = None;
    }
}

fn checklist_hooks(hook_turn: &HookTurnSlot) -> Vec<HookMatcher> {
    let hook =
        |event, matcher: Option<&str>, respond: fn(&mut HookTurn, &Value) -> Option<Value>| {
            let slot = Arc::clone(hook_turn);
            let callback: HookCallback = Arc::new(move |input, _tool_use_id| {
                let slot = Arc::clone(&slot);
                async move {
                    let mut guard = slot.lock().expect("hook turn lock");
                    let output = guard.as_mut().and_then(|turn| respond(turn, &input));
                    Ok(output.unwrap_or_else(|| json!({})))
                }
                .boxed()
            });
            HookMatcher {
                event,
                matcher: matcher.map(str::to_owned),
                hooks: vec![callback],
                timeout_secs: None,
            }
        };
    vec![
        hook(HookEvent::SessionStart, None, |turn, input| {
            if !matches!(input["source"].as_str(), Some("compact" | "resume")) {
                return None;
            }
            let context = checklist_context(&turn.state);
            hook_output("SessionStart", context)
        }),
        hook(HookEvent::SubagentStart, None, |turn, input| {
            let state = &turn.state;
            let run = state
                .identity
                .agents
                .iter()
                .find(|agent| {
                    agent.key.provider == protocol::checklist::ChecklistProvider::Claude
                        && Some(agent.key.root_session_id.as_str()) == input["session_id"].as_str()
                        && Some(agent.key.native_agent_id.as_str()) == input["agent_id"].as_str()
                })
                .and_then(|agent| {
                    state
                        .runs
                        .iter()
                        .rfind(|run| run.agent_id == agent.agent_id)
                });
            let assignment = match run.and_then(|run| run.assigned_task_id.as_ref().map(|task| (run, task))) {
                Some((run, task)) => format!(
                    "Your accepted assignment is {task}. Your ownerAgentId is {}.",
                    run.agent_id
                ),
                None => "Read the assignment from the first line of your delegated brief. If it is missing, continue the assigned work and report execution without creating Tasks.".to_owned(),
            };
            let context = [
                assignment,
                turn.thread_instructions.clone(),
                checklist_instructions(protocol::Provider::Claude),
                checklist_context(state),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
            hook_output("SubagentStart", context)
        }),
        hook(HookEvent::PreToolUse, Some("Agent"), |turn, input| {
            let from_root = input["tool_name"] == "Agent"
                && input["agent_id"].as_str().is_none_or(str::is_empty);
            if !from_root
                || turn.turn_id.is_empty()
                || turn.state.checklist.is_some()
                || !turn.reminder.take(&turn.turn_id)
            {
                return None;
            }
            hook_output("PreToolUse", MISSING_CHECKLIST_REMINDER.to_owned())
        }),
    ]
}

fn hook_output(event: &str, additional_context: String) -> Option<Value> {
    (!additional_context.is_empty()).then(|| {
        json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": additional_context}})
    })
}
