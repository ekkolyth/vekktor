mod background;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::oneshot;
use laravel::db::{self, Json};
use laravel::model::{create, update};
use laravel::str::Ulid;
use laravel::time::SignedDuration;
use protocol::{Entity, EntityKind, ThreadId, TurnId};
use providers::checklist::instructions::checklist_instructions;
use providers::questions::AskReply;
use providers::{ChecklistTurn, McpConfig, ProcessIdentity, Prompt, Session, SessionConfig};

use crate::attachments;
use crate::changes;
use crate::checklist::{self, CloseReason};
use crate::commands::WRITE_ATTEMPTS;
use crate::git;
use crate::jobs::{GenerateTitle, RunTurn, dispatch_held_turns};
use crate::models::{
    Attachment, ChecklistRow, Message, Provider, ProviderTask, ProviderTaskKind,
    ProviderTaskStatus, QueuedMessage, Role, SetupStatus, Thread, Turn, TurnStatus, Worktree,
};
use crate::providers_runtime::ProviderFactory;
use crate::questions;
use crate::secrets;
use crate::threads::{self, SETUP_FAILED, TurnEnd};
use crate::turn_writer::{Coalescer, TurnWriter};
use crate::worktrees::stored_precision;

const PROVIDER_FAILED: &str = "Failed to run provider.";
const RUNNER_RESTARTED: &str = "The runner restarted during this reply.";
const PROVIDER_TASK_RESTARTED: &str = "The runner restarted. Start again.";
const WRITE_INTERVAL_MS: i64 = 250;
const INTERRUPT_CHECK: Duration = Duration::from_millis(250);
const MEMORY_MAX_BYTES: u64 = 16 * 1024 * 1024 * 1024;

struct Claimed {
    turn: Turn,
    thread: Thread,
    worktree: Option<Worktree>,
    user_message: Message,
    assistant_message: Message,
    capability: String,
}

/// Claims the turn and drives its provider session to the end of the reply.
pub async fn run(turn_id: TurnId, factory: &ProviderFactory) -> laravel::Result<()> {
    let Some(claimed) = claim(turn_id).await? else {
        return Ok(());
    };
    let Claimed {
        turn,
        thread,
        worktree,
        user_message,
        assistant_message,
        capability,
    } = claimed;
    let (attachment_text, images, files) = match attachments::prompt_parts(user_message.id).await {
        Ok(parts) => parts,
        Err(error) => {
            tracing::error!(turn_id = %turn.id, error = %error, "failed to load attachments");
            return threads::finish_turn(turn, failed(PROVIDER_FAILED)).await;
        }
    };
    let mut redactions = match secrets::redactions(thread.id).await {
        Ok(redactions) => redactions,
        Err(error) => {
            tracing::error!(turn_id = %turn.id, error = %error, "failed to load redactions");
            return threads::finish_turn(turn, failed(PROVIDER_FAILED)).await;
        }
    };
    if thread.provider == Provider::Claude
        && let Some(key) = providers::claude::api_key(git::runner_home().join("providers")).await
    {
        redactions.push(key);
    }
    let mut writer = TurnWriter::new(&turn, &thread, assistant_message, redactions);
    let writer_id = laravel::str::ulid().to_string();
    let (thread_key, turn_key) = (ThreadId(thread.id), TurnId(turn.id));
    let opened = db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        checklist::open(thread_key, turn_key, &writer_id).await
    })
    .await;
    let state = match opened {
        Ok(state) => state,
        Err(error) => {
            tracing::error!(turn_id = %turn.id, error = %error, "failed to open checklist writer");
            return threads::finish_turn(turn, failed(PROVIDER_FAILED)).await;
        }
    };

    let prompt = Prompt {
        text: if thread.provider_session_id.is_none()
            && thread.pending_fork.is_none()
            && thread.permission_revision > 0
        {
            let rows = Message::query()
                .filter(Message::thread_id.eq(thread.id))
                .filter(Message::created_at.lt(user_message.created_at))
                .order_by(Message::created_at.desc())
                .limit(40)
                .get()
                .await?;
            let mut text = String::new();
            for row in rows.iter().rev().filter(|row| !row.hidden) {
                text.push_str(&format!(
                    "{:?}: {}\n",
                    row.role,
                    &row.content[..row.content.floor_char_boundary(4096)]
                ));
            }
            text.push_str(&user_message.content);
            text
        } else {
            user_message.content.clone()
        },
        attachment_text,
        images,
        files,
        checklist: Some(ChecklistTurn {
            turn_id: turn.id.to_string(),
            writer_id: writer_id.clone(),
            thread_id: thread.id.to_string(),
            thread_title: thread.title.clone(),
            thread_instructions: thread_instructions(thread.id),
            state,
        }),
        questions: None,
    };
    if let Some(path) = worktree.as_ref().and_then(|w| w.path.as_deref())
        && crate::checkpoints::capture(Path::new(path), thread.id, turn.id, "before")
            .await
            .is_err()
    {
        tracing::warn!(turn_id=%turn.id,"could not capture before checkpoint");
    }
    let end = match drive(
        &turn,
        &thread,
        worktree.as_ref(),
        &capability,
        prompt,
        &mut writer,
        factory,
    )
    .await
    {
        Ok(end) => end,
        Err(error) => {
            tracing::error!(turn_id = %turn.id, error = %error, "failed to run provider");
            failed(PROVIDER_FAILED)
        }
    };
    if let Some(path) = worktree.as_ref().and_then(|w| w.path.as_deref())
        && crate::checkpoints::capture(Path::new(path), thread.id, turn.id, "after")
            .await
            .is_err()
    {
        tracing::warn!(turn_id=%turn.id,"could not capture after checkpoint");
    }
    // a reply whose last write failed is incomplete, whatever the provider reported
    let end = match writer.flush().await {
        Ok(()) => end,
        Err(error) => {
            tracing::error!(turn_id = %turn.id, error = %error, "failed to write reply");
            failed(PROVIDER_FAILED)
        }
    };
    let end = match end {
        TurnEnd::Failed {
            error,
            usage_resets_at,
            usage_limited,
        } => TurnEnd::Failed {
            error: writer.redact(&error),
            usage_resets_at,
            usage_limited,
        },
        end => end,
    };
    set_process_identity(turn.id, None).await?;
    let turn = Turn::find_or_fail(turn.id).await?;
    threads::finish_turn_for_writer(turn, end, &writer_id).await
}

async fn claim(turn_id: TurnId) -> laravel::Result<Option<Claimed>> {
    let Some(turn) = Turn::find(turn_id.0).await? else {
        return Ok(None);
    };
    // read before the transaction: creating the key file the first time is file I/O
    let capability = secrets::capability(turn.thread_id)?;
    Box::pin(db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let Some(mut turn) = Turn::find(turn_id.0).await? else {
            return Ok(None);
        };
        if turn.status != TurnStatus::Pending || turn.interrupt_requested {
            return Ok(None);
        }
        let Some(thread) = Thread::find(turn.thread_id).await? else {
            return Ok(None);
        };
        if thread.deleted_at.is_some() {
            return Ok(None);
        }
        // the end of the update dispatches the turn again
        if is_updating(thread.provider).await? {
            return Ok(None);
        }
        let worktree = match thread.worktree_id {
            Some(worktree_id) => Some(Worktree::find_or_fail(worktree_id).await?),
            None => None,
        };
        match worktree.as_ref().map(|worktree| worktree.setup_status) {
            // the end of setup dispatches the turn again
            Some(SetupStatus::Pending | SetupStatus::Running) => return Ok(None),
            Some(SetupStatus::Failed) => {
                threads::finish_turn(turn, failed(SETUP_FAILED)).await?;
                return Ok(None);
            }
            Some(SetupStatus::Ready) | None => {}
        }
        let user_message = Message::find_or_fail(turn.user_message_id).await?;
        let first_turn = Turn::query()
            .filter(Turn::thread_id.eq(thread.id) & Turn::started_at.is_not_null())
            .first()
            .await?
            .is_none();
        if first_turn {
            GenerateTitle {
                thread_id: thread.id,
                message: user_message.content.clone(),
            }
            .dispatch()
            .await?;
        }
        let now = stored_precision(laravel::now().timestamp());
        let assistant_message = create!(Message {
            thread_id: thread.id,
            turn_id: Some(turn.id),
            role: Role::Assistant,
            content: "",
            streaming: true,
            events_truncated: false,
            created_at: now,
        })
        .await?;
        changes::record(Entity::Message((&assistant_message).into())).await?;
        update!(turn {
            status: TurnStatus::Running,
            started_at: Some(now),
            assistant_message_id: Some(assistant_message.id),
            secret_capability_hash: Some(secrets::capability_hash(&capability)),
        })
        .await?;
        changes::record(Entity::Turn((&turn).into())).await?;
        Ok(Some(Claimed {
            turn,
            thread,
            worktree,
            user_message,
            assistant_message,
            capability: capability.clone(),
        }))
    }))
    .await
}

async fn is_updating(provider: Provider) -> laravel::Result<bool> {
    Ok(crate::provider_tasks::latest(provider)
        .await?
        .is_some_and(|task| {
            task.kind == ProviderTaskKind::Update && task.status == ProviderTaskStatus::Running
        }))
}

async fn drive(
    turn: &Turn,
    thread: &Thread,
    worktree: Option<&Worktree>,
    capability: &str,
    mut prompt: Prompt,
    writer: &mut TurnWriter,
    factory: &ProviderFactory,
) -> laravel::Result<TurnEnd> {
    #[cfg(target_os = "linux")]
    if let Err(error) = platform::check_provider_isolation() {
        return Ok(failed(&error.to_string()));
    }
    let (asker, mut asks, mut approvals) = questions::asker();
    prompt.questions = Some(Arc::new(asker));
    let config = session_config(turn, thread, worktree, capability).await?;
    let provider = factory.provider(thread.provider.into());
    let mut lease = match factory
        .registry()
        .session(ThreadId(thread.id), config, provider)
        .await
    {
        Ok(lease) => lease,
        Err(error) => {
            tracing::warn!(turn_id = %turn.id, error = %error, "failed to open provider session");
            return Ok(failed(PROVIDER_FAILED));
        }
    };
    let mut events = match lease.send(prompt).await {
        Ok(events) => events,
        Err(error) => {
            tracing::warn!(turn_id = %turn.id, error = %error, "failed to send prompt");
            return Ok(failed(PROVIDER_FAILED));
        }
    };
    // stored so restart recovery can end a provider its dead worker left behind
    set_process_identity(turn.id, lease.process_group_id()).await?;

    let mut coalescer = Coalescer::new(SignedDuration::from_millis(WRITE_INTERVAL_MS));
    let mut interrupt_checks = tokio::time::interval(INTERRUPT_CHECK);
    let mut interrupted = false;
    let mut delivered: HashSet<Ulid> = HashSet::new();
    // open questions the provider is waiting on; dropping a sender answers it `Expired`
    let mut waiting: Vec<(Ulid, oneshot::Sender<AskReply>)> = Vec::new();
    let mut asks_open = true;
    let mut approvals_open = true;
    let mut pending: Vec<(Ulid, oneshot::Sender<questions::ApprovalReply>)> = Vec::new();
    let end = loop {
        laravel::task::select! {
            event = events.next() => {
                let Some(event) = event else {
                    break failed(PROVIDER_FAILED);
                };
                if matches!(event,providers::ProviderEvent::WaitingOnTasks(true)) && !interrupted {
                    let ids=writer.running_background();
                    if !ids.is_empty(){
                        writer.flush().await?;
                        let lease = lease.park();
                        laravel::task::spawn(async move {
                            if let Err(error)=background::listen(&ids,lease,events).await{
                                tracing::warn!(%error,"background session ended unexpectedly");
                            }
                            if let Err(error)=background::fail_remaining(&ids).await{
                                tracing::error!(%error,"failed to settle background tasks");
                            }
                        });
                        return Ok(TurnEnd::Completed)
                    }
                }
                if let Some(end) = writer.apply(event) {
                    break end;
                }
                if writer.is_dirty() {
                    coalescer.mark(laravel::now().timestamp());
                }
            }
            approval = approvals.next(), if approvals_open => match approval {
                Some((request, reply)) if !interrupted => {
                    let id = crate::approvals::open(thread.id, turn.id, &request).await?;
                    pending.push((id, reply));
                }
                Some(_) => {},
                None => approvals_open = false,
            },
            asked = asks.next(), if asks_open => match asked {
                Some((request, reply)) => {
                    let question_id = questions::open(thread.id, turn.id, &request).await?;
                    if interrupted {
                        // the reply is stopping; the question stays open for a later answer
                        let _ = reply.send(AskReply::Expired);
                    } else {
                        waiting.push((question_id, reply));
                    }
                }
                // every asker is gone (Claude clears its handler in `close_turn`); without
                // this the arm would return `None` on every poll and spin the worker
                None => asks_open = false,
            },
            _ = interrupt_checks.tick() => {
                if !interrupted && Turn::find_or_fail(turn.id).await?.interrupt_requested {
                    interrupted = true;
                    pending.clear();
                    // unblocks a provider parked in its ask callback; the rows stay Open
                    for (_, reply) in waiting.drain(..) {
                        let _ = reply.send(AskReply::Expired);
                    }
                    if let Err(error) = lease.interrupt().await {
                        tracing::warn!(turn_id = %turn.id, error = %error, "failed to interrupt provider");
                    }
                }
                // a stopping reply takes nothing more; `finish` returns the steers to the queue
                if !interrupted {
                    deliver_steers(turn, thread, &mut **lease, &mut delivered).await?;
                    settle_questions(&mut waiting).await?;
                    settle_approvals(&mut pending).await?;
                    // a value handed over now must be known before the reply's next event
                    writer.reload_redactions().await?;
                }
            }
        }
        if coalescer.due(laravel::now().timestamp()) {
            writer.flush().await?;
            coalescer.flushed();
        }
    };
    drop(events);
    drop(lease);
    Ok(end)
}

async fn settle_approvals(
    pending: &mut Vec<(Ulid, oneshot::Sender<questions::ApprovalReply>)>,
) -> laravel::Result<()> {
    for index in (0..pending.len()).rev() {
        let Some(row) = crate::models::Approval::find(pending[index].0).await? else {
            pending.swap_remove(index);
            continue;
        };
        if let Some(Json(decision)) = row.decision {
            let (_, reply) = pending.swap_remove(index);
            let _ = reply.send((decision, row.feedback));
        }
    }
    Ok(())
}

/// Hands each settled question's reply to the provider waiting on it. An answer the provider no
/// longer waits for stays undelivered, so the next turn carries it.
async fn settle_questions(
    waiting: &mut Vec<(Ulid, oneshot::Sender<AskReply>)>,
) -> laravel::Result<()> {
    let mut still_open = Vec::with_capacity(waiting.len());
    for (question_id, reply) in waiting.drain(..) {
        match questions::settle(question_id).await? {
            None => still_open.push((question_id, reply)),
            Some(settled) => {
                let answered = matches!(settled, AskReply::Answered(_));
                if reply.send(settled).is_ok() && answered {
                    questions::mark_delivered(question_id).await?;
                }
            }
        }
    }
    *waiting = still_open;
    Ok(())
}

/// Writes the queued messages marked for this turn into the running provider, oldest first.
/// A delivered one becomes a user message; one the provider refuses goes back to the queue.
async fn deliver_steers(
    turn: &Turn,
    thread: &Thread,
    session: &mut dyn Session,
    delivered: &mut HashSet<Ulid>,
) -> laravel::Result<()> {
    let steered = QueuedMessage::query()
        .filter(QueuedMessage::thread_id.eq(thread.id) & QueuedMessage::turn_id.eq(Some(turn.id)))
        .order_by(QueuedMessage::created_at.asc())
        .order_by(QueuedMessage::id.asc())
        .get()
        .await?;
    for queued in steered {
        if !delivered.insert(queued.id) {
            continue;
        }
        let attachments = Attachment::query()
            .filter(Attachment::queued_message_id.eq(queued.id))
            .order_by(Attachment::created_at.asc())
            .order_by(Attachment::id.asc())
            .get()
            .await?;
        let (attachment_text, images, files) = attachments::prompt_parts_of(&attachments);
        let prompt = Prompt {
            text: queued.content.clone(),
            attachment_text,
            images,
            files,
            checklist: None,
            questions: None,
        };
        match session.steer(prompt).await {
            Ok(()) => record_delivery(thread.id, turn.id, queued, &attachments).await?,
            Err(error) => {
                tracing::warn!(turn_id = %turn.id, error = %error, "failed to steer provider");
                // steerable again: the user may mark it once more in this turn
                delivered.remove(&queued.id);
                release_steer(queued).await?;
            }
        }
    }
    Ok(())
}

async fn record_delivery(
    thread_id: Ulid,
    turn_id: Ulid,
    queued: QueuedMessage,
    attachments: &[Attachment],
) -> laravel::Result<()> {
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let now = stored_precision(laravel::now().timestamp());
        let message = create!(Message {
            thread_id,
            role: Role::User,
            content: queued.content.as_str(),
            streaming: false,
            events_truncated: false,
            created_at: now,
        })
        .await?;
        changes::record(Entity::Message((&message).into())).await?;
        for attachment in attachments {
            let mut attachment = attachment.clone();
            attachments::claim(&mut attachment, Some(message.id), None).await?;
        }
        let queued_id = queued.id.to_string();
        // a follow-up steered into this turn gives it the values it carried
        secrets::bind_queued(queued.id, turn_id).await?;
        queued.clone().delete().await?;
        changes::record_delete(EntityKind::QueuedMessage, &queued_id).await?;
        let mut thread = Thread::find_or_fail(thread_id).await?;
        update!(thread {
            archived_at: None,
            last_message_at: now,
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;
        Ok(())
    })
    .await
}

async fn release_steer(mut queued: QueuedMessage) -> laravel::Result<()> {
    update!(queued { turn_id: None }).await?;
    changes::record(Entity::QueuedMessage((&queued).into())).await?;
    Ok(())
}

async fn session_config(
    turn: &Turn,
    thread: &Thread,
    worktree: Option<&Worktree>,
    capability: &str,
) -> laravel::Result<SessionConfig> {
    let home = git::runner_home();
    let (cwd, git_dirs) = match worktree {
        Some(worktree) => {
            let path = worktree
                .path
                .as_deref()
                .ok_or_else(|| laravel::Error::msg("The worktree has no checkout."))?;
            let cwd = git::resolved(Path::new(path));
            let common = git::common_dir(&cwd).await?;
            let own = git::git_dir(&cwd).await?;
            // the sandbox drops a readable path that doesn't exist, and a missing hooks folder
            // could then be created inside the writable git folder
            std::fs::create_dir_all(common.join("hooks"))?;
            (cwd, Some(GitDirs { common, own }))
        }
        None => {
            let chat = home.join("chats").join(thread.id.to_string());
            std::fs::create_dir_all(&chat)?;
            (git::resolved(&chat), None)
        }
    };
    // the sandbox drops a readable path that doesn't exist
    secrets::create_folder(&home, thread.id)?;
    let instructions = [
        thread_instructions(thread.id),
        checklist_instructions(thread.provider.into()),
    ]
    .join("\n\n");
    let mut policy = policy(&home, &cwd, git_dirs.as_ref(), thread.id);
    policy.writable.push(crate::provider_sandbox::prepare(
        &home,
        thread.provider.into(),
    )?);
    Ok(SessionConfig {
        thread_id: ThreadId(thread.id),
        permission_revision: thread.permission_revision,
        model_options: turn.model_options.0.clone(),
        interaction_mode: thread.interaction_mode.0,
        permission_mode: thread.permission_mode.0,
        policy,
        cwd,
        sandbox: Arc::from(sandbox::native()),
        model: turn.model.clone(),
        resume: thread.provider_session_id.clone(),
        fork: thread.pending_fork.as_ref().map(|v| v.0.clone()),
        instructions,
        mcp: McpConfig {
            servers: crate::mcp_servers::enabled(thread.provider.into())?,
            url: format!("http://127.0.0.1:{}/api/mcp", laravel::config().server.port),
            bearer: capability.to_owned(),
        },
    })
}

/// A worktree checkout's git folders, symlinks resolved.
pub struct GitDirs {
    pub common: PathBuf,
    /// `<common>/worktrees/<id>` for a linked worktree.
    pub own: PathBuf,
}

/// The turn's sandbox. `home` and `cwd` must already be resolved, since the sandbox refuses a
/// symlinked path.
pub fn policy(
    home: &Path,
    cwd: &Path,
    git_dirs: Option<&GitDirs>,
    thread_id: Ulid,
) -> sandbox::Policy {
    let mut writable = vec![cwd.to_path_buf()];
    writable.extend(git_dirs.map(|dirs| dirs.common.clone()));
    let thread = thread_id.to_string();
    let mut readable = vec![
        home.join("attachments").join(&thread),
        home.join("secrets").join(&thread),
        home.join("tools"),
    ];
    readable.extend(git_dirs.map(git_read_only).unwrap_or_default());
    sandbox::Policy {
        writable,
        readable,
        hidden: crate::provider_sandbox::hidden(home),
        memory_max_bytes: Some(MEMORY_MAX_BYTES),
        allow_network: true,
    }
}

/// What git runs or reads config from outside this turn's sandbox: the user's checkout, other
/// worktrees, and later turns. Objects, refs, the index and logs stay writable.
fn git_read_only(dirs: &GitDirs) -> Vec<PathBuf> {
    // a symlink here would make the sandbox refuse every later turn, and a turn can plant one
    let entries = |folder: PathBuf| -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect()
    };
    let mut paths = vec![dirs.common.join("config"), dirs.common.join("hooks")];
    // another worktree's `commondir` or `config.worktree` would redirect or configure git there
    paths.extend(
        entries(dirs.common.join("worktrees"))
            .into_iter()
            .filter(|admin| *admin != dirs.own),
    );
    for module in entries(dirs.common.join("modules")) {
        paths.extend([module.join("config"), module.join("hooks")]);
    }
    paths.push(dirs.own.join("config.worktree"));
    paths
        .into_iter()
        .filter(|path| path.symlink_metadata().is_ok_and(|meta| !meta.is_symlink()))
        .collect()
}

pub fn thread_instructions(thread_id: Ulid) -> String {
    format!(
        "This thread's id is {thread_id}. To get a credential from the user, call the vekktor request_secret tool; never ask for one in chat. Use the vekktor publish_canvas tool for self-contained HTML screens. Set waiting for a decision, put data-choice on each option and use a data-multiselect container for multiple choices. The viewer handles clicks and Submit. End your turn after publishing a decision."
    )
}

/// Not in `protocol::Turn`, so no change row.
async fn set_process_identity(
    turn_id: Ulid,
    identity: Option<ProcessIdentity>,
) -> laravel::Result<()> {
    let mut turn = Turn::find_or_fail(turn_id).await?;
    update!(turn {
        process_identity: identity.map(Json)
    })
    .await?;
    Ok(())
}

/// Finishes a pending or running turn as failed, closing the checklist writer it opened and
/// forgetting its provider process; a finished or missing turn is left alone.
pub async fn fail(turn_id: TurnId, message: &str) -> laravel::Result<()> {
    let Some(turn) = Turn::find(turn_id.0).await? else {
        return Ok(());
    };
    if !matches!(turn.status, TurnStatus::Pending | TurnStatus::Running) {
        return Ok(());
    }
    let thread = ThreadId(turn.thread_id);
    Box::pin(db::transaction_with_attempts(
        WRITE_ATTEMPTS,
        async |_tx| match checklist::open_writer(&turn).await? {
            Some(writer_id) => checklist::close(thread, &writer_id, CloseReason::Failed).await,
            None => Ok(()),
        },
    ))
    .await?;
    set_process_identity(turn.id, None).await?;
    threads::finish_turn(turn, failed(message)).await
}

/// Fails what a dead `queue:work` was running: its turns (after ending their provider process
/// groups), provider sign-ins and updates (re-dispatching the turns an update held), and the
/// checklist writers. Only safe while no worker runs. Returns how many turns it failed.
pub async fn recover() -> laravel::Result<usize> {
    crate::canvas::expire(true).await?;
    use crate::models::{Task, TaskStatus};
    for mut task in Task::query()
        .filter(Task::background.eq(true) & Task::status.eq(TaskStatus::Running))
        .get()
        .await?
    {
        db::transaction(async move |_| {
            update!(task {
                status: TaskStatus::Failed,
                completed_at: Some(laravel::now().timestamp())
            })
            .await?;
            changes::record(Entity::Task((&task).into())).await?;
            Ok(())
        })
        .await?;
    }
    let running = Turn::query()
        .filter(Turn::status.eq(TurnStatus::Running))
        .get()
        .await?;
    let count = running.len();
    for turn in running {
        if let Some(Json(identity)) = &turn.process_identity {
            kill_process_group(turn.id, identity);
        }
        set_process_identity(turn.id, None).await?;
        threads::recover_turn(turn, failed(RUNNER_RESTARTED)).await?;
    }

    let tasks = ProviderTask::query()
        .filter(
            ProviderTask::status.eq(ProviderTaskStatus::Running)
                | ProviderTask::status.eq(ProviderTaskStatus::Waiting),
        )
        .get()
        .await?;
    let mut interrupted_updates = Vec::new();
    for task in tasks {
        if task.kind == ProviderTaskKind::Update {
            interrupted_updates.push(task.provider);
        }
        let id = task.id;
        db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
            let mut task = ProviderTask::find_or_fail(id).await?;
            update!(task {
                status: ProviderTaskStatus::Failed,
                error: Some(PROVIDER_TASK_RESTARTED.to_owned()),
                completed_at: Some(stored_precision(laravel::now().timestamp())),
                response: None,
            })
            .await?;
            changes::record(Entity::ProviderTask((&task).into())).await?;
            Ok(())
        })
        .await?;
    }
    for provider in interrupted_updates {
        dispatch_held_turns(provider).await?;
    }

    let writers = ChecklistRow::query()
        .filter(ChecklistRow::cursor.is_not_null())
        .get()
        .await?;
    for header in writers {
        let thread = ThreadId(header.thread_id);
        db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
            checklist::recover_writer(Some(thread)).await
        })
        .await?;
    }
    Ok(count)
}

/// SIGKILLs the stored group only while its leader still has the stored start token, so a pid
/// reused by another process (after a reboot, say) is left alone.
fn kill_process_group(turn_id: Ulid, identity: &ProcessIdentity) {
    let pgid = identity.pgid;
    if let Err(error) = identity.kill_if_current() {
        tracing::warn!(turn_id = %turn_id, pgid, error = %error, "failed to kill provider process group");
    }
}

/// Dispatches the open turn of each live thread in the worktree; called when its setup ends.
pub async fn dispatch_pending(worktree_id: Ulid, setup: SetupStatus) -> laravel::Result<()> {
    let threads = Thread::query()
        .filter(Thread::worktree_id.eq(worktree_id) & Thread::deleted_at.is_null())
        .get()
        .await?;
    for thread in threads {
        let Some(turn) = threads::latest_turn(thread.id).await? else {
            continue;
        };
        if turn.status == TurnStatus::Pending {
            RunTurn {
                turn_id: TurnId(turn.id),
            }
            .dispatch()
            .await?;
        } else if setup == SetupStatus::Ready
            && turn.status == TurnStatus::Failed
            && turn.started_at.is_none()
            && turn.error.as_deref() == Some(SETUP_FAILED)
        {
            threads::promote_unless_archived(&thread, false).await?;
        }
    }
    Ok(())
}

fn failed(message: &str) -> TurnEnd {
    TurnEnd::Failed {
        error: message.to_owned(),
        usage_resets_at: None,
        usage_limited: false,
    }
}
