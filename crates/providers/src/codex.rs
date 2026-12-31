use crate::{
    ProcessIdentity, Prompt, Provider, ProviderEvent, Session, SessionConfig,
    messages::{AGENT_EXITED, AGENT_OVERSIZED_FRAME, AGENT_STOPPED_RESPONDING},
    questions::{self, AskHandler, AskReply, AskRequest, DISMISSED_MESSAGE, INVALID_PARAMS},
    skills::{self, CODEX_ROOT},
};
use anyhow::Context as _;
use codex_app_server::{
    CodexClient, RequestError, ServerRequest,
    generated::{
        clientrequest::{LocalImageUserInputType, SkillUserInputType, UserInput},
        servernotification::ServerNotification,
        serverrequest::ToolRequestUserInputParams,
    },
    params,
};
use futures::{
    FutureExt as _, StreamExt as _,
    future::BoxFuture,
    stream::{self, BoxStream, FuturesUnordered},
};
use protocol::AskedQuestion;
use serde_json::Value;
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};
use turn::{Action, CodexTurn, Launch, Output};

pub mod normalize;
pub mod tasks;
mod terminals;
mod turn;

const BEARER_ENV: &str = "VKTR_MCP_BEARER";
/// how long to wait for a process that closed its output to report how it exited
const EXIT_WAIT: Duration = Duration::from_secs(5);

type ResolveBin = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

pub struct CodexProvider {
    /// the Codex binary to run; asked at every send because a managed update changes the path
    pub resolve_bin: ResolveBin,
    /// how long Codex may stay silent during a turn
    pub stall: Duration,
    /// where `.agents/skills` is looked up; `None` is `$HOME`
    pub home: Option<PathBuf>,
}

impl CodexProvider {
    pub fn new(resolve_bin: ResolveBin) -> Self {
        Self {
            resolve_bin,
            stall: crate::claude::ClaudeProvider::STALL,
            home: None,
        }
    }
}

impl Provider for CodexProvider {
    fn kind(&self) -> protocol::Provider {
        protocol::Provider::Codex
    }

    fn open(&self, config: SessionConfig) -> BoxFuture<'static, anyhow::Result<Box<dyn Session>>> {
        let skills_root = self
            .home
            .clone()
            .or_else(platform::user_home)
            .map(|home| home.join(CODEX_ROOT));
        let session = CodexSession {
            home: self.home.clone(),
            resolve_bin: Arc::clone(&self.resolve_bin),
            stall: self.stall,
            skills_root,
            carry: Arc::new(Mutex::new(Carry {
                watching: Default::default(),
                connection: None,
                grants: Grants::open(config.thread_id, config.permission_revision),
                thread_id: config.resume.clone(),
                usage_resets_at: None,
            })),
            handles: Arc::default(),
            config,
        };
        async move { Ok(Box::new(session) as Box<dyn Session>) }.boxed()
    }
}

// Idle sessions can retire without revoking the user's explicit thread grants.
#[derive(Clone, Copy)]
struct Grants {
    thread: protocol::ThreadId,
    revision: i64,
}
type Permissions = std::collections::HashMap<protocol::ThreadId, (i64, Vec<Value>)>;
static GRANTS: std::sync::LazyLock<Mutex<Permissions>> = std::sync::LazyLock::new(Mutex::default);

impl Grants {
    fn open(thread: protocol::ThreadId, revision: i64) -> Self {
        let mut grants = GRANTS.lock().expect("grant lock");
        if grants.get(&thread).is_some_and(|(r, _)| *r != revision) {
            grants.remove(&thread);
        }
        Self { thread, revision }
    }
    fn contains(self, key: &Value) -> bool {
        GRANTS
            .lock()
            .expect("grant lock")
            .get(&self.thread)
            .is_some_and(|(r, keys)| *r == self.revision && keys.contains(key))
    }
    fn push(self, key: Value) {
        let mut grants = GRANTS.lock().expect("grant lock");
        let (revision, keys) = grants
            .entry(self.thread)
            .or_insert_with(|| (self.revision, vec![]));
        if *revision <= self.revision {
            if *revision != self.revision {
                keys.clear();
                *revision = self.revision;
            }
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
}

type Subscribers =
    Arc<Mutex<Option<Vec<futures::channel::mpsc::UnboundedSender<ServerNotification>>>>>;

fn subscribe(subscribers: &Subscribers) -> BoxStream<'static, ServerNotification> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    if let Some(active) = subscribers.lock().expect("Codex subscribers").as_mut() {
        active.push(tx);
    }
    rx.boxed()
}

struct Connection {
    subscribers: Subscribers,
    client: Arc<CodexClient>,
    notifications: BoxStream<'static, ServerNotification>,
    server_requests: BoxStream<'static, ServerRequest>,
}

struct Carry {
    watching: std::collections::HashSet<String>,
    connection: Option<Connection>,
    grants: Grants,
    thread_id: Option<String>,
    usage_resets_at: Option<protocol::Timestamp>,
}

struct CodexSession {
    home: Option<PathBuf>,
    resolve_bin: ResolveBin,
    stall: Duration,
    skills_root: Option<PathBuf>,
    config: SessionConfig,
    carry: Arc<Mutex<Carry>>,
    handles: Arc<Mutex<Handles>>,
}

/// What a session can reach of the turn that runs now. A turn that ends or is dropped late clears
/// its handles only while it is still the newest turn, so `generation` counts the sends.
#[derive(Default)]
struct Handles {
    terminals: Option<terminals::Control>,
    target: Option<(std::sync::Weak<CodexClient>, String, String)>,
    generation: u64,
    group: Option<Arc<platform::ProcessGroup>>,
    /// wakes the running turn's stream so it can interrupt
    interrupt: Option<Arc<Notify>>,
}

impl CodexSession {
    fn app_server_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            "app-server".to_owned(),
            "-c".to_owned(),
            "tools.update_plan.enabled=true".to_owned(),
            "-c".to_owned(),
            // a JSON string is also a valid TOML basic string, quotes and backslashes escaped
            format!(
                "mcp_servers.vekktor.url={}",
                serde_json::Value::from(self.config.mcp.url.as_str())
            ),
            "-c".to_owned(),
            format!("mcp_servers.vekktor.bearer_token_env_var=\"{BEARER_ENV}\""),
        ]
        .map(OsString::from)
        .into();
        for name in &self.config.mcp.servers {
            let url = serde_json::Value::from(format!("{}/up/{name}", self.config.mcp.url));
            args.extend([
                "-c".into(),
                format!("mcp_servers.{name}.url={url}").into(),
                "-c".into(),
                format!("mcp_servers.{name}.bearer_token_env_var=\"{BEARER_ENV}\"").into(),
            ]);
        }
        args
    }
}

impl Session for CodexSession {
    fn send(
        &mut self,
        prompt: Prompt,
    ) -> BoxFuture<'_, anyhow::Result<BoxStream<'static, ProviderEvent>>> {
        async move {
            let bin = (self.resolve_bin)().context("The Codex binary is not installed.")?;
            let skills_root = self.skills_root.clone();
            let prompt_text = prompt.text.clone();
            let skill_inputs = tokio::task::spawn_blocking(move || {
                let skills = skills_root
                    .map(|root| skills::scan(&root))
                    .unwrap_or_default();
                skills::codex_skill_items(&prompt_text, &skills)
            })
            .await?;
            let checklist = prompt.checklist.clone();
            let handler = prompt.questions.clone();
            let mut input = vec![params::text(prompt.text + &prompt.attachment_text)];
            input.extend(
                prompt
                    .images
                    .iter()
                    .map(|path| UserInput::LocalImageUserInput {
                        detail: None,
                        path: path.to_string_lossy().into_owned(),
                        type_: LocalImageUserInputType::LocalImage,
                    }),
            );
            input.extend(skill_inputs.iter().map(|skill| UserInput::SkillUserInput {
                name: skill.name.clone(),
                path: skill.path.to_string_lossy().into_owned(),
                type_: SkillUserInputType::Skill,
            }));

            let warm = self
                .carry
                .lock()
                .expect("carry lock")
                .connection
                .take()
                .filter(|conn| conn.client.exit().now_or_never().is_none());
            let reused = warm.is_some();
            let Connection {
                subscribers,
                client,
                notifications,
                server_requests,
            } = if let Some(warm) = warm {
                warm
            } else {
                let wrapped = self.config.sandbox.wrap(
                    &bin,
                    &self.app_server_args(),
                    &self.config.cwd,
                    &self.config.policy,
                )?;
                let mut env = vec![(
                    OsString::from(BEARER_ENV),
                    OsString::from(&self.config.mcp.bearer),
                )];
                if let Some(home) = &self.home {
                    env.extend(crate::home_env(protocol::Provider::Codex, home));
                }
                let client = match CodexClient::spawn(&wrapped, &self.config.cwd, &env) {
                    Ok(client) => client,
                    Err(error) => {
                        if let Some(dir) = &wrapped.temp_dir {
                            let _ = std::fs::remove_dir_all(dir);
                        }
                        return Err(error);
                    }
                };
                let subscribers: Subscribers = Arc::new(Mutex::new(Some(Vec::new())));
                let notifications = subscribe(&subscribers);
                let targets = subscribers.clone();
                let mut frames = client.notifications();
                tokio::spawn(async move {
                    while let Some(frame) = frames.next().await {
                        if let Some(senders) = targets.lock().expect("Codex subscribers").as_mut() {
                            senders.retain(|tx| tx.unbounded_send(frame.clone()).is_ok());
                        }
                    }
                    targets.lock().expect("Codex subscribers").take();
                });
                Connection {
                    subscribers,
                    notifications,
                    server_requests: client.server_requests().boxed(),
                    client: Arc::new(client),
                }
            };
            let wake = Arc::new(Notify::new());
            let generation = {
                let mut handles = self.handles.lock().expect("handles lock");
                handles.generation += 1;
                handles.target = None;
                handles.group = Some(client.process_group());
                handles.interrupt = Some(Arc::clone(&wake));
                handles.generation
            };

            let (resume, usage_resets_at) = {
                let carry = self.carry.lock().expect("carry lock");
                (carry.thread_id.clone(), carry.usage_resets_at)
            };
            let mut turn = CodexTurn::new(
                Launch {
                    cwd: self.config.cwd.to_string_lossy().into_owned(),
                    model_options: self.config.model_options.clone(),
                    interaction_mode: self.config.interaction_mode,
                    permission_mode: self.config.permission_mode,
                    model: self.config.model.clone(),
                    instructions: (!self.config.instructions.is_empty())
                        .then(|| self.config.instructions.clone()),
                    fork: if resume.is_none() {
                        self.config.fork.clone()
                    } else {
                        None
                    },
                    resume,
                    input,
                    checklist,
                },
                usage_resets_at,
            );
            let start = if reused {
                turn.resume_connection()
            } else {
                turn.start()
            };
            let mut run = Run {
                subscribers,
                detached: false,
                saw_terminal: false,
                terminals: vec![],
                notifications,
                server_requests,
                client: Some(client),
                requests: FuturesUnordered::new(),
                asks: FuturesUnordered::new(),
                handler,
                turn,
                pending: VecDeque::new(),
                stall: self.stall,
                wake,
                carry: Arc::clone(&self.carry),
                handles: Arc::clone(&self.handles),
                generation,
                done: false,
            };
            run.dispatch(start);
            Ok(stream::unfold(run, |mut run| async move {
                loop {
                    if let Some(event) = run.pending.pop_front() {
                        return Some((event, run));
                    }
                    if run.done {
                        return None;
                    }
                    run.advance().await;
                }
            })
            .boxed())
        }
        .boxed()
    }

    fn task_control(&self) -> crate::StopTasks {
        let control = self.handles.lock().expect("handles lock").terminals.clone();
        Box::new(move |ids| {
            let control = control.clone();
            async move {
                control
                    .context("Background session closed")?
                    .stop(&ids)
                    .await
            }
            .boxed()
        })
    }

    fn stop_background(&mut self, ids: Vec<String>) -> BoxFuture<'_, anyhow::Result<()>> {
        let control = self.handles.lock().expect("handles lock").terminals.clone();
        async move {
            if let Some(control) = control {
                control.stop(&ids).await
            } else {
                self.interrupt().await
            }
        }
        .boxed()
    }

    fn interrupt(&mut self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            let wake = self.handles.lock().expect("handles lock").interrupt.clone();
            if let Some(wake) = wake {
                wake.notify_one();
            }
            Ok(())
        }
        .boxed()
    }

    fn steer(&mut self, prompt: Prompt) -> BoxFuture<'_, anyhow::Result<()>> {
        let target = self.handles.lock().expect("handles lock").target.clone();
        async move {
            let (client, thread, turn) = target.context("No Codex turn is ready for steering.")?;
            let client = client.upgrade().context("Codex has stopped.")?;
            let mut request =
                params::turn_steer(thread, turn, prompt.text + &prompt.attachment_text);
            request.input.extend(prompt.images.into_iter().map(|path| {
                UserInput::LocalImageUserInput {
                    detail: None,
                    path: path.to_string_lossy().into_owned(),
                    type_: LocalImageUserInputType::LocalImage,
                }
            }));
            timeout(
                Duration::from_secs(10),
                client.request::<_, Value>("turn/steer", request),
            )
            .await??;
            Ok(())
        }
        .boxed()
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        // the running turn's stream sees app-server exit and shuts its client down
        let group = self.handles.lock().expect("handles lock").group.take();
        if let Some(group) = group {
            group.kill().ok();
        }
        let connection = self.carry.lock().expect("carry lock").connection.take();
        async move {
            if let Some(connection) = connection
                && let Ok(client) = Arc::try_unwrap(connection.client)
            {
                client.shutdown().await;
            }
        }
        .boxed()
    }

    fn is_reusable(&self) -> bool {
        true
    }

    fn process_group_id(&self) -> Option<ProcessIdentity> {
        self.handles
            .lock()
            .expect("handles lock")
            .group
            .as_ref()?
            .identity()
    }
}

type Reply = (u64, Result<Value, RequestError>);

/// One turn's stream: runs `app-server` until the turn ends, Codex goes silent past `stall`, or
/// `interrupt()` stops it.
struct Run {
    subscribers: Subscribers,
    detached: bool,
    saw_terminal: bool,
    terminals: Vec<crate::TaskUpdate>,
    /// `None` once the turn has ended and the process is shut down
    client: Option<Arc<CodexClient>>,
    notifications: BoxStream<'static, ServerNotification>,
    requests: FuturesUnordered<BoxFuture<'static, Reply>>,
    server_requests: BoxStream<'static, ServerRequest>,
    /// the questions Codex waits on, with what the reply needs
    asks: FuturesUnordered<BoxFuture<'static, Asked>>,
    handler: Option<Arc<dyn AskHandler>>,
    turn: CodexTurn,
    pending: VecDeque<ProviderEvent>,
    stall: Duration,
    wake: Arc<Notify>,
    carry: Arc<Mutex<Carry>>,
    handles: Arc<Mutex<Handles>>,
    generation: u64,
    done: bool,
}

enum Asked {
    Question(Value, Vec<AskedQuestion>, AskReply),
    Approval(Value, Value),
}

enum Step {
    Interrupt,
    Silent,
    Notification(Option<ServerNotification>),
    Reply(Reply),
    Question(ServerRequest),
    Answer(Asked),
}

impl Run {
    async fn advance(&mut self) {
        if self.detached {
            self.poll_terminals().await;
            return;
        }
        let step = tokio::select! {
            biased;
            () = self.wake.notified() => Step::Interrupt,
            step = timeout(self.stall, next_input(
                &mut self.notifications,
                &mut self.requests,
                &mut self.server_requests,
                &mut self.asks,
            )) => step.unwrap_or(Step::Silent),
        };
        let now = jiff::Timestamp::now();
        let out = match step {
            Step::Question(request) => {
                self.ask(request);
                return;
            }
            Step::Answer(Asked::Approval(id, result)) => {
                if let Some(client) = &self.client
                    && let Err(error) = client.respond(&id, result)
                {
                    tracing::warn!(%error,"failed to answer codex approval");
                }
                return;
            }
            Step::Answer(Asked::Question(id, asked, reply)) => {
                self.answer(&id, &asked, reply);
                return;
            }
            // Codex waits on the user's answer, so its silence is not a stall
            Step::Silent if !self.asks.is_empty() => return,
            Step::Interrupt => self.turn.interrupt(now),
            Step::Silent => self.turn.fail(AGENT_STOPPED_RESPONDING.to_owned(), now),
            Step::Notification(Some(frame)) => {
                use codex_app_server::{
                    generated::servernotification::ThreadItem,
                    view::{self, Event},
                };
                if let Event::ItemStarted(p) = view::event(&frame)
                    && matches!(
                        &p.item,
                        ThreadItem::Variant6 {
                            process_id: Some(_),
                            ..
                        }
                    )
                {
                    self.saw_terminal = true;
                }
                self.turn.notification(&frame, now)
            }
            Step::Reply((tag, Ok(value))) => self.turn.response(tag, Ok(value), now),
            Step::Reply((tag, Err(RequestError::Rpc(rpc)))) => {
                self.turn.response(tag, Err(rpc), now)
            }
            Step::Reply((_, Err(_))) => {
                self.turn.fail(exit_message(self.client.clone()).await, now)
            }
            Step::Notification(None) => {
                self.turn.fail(exit_message(self.client.clone()).await, now)
            }
        };
        {
            let mut handles = self.handles.lock().expect("handles lock");
            if handles.generation == self.generation {
                handles.target = self.client.as_ref().and_then(|client| {
                    self.turn
                        .steer_target()
                        .map(|(thread, turn)| (Arc::downgrade(client), thread, turn))
                });
            }
        }
        self.dispatch(out);
        if (self.turn.has_children_running()
            || (self.saw_terminal && matches!(self.pending.back(), Some(ProviderEvent::Completed))))
            && self.watch_terminals().await
        {
            return;
        }
        if self.turn.finished() {
            self.shut_down().await;
        }
    }

    fn ask(&mut self, request: ServerRequest) {
        if request.method != codex_app_server::REQUEST_USER_INPUT {
            let Some(handler) = self.handler.clone() else {
                self.respond_error(&request.id, "approvals are not available");
                return;
            };
            let Some(approval) = approval_request(&request, self.turn.thread_id()) else {
                self.respond_error(&request.id, "invalid approval request");
                return;
            };
            let kind = approval.kind;
            let carry = self.carry.clone();
            let grant = grant_key(&request.params, &approval);
            let reuse = grant
                .as_ref()
                .is_some_and(|key| carry.lock().expect("carry lock").grants.contains(key));
            let reply = async move {
                if reuse {
                    return (protocol::ApprovalDecision::Accept, None);
                }
                let answer = handler.approve(approval).await;
                if answer.0 == protocol::ApprovalDecision::AcceptAlways
                    && let Some(key) = grant
                {
                    carry.lock().expect("carry lock").grants.push(key);
                    return (protocol::ApprovalDecision::Accept, None);
                }
                answer
            };
            self.asks.push(
                async move {
                    let (decision, _) = reply.await;
                    Asked::Approval(request.id, approval_result(kind, decision, &request.params))
                }
                .boxed(),
            );
            return;
        }
        let params = serde_json::from_value::<ToolRequestUserInputParams>(request.params).ok();
        let (Some(handler), Some(params)) = (self.handler.clone(), params) else {
            self.respond_error(&request.id, "questions are not available");
            return;
        };
        let asked = questions::codex_questions(&params);
        let reply = handler.ask(AskRequest {
            tool_use_id: params.item_id,
            questions: asked.clone(),
        });
        self.asks
            .push(async move { Asked::Question(request.id, asked, reply.await) }.boxed());
    }

    fn answer(&self, id: &Value, asked: &[AskedQuestion], reply: AskReply) {
        match (reply, &self.client) {
            (AskReply::Answered(answers), Some(client)) => {
                let result = questions::codex_result(asked, &answers);
                if let Err(error) = client.respond(id, result) {
                    tracing::warn!(%error, "failed to answer codex question");
                }
            }
            _ => self.respond_error(id, DISMISSED_MESSAGE),
        }
    }

    fn respond_error(&self, id: &Value, message: &str) {
        if let Some(client) = &self.client
            && let Err(error) = client.respond_error(id, INVALID_PARAMS, message)
        {
            tracing::warn!(%error, "failed to refuse codex question");
        }
    }

    /// Sends what the turn asked for and queues its events.
    fn dispatch(&mut self, out: Output) {
        if let Some(client) = &self.client {
            for action in out.actions {
                match action {
                    Action::Request(request) => {
                        let client = Arc::clone(client);
                        self.requests.push(
                            async move {
                                let reply = client
                                    .request::<_, Value>(request.method, request.params)
                                    .await;
                                (request.tag, reply)
                            }
                            .boxed(),
                        );
                    }
                    Action::Initialized => {
                        if let Err(error) = client.notify("initialized", None) {
                            tracing::warn!(%error, "failed to notify initialized");
                        }
                    }
                }
            }
        }
        self.pending.extend(out.events);
        let mut carry = self.carry.lock().expect("carry lock");
        if let Some(thread_id) = self.turn.thread_id() {
            carry.thread_id = Some(thread_id.to_owned());
        }
        carry.usage_resets_at = self.turn.usage_resets_at();
    }

    async fn shut_down(&mut self) {
        self.done = true;
        self.requests = FuturesUnordered::new();
        self.asks = FuturesUnordered::new();
        if self.pending.back() == Some(&ProviderEvent::Completed)
            && self.handles.lock().expect("handles lock").generation == self.generation
            && let Some(client) = self.client.take()
        {
            self.carry.lock().expect("carry lock").connection = Some(Connection {
                subscribers: self.subscribers.clone(),
                client,
                notifications: std::mem::replace(&mut self.notifications, stream::empty().boxed()),
                server_requests: std::mem::replace(
                    &mut self.server_requests,
                    stream::empty().boxed(),
                ),
            });
        }
        if let Some(client) = self.client.take()
            && let Ok(client) = Arc::try_unwrap(client)
        {
            client.shutdown().await;
        }
        self.release_handles();
    }

    fn release_handles(&self) {
        let mut handles = self.handles.lock().expect("handles lock");
        if handles.generation == self.generation {
            handles.target = None;
            handles.terminals = None;
            handles.group = None;
            handles.interrupt = None;
        }
    }
}

impl Drop for Run {
    // a stream dropped before its turn ended takes its process down with it
    fn drop(&mut self) {
        if self.detached {
            let mut carry = self.carry.lock().expect("carry lock");
            for task in &self.terminals {
                carry.watching.remove(&task.native_task_id);
            }
        } else if !self.done {
            self.release_handles();
        }
    }
}

async fn exit_message(client: Option<Arc<CodexClient>>) -> String {
    let Some(client) = client else {
        return AGENT_EXITED.to_owned();
    };
    let exit = timeout(EXIT_WAIT, client.exit()).await;
    if exit.is_ok_and(|exit| exit.oversized_frame) {
        return AGENT_OVERSIZED_FRAME.to_owned();
    }
    let tail = client.stderr_tail();
    if tail.is_empty() {
        AGENT_EXITED.to_owned()
    } else {
        tail
    }
}

// A grant matches one exact command and working directory, including the requesting agent.
// Never apply it to a human checkpoint, stdin, or a request for network access.
fn grant_key(params: &Value, approval: &questions::ApprovalRequest) -> Option<Value> {
    if !approval
        .choices
        .contains(&protocol::ApprovalDecision::AcceptAlways)
    {
        return None;
    }
    let mut key = params.clone();
    let fields = key.as_object_mut()?;
    for field in ["itemId", "turnId", "approvalId", "startedAtMs"] {
        fields.remove(field);
    }
    Some(key)
}

fn approval_request(
    request: &ServerRequest,
    root: Option<&str>,
) -> Option<questions::ApprovalRequest> {
    use codex_app_server::generated::serverrequest::ServerRequest as Wire;
    use protocol::{ApprovalDecision as D, ApprovalKind as K};
    use serde_json::json;
    let params = &request.params;
    let parsed = serde_json::from_value::<Wire>(
        json!({"id":request.id,"method":request.method,"params":params}),
    )
    .ok()?;
    let (kind, prompt) = match parsed {
        Wire::ItemCommandExecutionRequestApproval { .. } => (K::Command, "Run this command?"),
        Wire::ItemFileChangeRequestApproval { .. } => (K::FileChange, "Allow file changes?"),
        Wire::ItemPermissionsRequestApproval { .. } => (K::Permission, "Grant these permissions?"),
        Wire::McpServerElicitationRequest { .. } => (K::McpElicitation, "Allow this MCP request?"),
        _ => return None,
    };
    let mut choices = vec![D::Accept, D::Decline];
    if kind != K::McpElicitation && params["kind"] != "humanCommand" {
        choices.insert(1, D::AcceptForSession);
    }
    if kind != K::Permission {
        choices.push(D::Cancel);
    }
    if let Some(offered) = params["availableDecisions"].as_array() {
        choices.retain(|d| offered.contains(&approval_result(kind, *d, params)["decision"]));
    }
    if kind == K::Command
        && params["kind"] == "command"
        && params["command"].is_string()
        && params["cwd"].is_string()
        && params["networkApprovalContext"].is_null()
        && params["proposedExecpolicyAmendment"].is_array()
        && choices.contains(&D::Accept)
        && choices.contains(&D::AcceptForSession)
    {
        choices.insert(2, D::AcceptAlways);
    }
    if choices.is_empty() {
        return None;
    }
    Some(questions::ApprovalRequest {
        tool_use_id: params["approvalId"]
            .as_str()
            .or_else(|| params["itemId"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| request.id.to_string()),
        subagent: params["threadId"]
            .as_str()
            .filter(|id| Some(*id) != root)
            .map(str::to_owned),
        kind,
        prompt: prompt.into(),
        details: Some(params.to_string()),
        choices,
    })
}

fn approval_result(
    kind: protocol::ApprovalKind,
    decision: protocol::ApprovalDecision,
    params: &Value,
) -> Value {
    use protocol::{ApprovalDecision as D, ApprovalKind as K};
    use serde_json::json;
    match kind {
        K::Permission => {
            json!({"permissions":if matches!(decision,D::Accept|D::AcceptForSession){params["permissions"].clone()}else{json!({})},"scope":if decision==D::AcceptForSession{"session"}else{"turn"}})
        }
        K::McpElicitation => {
            json!({"action":match decision{D::Accept=>"accept",D::Decline=>"decline",_=>"cancel"},"content":if decision==D::Accept && params["mode"]=="form"{json!({})}else{Value::Null},"_meta":null})
        }
        _ => {
            json!({"decision":match decision{D::Accept=>"accept",D::AcceptForSession=>"acceptForSession",D::Decline=>"decline",_=>"cancel"}})
        }
    }
}

async fn next_input(
    notifications: &mut BoxStream<'static, ServerNotification>,
    requests: &mut FuturesUnordered<BoxFuture<'static, Reply>>,
    server_requests: &mut BoxStream<'static, ServerRequest>,
    asks: &mut FuturesUnordered<BoxFuture<'static, Asked>>,
) -> Step {
    tokio::select! {
        frame = notifications.next() => Step::Notification(frame),
        Some(reply) = requests.next(), if !requests.is_empty() => Step::Reply(reply),
        Some(request) = server_requests.next() => Step::Question(request),
        Some(asked) = asks.next(), if !asks.is_empty() => Step::Answer(asked),
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    use protocol::ApprovalDecision as D;
    use serde_json::json;

    #[test]
    fn command_grants_survive_reopen_but_not_mode_changes() {
        let thread = protocol::ThreadId::new();
        let request = ServerRequest {
            id: json!(7),
            method: "item/commandExecution/requestApproval".into(),
            params: json!({"kind":"command","itemId":"item","startedAtMs":10,"threadId":"child","turnId":"turn","command":"pwd","cwd":"/workspace","proposedExecpolicyAmendment":["pwd"]}),
        };
        let approval = approval_request(&request, Some("root")).unwrap();
        let key = grant_key(&request.params, &approval).unwrap();
        let grants = Grants::open(thread, 0);
        grants.push(key.clone());
        let reopened = Grants::open(thread, 0);
        let mut params = request.params;
        params["turnId"] = json!("next");
        assert!(reopened.contains(&grant_key(&params, &approval).unwrap()));
        for field in ["command", "cwd", "threadId"] {
            let mut changed = params.clone();
            changed[field] = json!("other");
            assert!(!reopened.contains(&grant_key(&changed, &approval).unwrap()));
        }
        assert!(!Grants::open(protocol::ThreadId::new(), 0).contains(&key));
        assert!(!Grants::open(thread, 2).contains(&key));
        assert!(!grants.contains(&key));
    }

    #[test]
    fn human_approval_never_offers_reuse() {
        let request = ServerRequest {
            id: json!(7),
            method: "item/commandExecution/requestApproval".into(),
            params: json!({"kind":"humanCommand","itemId":"item","approvalId":"callback","startedAtMs":10,"threadId":"child","turnId":"turn","command":"pwd"}),
        };
        let approval = approval_request(&request, Some("root")).unwrap();
        assert_eq!(approval.choices, [D::Accept, D::Decline, D::Cancel]);
        assert_eq!(approval.subagent.as_deref(), Some("child"));
        assert_eq!(approval.tool_use_id, "callback");
        assert_eq!(
            approval_result(approval.kind, D::Decline, &request.params),
            json!({"decision":"decline"})
        );
    }
}
