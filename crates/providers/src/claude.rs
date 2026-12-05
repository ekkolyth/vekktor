use crate::{
    ProcessIdentity, Prompt, Provider, ProviderEvent, Session, SessionConfig,
    messages::{AGENT_EXITED, AGENT_OVERSIZED_FRAME, AGENT_STOPPED_RESPONDING, FAILED_TO_RUN_TURN},
    process,
    skills::{self, CLAUDE_ROOT},
};
use claude_agent_sdk::{Error, Message, Options, PermissionMode, Query};
use futures::{
    FutureExt as _, StreamExt as _,
    future::BoxFuture,
    stream::{self, BoxStream},
};
use normalize::ClaudeNormalizer;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

pub mod normalize;
mod prompt;

const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const STDERR_LINES: usize = 20;
const STDERR_LINE_CHARS: usize = 16 * 1024;
const STDERR_TAIL_CHARS: usize = 2_000;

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
        let skills_root = self
            .home
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .map(|home| home.join(CLAUDE_ROOT));
        async move {
            let session = ClaudeSession::open(bin, stall, skills_root, config).await?;
            Ok(Box::new(session) as Box<dyn Session>)
        }
        .boxed()
    }
}

type Messages = BoxStream<'static, claude_agent_sdk::Result<Message>>;
type StderrTail = Arc<Mutex<VecDeque<String>>>;

struct ClaudeSession {
    /// `None` when the CLI exited before it answered `initialize`
    query: Option<Query>,
    messages: Arc<tokio::sync::Mutex<Messages>>,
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
    group: Option<u32>,
}

impl ClaudeSession {
    async fn open(
        bin: PathBuf,
        stall: Duration,
        skills_root: Option<PathBuf>,
        config: SessionConfig,
    ) -> anyhow::Result<Self> {
        let probe = config
            .sandbox
            .wrap(&bin, &[], &config.cwd, &config.policy)?;
        if let Some(dir) = probe.temp_dir {
            remove_dir(&dir).await;
        }

        let stderr = StderrTail::default();
        let temp_dirs = Arc::new(Mutex::new(Vec::new()));
        let wrap_dirs = Arc::clone(&temp_dirs);
        let (sandbox, policy, cwd) = (
            Arc::clone(&config.sandbox),
            config.policy.clone(),
            config.cwd.clone(),
        );
        let ring = Arc::clone(&stderr);
        let options = Options {
            cli_path: bin,
            cwd: config.cwd,
            model: Some(config.model),
            resume: config.resume,
            append_system_prompt: (!config.instructions.is_empty()).then_some(config.instructions),
            mcp_config: Some(serde_json::json!({"mcpServers": {"vekktor": {
                "type": "http",
                "url": config.mcp.url,
                "headers": {"Authorization": format!("Bearer {}", config.mcp.bearer)},
            }}})),
            hooks: vec![],
            can_use_tool: None,
            // without the first, the first request goes out before the MCP servers connect and
            // Claude Code reports them as disconnected
            env: [
                ("MCP_CONNECTION_NONBLOCKING", "0"),
                ("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"),
            ]
            .map(|(name, value)| (name.into(), value.into()))
            .into(),
            wrap: Some(Box::new(move |program, args| {
                let wrapped = sandbox
                    .wrap(&program, &args, &cwd, &policy)
                    .expect("validated in open");
                if let Some(dir) = wrapped.temp_dir {
                    wrap_dirs.lock().expect("temp dirs lock").push(dir);
                }
                (wrapped.program, wrapped.args)
            })),
            permission_mode: Some(PermissionMode::BypassPermissions),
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

        let (query, messages) = match Query::start(options).await {
            Ok(query) => {
                let messages = query.messages().boxed();
                (Some(query), messages)
            }
            // the CLI died at start; the turn then fails with the CLI's own stderr
            Err(Error::ProcessExited { .. }) => (None, stream::empty().boxed()),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            shared: Arc::new(Shared {
                reusable: AtomicBool::new(query.is_some()),
                turn: Mutex::new(None),
            }),
            query,
            messages: Arc::new(tokio::sync::Mutex::new(messages)),
            stderr,
            temp_dirs,
            stall,
            skills_root,
        })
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
            let skills_root = self.skills_root.clone();
            let built = tokio::task::spawn_blocking(move || {
                let skills = skills_root
                    .map(|root| skills::scan(&root))
                    .unwrap_or_default();
                prompt::user_message(&prompt, &skills)
            })
            .await?;
            let message = match built {
                Ok(message) => message,
                Err(failure) => return Ok(self.failed_stream(failure.to_owned())),
            };
            let messages = Arc::clone(&self.messages).lock_owned().await;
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
                group: query.pid(),
            });
            *self.shared.turn.lock().expect("turn lock") = Some(Arc::clone(&control));
            let turn = Turn {
                messages,
                normalizer: ClaudeNormalizer::new(),
                pending: VecDeque::new(),
                done: false,
                stall: self.stall,
                control,
                shared: Arc::clone(&self.shared),
                stderr: Arc::clone(&self.stderr),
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

    fn interrupt(&mut self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            let turn = self.shared.turn.lock().expect("turn lock").clone();
            if let Some(turn) = turn
                && turn.has_tasks.load(Ordering::SeqCst)
            {
                // an interrupt request would stop only the foreground work, so subagents keep
                // running; the lineage goes with its process group
                self.shared.reusable.store(false, Ordering::SeqCst);
                kill_group(turn.group);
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
        let pid = i32::try_from(self.query.as_ref()?.pid()?).ok()?;
        process::identity(pid)
    }
}

/// One turn's stream: pulls frames until the turn ends, the CLI goes silent past `stall`, or
/// `interrupt()` stops the lineage.
struct Turn {
    messages: tokio::sync::OwnedMutexGuard<Messages>,
    normalizer: ClaudeNormalizer,
    pending: VecDeque<ProviderEvent>,
    done: bool,
    stall: Duration,
    control: Arc<TurnControl>,
    shared: Arc<Shared>,
    stderr: StderrTail,
}

enum Step {
    Stopped,
    Silent,
    Frame(Option<claude_agent_sdk::Result<Message>>),
}

impl Turn {
    async fn advance(&mut self) {
        let step = tokio::select! {
            biased;
            () = self.control.stop.notified() => Step::Stopped,
            frame = timeout(self.stall, self.messages.next()) => match frame {
                Ok(frame) => Step::Frame(frame),
                Err(_) => Step::Silent,
            },
        };
        let now = jiff::Timestamp::now();
        match step {
            Step::Stopped => self.finish(ProviderEvent::Interrupted, false),
            Step::Silent => {
                kill_group(self.control.group);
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
            Step::Frame(Some(Ok(message))) => {
                let had_tasks = self.normalizer.has_tasks();
                let mut events = self.normalizer.apply(&message, now);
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
        if !reusable {
            self.shared.reusable.store(false, Ordering::SeqCst);
        }
        *self.shared.turn.lock().expect("turn lock") = None;
    }
}

impl Drop for Turn {
    // a stream dropped before its turn ended leaves the CLI mid-turn
    fn drop(&mut self) {
        if !self.done {
            self.shared.reusable.store(false, Ordering::SeqCst);
            *self.shared.turn.lock().expect("turn lock") = None;
        }
    }
}

fn is_end(event: &ProviderEvent) -> bool {
    matches!(
        event,
        ProviderEvent::Completed | ProviderEvent::Interrupted | ProviderEvent::Failed(_)
    )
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

fn kill_group(group: Option<u32>) {
    let Some(group) = group.and_then(|group| i32::try_from(group).ok()) else {
        return;
    };
    // SAFETY: killpg only sends a signal. The group id is the CLI's pid, because it was spawned
    // with process_group(0); once every member is gone the call fails with ESRCH, which is ignored.
    unsafe {
        libc::killpg(group, libc::SIGKILL);
    }
}

async fn remove_dir(dir: &std::path::Path) {
    if let Err(error) = tokio::fs::remove_dir_all(dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "failed to remove sandbox temp dir");
    }
}
