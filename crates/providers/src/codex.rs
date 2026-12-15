use crate::{
    ProcessIdentity, Prompt, Provider, ProviderEvent, Session, SessionConfig,
    messages::{AGENT_EXITED, AGENT_OVERSIZED_FRAME, AGENT_STOPPED_RESPONDING},
    process,
    skills::{self, CODEX_ROOT},
};
use anyhow::Context as _;
use codex_app_server::{
    CodexClient, RequestError,
    generated::{
        clientrequest::{LocalImageUserInputType, SkillUserInputType, UserInput},
        servernotification::ServerNotification,
    },
    params,
};
use futures::{
    FutureExt as _, StreamExt as _,
    future::BoxFuture,
    stream::{self, BoxStream, FuturesUnordered},
};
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
            resolve_bin: Arc::clone(&self.resolve_bin),
            stall: self.stall,
            skills_root,
            carry: Arc::new(Mutex::new(Carry {
                thread_id: config.resume.clone(),
                usage_resets_at: None,
            })),
            handles: Arc::default(),
            config,
        };
        async move { Ok(Box::new(session) as Box<dyn Session>) }.boxed()
    }
}

/// What a session keeps between sends: every send starts a new `codex app-server` process.
struct Carry {
    thread_id: Option<String>,
    usage_resets_at: Option<protocol::Timestamp>,
}

struct CodexSession {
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
    generation: u64,
    group: Option<ProcessIdentity>,
    /// wakes the running turn's stream so it can interrupt
    interrupt: Option<Arc<Notify>>,
}

impl CodexSession {
    fn app_server_args(&self) -> Vec<OsString> {
        [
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
        .into()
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

            let wrapped = self.config.sandbox.wrap(
                &bin,
                &self.app_server_args(),
                &self.config.cwd,
                &self.config.policy,
            )?;
            let env = [(
                OsString::from(BEARER_ENV),
                OsString::from(&self.config.mcp.bearer),
            )];
            let client = match CodexClient::spawn(&wrapped, &self.config.cwd, &env) {
                Ok(client) => client,
                Err(error) => {
                    if let Some(dir) = &wrapped.temp_dir {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                    return Err(error);
                }
            };
            let wake = Arc::new(Notify::new());
            let generation = {
                let mut handles = self.handles.lock().expect("handles lock");
                handles.generation += 1;
                handles.group = client
                    .pid()
                    .and_then(|pid| i32::try_from(pid).ok())
                    .and_then(process::identity);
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
                    model: self.config.model.clone(),
                    instructions: (!self.config.instructions.is_empty())
                        .then(|| self.config.instructions.clone()),
                    resume,
                    input,
                    checklist,
                },
                usage_resets_at,
            );
            let start = turn.start();
            let mut run = Run {
                notifications: client.notifications().boxed(),
                client: Some(Arc::new(client)),
                requests: FuturesUnordered::new(),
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

    fn steer(&mut self, _prompt: Prompt) -> BoxFuture<'_, anyhow::Result<()>> {
        async { Err(anyhow::anyhow!("steer is not supported")) }.boxed()
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        // the running turn's stream sees app-server exit and shuts its client down
        process::kill_group(
            self.process_group_id()
                .and_then(|group| u32::try_from(group.pgid).ok()),
        );
        async {}.boxed()
    }

    fn is_reusable(&self) -> bool {
        true
    }

    fn process_group_id(&self) -> Option<ProcessIdentity> {
        self.handles.lock().expect("handles lock").group.clone()
    }
}

type Reply = (u64, Result<Value, RequestError>);

/// One turn's stream: runs `app-server` until the turn ends, Codex goes silent past `stall`, or
/// `interrupt()` stops it.
struct Run {
    /// `None` once the turn has ended and the process is shut down
    client: Option<Arc<CodexClient>>,
    notifications: BoxStream<'static, ServerNotification>,
    requests: FuturesUnordered<BoxFuture<'static, Reply>>,
    turn: CodexTurn,
    pending: VecDeque<ProviderEvent>,
    stall: Duration,
    wake: Arc<Notify>,
    carry: Arc<Mutex<Carry>>,
    handles: Arc<Mutex<Handles>>,
    generation: u64,
    done: bool,
}

enum Step {
    Interrupt,
    Silent,
    Notification(Option<ServerNotification>),
    Reply(Reply),
}

impl Run {
    async fn advance(&mut self) {
        let step = tokio::select! {
            biased;
            () = self.wake.notified() => Step::Interrupt,
            step = timeout(self.stall, next_input(&mut self.notifications, &mut self.requests)) => {
                step.unwrap_or(Step::Silent)
            }
        };
        let now = jiff::Timestamp::now();
        let out = match step {
            Step::Interrupt => self.turn.interrupt(now),
            Step::Silent => self.turn.fail(AGENT_STOPPED_RESPONDING.to_owned(), now),
            Step::Notification(Some(frame)) => self.turn.notification(&frame, now),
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
        self.dispatch(out);
        if self.turn.finished() {
            self.shut_down().await;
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

    /// Each turn gets its own process, so the process goes when the turn ends.
    async fn shut_down(&mut self) {
        self.done = true;
        self.requests = FuturesUnordered::new();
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
            handles.group = None;
            handles.interrupt = None;
        }
    }
}

impl Drop for Run {
    // a stream dropped before its turn ended takes its process down with it
    fn drop(&mut self) {
        if !self.done {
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

async fn next_input(
    notifications: &mut BoxStream<'static, ServerNotification>,
    requests: &mut FuturesUnordered<BoxFuture<'static, Reply>>,
) -> Step {
    tokio::select! {
        frame = notifications.next() => Step::Notification(frame),
        Some(reply) = requests.next(), if !requests.is_empty() => Step::Reply(reply),
    }
}
