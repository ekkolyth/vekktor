use laravel::db;
use laravel::model::{create, update};
use laravel::str::Ulid;
use laravel::time::Timestamp;
use protocol::{
    CommandId, CreateThread, Entity, EntityKind, MessageId, Provider, SendMessage, ThreadId,
    TurnId, WorktreeChoice,
};

use crate::attachments;
use crate::changes;
use crate::checklist::{self, RootOutcome};
use crate::commands::{self, WRITE_ATTEMPTS};
use crate::errors::{ApiError, NOT_FOUND_FALLBACK};
use crate::jobs::{RefreshPrLinks, RunTurn};
use crate::models::{
    self, Approval, Attachment, Message, Project, Question, QuestionStatus, QueuedMessage, Role,
    SetupStatus, Task, TaskStatus, Thread, ToolEvent, Turn, TurnStatus, Worktree,
};
use crate::questions;
use crate::queued::is_edit_held;
use crate::secrets;
use crate::worktrees::{self, REPOSITORY_NOT_READY, stored_precision};

/// Matches EkkoOS `MAX_CONTENT_LENGTH`, which counts UTF-16 units (JS `.length`).
const MAX_CONTENT_LENGTH: usize = 8000;
const PLACEHOLDER_WORDS: usize = 6;
const MAX_THREAD_TITLE_LENGTH: usize = 60;
pub const PAGE_SIZE: u64 = 50;

pub const SETUP_FAILED: &str = "This worktree's setup failed. Retry it before sending.";
pub const WORKTREES_NEED_A_PROJECT: &str = "Worktrees need a project.";
pub const WORKTREE_REMOVED: &str = "That worktree was removed. Pick another one.";

#[derive(Clone, Debug, PartialEq)]
pub enum TurnEnd {
    Completed,
    Interrupted,
    Failed {
        error: String,
        usage_resets_at: Option<Timestamp>,
        usage_limited: bool,
    },
}

fn now() -> Timestamp {
    stored_precision(laravel::now().timestamp())
}

pub fn parse_content(content: &str) -> Result<String, ApiError> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(ApiError::Invalid("Write a message first.".to_owned()));
    }
    if trimmed.encode_utf16().count() > MAX_CONTENT_LENGTH {
        return Err(ApiError::Invalid("That message is too long.".to_owned()));
    }
    Ok(trimmed.to_owned())
}

pub fn require_model(provider: Provider, model: &str) -> Result<(), ApiError> {
    if protocol::catalog::models(provider)
        .iter()
        .any(|known| known.id == model)
    {
        Ok(())
    } else {
        Err(ApiError::Invalid("That model isn't available.".to_owned()))
    }
}

/// Stands in until the provider's suggested title arrives.
pub fn placeholder_title(message: &str) -> String {
    message
        .split_whitespace()
        .take(PLACEHOLDER_WORDS)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_THREAD_TITLE_LENGTH)
        .collect()
}

/// A provider's suggested title or a rename: collapsed whitespace, no wrapping quotes or
/// trailing period.
pub fn normalize_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_start_matches(['"', '\'', '`'])
        .trim_end_matches(['"', '\'', '`', '.'])
        .trim()
        .chars()
        .take(MAX_THREAD_TITLE_LENGTH)
        .collect()
}

pub(crate) async fn live_thread(id: Ulid) -> laravel::Result<Thread> {
    match Thread::find(id).await? {
        Some(thread) if thread.deleted_at.is_none() => Ok(thread),
        _ => Err(ApiError::not_found::<Thread>().into()),
    }
}

pub async fn create(input: CreateThread) -> laravel::Result<()> {
    if input.project_id.is_none() && !matches!(input.worktree, WorktreeChoice::New) {
        return Err(ApiError::Invalid(WORKTREES_NEED_A_PROJECT.to_owned()).into());
    }
    crate::model_catalog::validate(input.provider, &input.model, &input.model_options).await?;
    let message = parse_content(&input.content)?;

    commands::once(input.command_id, async move {
        let worktree = match input.project_id {
            Some(project_id) => Some(thread_worktree(project_id.0, &input.worktree).await?),
            None => None,
        };
        let attachments = attachments::consume(&input.attachment_ids, input.id.0).await?;
        let now = now();
        let mut thread = create!(Thread {
            id: input.id.0,
            project_id: input.project_id.map(|project_id| project_id.0),
            worktree_id: worktree.map(|worktree| worktree.id),
            title: placeholder_title(&message),
            provider: models::Provider::from(input.provider),
            interaction_mode: db::Json(input.interaction_mode),
            permission_mode: laravel::db::Json(input.permission_mode),
            model_options: db::Json(input.model_options.clone()),
            model: input.model.as_str(),
            provider_session_id: None,
            read_at: Some(now),
            created_at: now,
            last_message_at: now,
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;
        start_thread_turn(
            &mut thread,
            &message,
            &input.model,
            &attachments,
            None,
            false,
        )
        .await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// The worktree a new thread in `project_id` runs in: the chosen one, or a new one.
async fn thread_worktree(project_id: Ulid, choice: &WorktreeChoice) -> laravel::Result<Worktree> {
    let project = Project::find(project_id)
        .await?
        .filter(|project| project.removed_at.is_none())
        .ok_or_else(|| ApiError::Invalid(REPOSITORY_NOT_READY.to_owned()))?;
    match choice {
        WorktreeChoice::New => worktrees::create(&project).await,
        WorktreeChoice::Main => worktrees::main_checkout(&project).await,
        WorktreeChoice::FromBranch(branch) => worktrees::from_branch(&project, Some(branch)).await,
        WorktreeChoice::Existing(id) => {
            let worktree = Worktree::find(id.0)
                .await?
                .filter(|worktree| worktree.project_id == project.id)
                .ok_or_else(ApiError::not_found::<Worktree>)?;
            if worktree.removed_at.is_some() {
                return Err(ApiError::Invalid(WORKTREE_REMOVED.to_owned()).into());
            }
            if worktree.setup_status == SetupStatus::Failed {
                return Err(ApiError::SetupNotReady(SETUP_FAILED.to_owned()).into());
            }
            Ok(worktree)
        }
    }
}

pub async fn send(thread_id: ThreadId, input: SendMessage) -> laravel::Result<()> {
    live_thread(thread_id.0).await?;
    commands::once(input.command_id, async move {
        let mut thread = live_thread(thread_id.0).await?;
        crate::model_catalog::validate(thread.provider.into(), &input.model, &input.model_options)
            .await?;
        let content = parse_content(&input.content)?;
        if let Some(worktree_id) = thread.worktree_id {
            let worktree = Worktree::find_or_fail(worktree_id).await?;
            // A removed worktree is recreated with a fresh setup, so its old failure doesn't count.
            if worktree.removed_at.is_none() && worktree.setup_status == SetupStatus::Failed {
                return Err(ApiError::SetupNotReady(SETUP_FAILED.to_owned()).into());
            }
        }
        let attachments = attachments::consume(&input.attachment_ids, thread.id).await?;
        thread.model_options = db::Json(input.model_options);
        send_thread_message(&mut thread, &content, &input.model, &attachments).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn stop_background(thread_id: ThreadId, command_id: CommandId) -> laravel::Result<()> {
    commands::once(command_id, async move {
        let thread = live_thread(thread_id.0).await?;
        for mut task in Task::query()
            .filter(
                Task::thread_id.eq(thread.id)
                    & Task::background.eq(true)
                    & Task::status.eq(TaskStatus::Running),
            )
            .get()
            .await?
        {
            update!(task {
                stop_requested: true
            })
            .await?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn interrupt(thread_id: ThreadId, command_id: CommandId) -> laravel::Result<()> {
    live_thread(thread_id.0).await?;
    commands::once(command_id, async move {
        let thread = live_thread(thread_id.0).await?;
        stop_active_turn(thread.id).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Only the latest turn counts: an older open turn can't exist once a newer one started.
pub async fn latest_turn(thread_id: Ulid) -> laravel::Result<Option<Turn>> {
    Turn::query()
        .filter(Turn::thread_id.eq(thread_id))
        .order_by(Turn::created_at.desc())
        .order_by(Turn::id.desc())
        .first()
        .await
}

pub async fn active_turn(thread_id: Ulid) -> laravel::Result<Option<Turn>> {
    Ok(latest_turn(thread_id)
        .await?
        .filter(|turn| matches!(turn.status, TurnStatus::Pending | TurnStatus::Running)))
}

/// The latest turn, when it stopped on a provider usage limit.
pub async fn limited_turn(thread_id: Ulid) -> laravel::Result<Option<Turn>> {
    Ok(latest_turn(thread_id)
        .await?
        .filter(|turn| turn.status == TurnStatus::Failed && turn.usage_limited))
}

async fn insert_turn(
    thread: &Thread,
    content: &str,
    model: &str,
    attachments: &[Attachment],
    hidden: bool,
) -> laravel::Result<Turn> {
    let now = now();
    let thread_id = thread.id;
    let message = create!(Message {
        thread_id,
        role: Role::User,
        content,
        streaming: false,
        events_truncated: false,
        hidden,
        created_at: now,
    })
    .await?;
    changes::record(Entity::Message((&message).into())).await?;
    for attachment in attachments {
        let mut attachment = attachment.clone();
        attachments::claim(&mut attachment, Some(message.id), None).await?;
    }
    let turn = create!(Turn {
        thread_id,
        status: TurnStatus::Pending,
        model_options: thread.model_options.clone(),
        model,
        interrupt_requested: false,

        usage_limited: false,
        user_message_id: message.id,
        created_at: now,
    })
    .await?;
    changes::record(Entity::Turn((&turn).into())).await?;
    Ok(turn)
}

/// Starts a turn on `thread` and queues its `RunTurn`, which is pushed when the caller's
/// transaction commits. A removed worktree is recreated under its old name and branch.
pub async fn start_thread_turn(
    thread: &mut Thread,
    content: &str,
    model: &str,
    attachments: &[Attachment],
    // where the attachments and any delivered secret values came from
    queued: Option<Ulid>,
    // kept out of the conversation view: a late answer or a continue the user didn't type
    hidden: bool,
) -> laravel::Result<Turn> {
    let turn = insert_turn(thread, content, model, attachments, hidden).await?;
    if let Some(queued_id) = queued {
        secrets::bind_queued(queued_id, turn.id).await?;
    }
    if let Some(worktree_id) = thread.worktree_id {
        let mut worktree = Worktree::find_or_fail(worktree_id).await?;
        if worktree.removed_at.is_some() {
            Box::pin(crate::archive::restore_branch(thread, &worktree)).await?;
            let restored = worktrees::restore(worktree).await?;
            // Outside the transaction, so `resume_setup` can tell whether a waiting run took it.
            db::after_commit(async move || worktrees::resume_setup(restored.id).await).await?;
        } else {
            update!(worktree {
                last_used_at: now()
            })
            .await?;
            changes::record(Entity::Worktree((&worktree).into())).await?;
        }
    }
    let model_options = thread.model_options.clone();
    update!(thread {
        model_options,
        archived_at: None,
        snoozed_until: None,
        continue_at: None,
        model,
        last_message_at: now(),
    })
    .await?;
    changes::record(Entity::Thread((&*thread).into())).await?;
    RunTurn {
        turn_id: TurnId(turn.id),
    }
    .dispatch()
    .await?;
    Ok(turn)
}

/// What `send_thread_message` did with the message.
pub enum Sent {
    Started(Turn),
    /// A reply is running: the message waits in the queue under this `QueuedMessage` id.
    Queued(Ulid),
}

pub async fn send_thread_message(
    thread: &mut Thread,
    content: &str,
    model: &str,
    attachments: &[Attachment],
) -> laravel::Result<Sent> {
    send_or_queue(thread, content, model, attachments, false).await
}

pub(crate) async fn send_or_queue(
    thread: &mut Thread,
    content: &str,
    model: &str,
    attachments: &[Attachment],
    hidden: bool,
) -> laravel::Result<Sent> {
    if active_turn(thread.id).await?.is_none()
        && (!hidden
            || QueuedMessage::query()
                .filter(QueuedMessage::thread_id.eq(thread.id))
                .first()
                .await?
                .is_none())
    {
        return start_thread_turn(thread, content, model, attachments, None, hidden)
            .await
            .map(Sent::Started);
    }
    let queued = create!(QueuedMessage {
        hidden,
        thread_id: thread.id,
        content,
        model,
        model_options: thread.model_options.clone(),
        send_now_requested: false,
        created_at: now(),
    })
    .await?;
    if !hidden {
        changes::record(Entity::QueuedMessage((&queued).into())).await?;
    }
    for attachment in attachments {
        let mut attachment = attachment.clone();
        attachments::claim(&mut attachment, None, Some(queued.id)).await?;
    }
    Ok(Sent::Queued(queued.id))
}

/// `false` when no reply was running.
pub async fn stop_active_turn(thread_id: Ulid) -> laravel::Result<bool> {
    Box::pin(db::transaction_with_attempts(
        WRITE_ATTEMPTS,
        async move |_tx| {
            let Some(mut turn) = active_turn(thread_id).await? else {
                return Ok(false);
            };
            if turn.status == TurnStatus::Pending {
                // No process exists yet, and a stopped runner would never end it.
                finish(turn, TurnEnd::Interrupted, None, false).await?;
            } else {
                update!(turn {
                    interrupt_requested: true
                })
                .await?;
                changes::record(Entity::Turn((&turn).into())).await?;
                checklist::interrupt_roots(&turn).await?;
            }
            Ok(true)
        },
    ))
    .await
}

pub async fn finish_turn(turn: Turn, end: TurnEnd) -> laravel::Result<()> {
    finish(turn, end, None, false).await
}

pub(crate) async fn recover_turn(turn: Turn, failure: TurnEnd) -> laravel::Result<()> {
    finish(turn, failure, None, true).await
}

/// Finishes the turn only while `writer_id` still owns its checklist root; a stale writer
/// leaves the turn untouched.
pub async fn finish_turn_for_writer(
    turn: Turn,
    end: TurnEnd,
    writer_id: &str,
) -> laravel::Result<()> {
    finish(turn, end, Some(writer_id), false).await
}

async fn finish(
    turn: Turn,
    end: TurnEnd,
    writer_id: Option<&str>,
    restarting: bool,
) -> laravel::Result<()> {
    let turn_id = turn.id;
    let thread_id = turn.thread_id;
    let writer_id = writer_id.map(str::to_owned);
    Box::pin(db::transaction_with_attempts(
        WRITE_ATTEMPTS,
        async move |_tx| {
            // Re-read: the caller's copy may predate an interrupt request or another finish.
            let mut turn = Turn::find_or_fail(turn_id).await?;
            if !matches!(turn.status, TurnStatus::Pending | TurnStatus::Running) {
                return Ok(());
            }
            let resume = restarting
                && !turn.interrupt_requested
                && turn.restart_attempt < 2
                && Thread::find(turn.thread_id).await?.is_some_and(|t| {
                    t.provider_session_id.is_some()
                        && t.archived_at.is_none()
                        && t.deleted_at.is_none()
                });
            let (status, error, usage_resets_at, usage_limited) = match end.clone() {
                _ if turn.interrupt_requested || resume => {
                    (TurnStatus::Interrupted, None, None, false)
                }
                TurnEnd::Completed => (TurnStatus::Completed, None, None, false),
                TurnEnd::Interrupted => (TurnStatus::Interrupted, None, None, false),
                TurnEnd::Failed {
                    error,
                    usage_resets_at,
                    usage_limited,
                } => (
                    TurnStatus::Failed,
                    Some(error),
                    usage_resets_at,
                    usage_limited,
                ),
            };
            if let Some(writer_id) = writer_id.as_deref() {
                let outcome = match status {
                    TurnStatus::Completed => RootOutcome::Completed,
                    TurnStatus::Interrupted => RootOutcome::Interrupted,
                    _ => RootOutcome::Failed,
                };
                if !checklist::finish_root(&turn, outcome, Some(writer_id)).await? {
                    return Ok(());
                }
            }
            if let Some(message_id) = turn.assistant_message_id {
                for mut tool in models::ToolEvent::query()
                    .filter(
                        models::ToolEvent::message_id.eq(message_id)
                            & models::ToolEvent::progress.is_not_null(),
                    )
                    .get()
                    .await?
                {
                    update!(tool { progress: None }).await?;
                    changes::record(Entity::ToolEvent((&tool).into())).await?;
                }
            }
            crate::plans::finish(&mut turn, status).await?;
            crate::approvals::cancel(turn.id).await?;
            let now = now();
            update!(turn {
                status,
                completed_at: Some(now),
                error: error.clone(),
                usage_limited,
                usage_resets_at,
            })
            .await?;
            changes::record(Entity::Turn((&turn).into())).await?;
            // a value lives until the end of the turn that received it, whatever the end
            secrets::delete_for_turn(turn.id).await?;
            // best effort: a queue outage must not undo the turn's completion
            if let Err(error) = (RefreshPrLinks {
                thread_id: Some(ThreadId(turn.thread_id)),
            })
            .dispatch()
            .await
            {
                tracing::error!(%error, "failed to queue pr link refresh");
            }
            // a steer the reply never took waits in the queue for the next turn
            let undelivered = QueuedMessage::query()
                .filter(QueuedMessage::turn_id.eq(Some(turn.id)))
                .get()
                .await?;
            for mut queued in undelivered {
                update!(queued { turn_id: None }).await?;
                changes::record(Entity::QueuedMessage((&queued).into())).await?;
            }

            if let Some(message_id) = turn.assistant_message_id
                && let Some(mut assistant) = Message::find(message_id).await?
            {
                update!(assistant {
                    streaming: false,
                    error: error.clone(),
                })
                .await?;
                changes::record(Entity::Message((&assistant).into())).await?;
                let running = Task::query()
                    .filter(Task::message_id.eq(message_id) & Task::status.eq(TaskStatus::Running))
                    .get()
                    .await?;
                let task_status = if status == TurnStatus::Interrupted {
                    TaskStatus::Stopped
                } else {
                    TaskStatus::Failed
                };
                for mut task in running {
                    if task.background && status == TurnStatus::Completed {
                        continue;
                    }
                    update!(task {
                        status: task_status,
                        completed_at: Some(now),
                    })
                    .await?;
                    changes::record(Entity::Task((&task).into())).await?;
                }
            }

            let Some(mut thread) = Thread::find(turn.thread_id).await? else {
                return Ok(());
            };
            if thread.deleted_at.is_some() {
                return Ok(());
            }
            if restarting {
                if turn.interrupt_requested
                    || thread.archived_at.is_some()
                    || Question::query()
                        .filter(
                            Question::thread_id.eq(thread.id)
                                & Question::status.eq(QuestionStatus::Open),
                        )
                        .first()
                        .await?
                        .is_some()
                {
                    return Ok(());
                }
                if questions::deliver_owed(&mut thread).await? || !resume {
                    return Ok(());
                }
                // Reserve the continuation in this transaction before the queue can advance.
                thread.model_options = turn.model_options.clone();
                let mut next = start_thread_turn(
                    &mut thread,
                    crate::thread_lifecycle::CONTINUE_PROMPT,
                    &turn.model,
                    &[],
                    None,
                    true,
                )
                .await?;
                update!(next {
                    restart_attempt: turn.restart_attempt + 1
                })
                .await?;
                return Ok(());
            }
            let stopped = status == TurnStatus::Interrupted || usage_limited;
            // an answer or Resume the user gave after this reply stopped goes ahead of the queue;
            // after a stop or usage limit it stays owed until a later turn ends unstopped
            if !stopped
                && thread.archived_at.is_none()
                && questions::deliver_owed(&mut thread).await?
            {
                return Ok(());
            }
            if promote_unless_archived(&thread, stopped).await? {
                return Ok(());
            }
            update!(thread {
                last_message_at: now
            })
            .await?;
            changes::record(Entity::Thread((&thread).into())).await?;
            Ok(())
        },
    ))
    .await?;
    // on every path: the turn may have ended elsewhere, and clearing twice is harmless
    secrets::scrub_after_commit(thread_id).await
}

/// An archived thread never starts a turn.
pub async fn promote_unless_archived(thread: &Thread, stopped: bool) -> laravel::Result<bool> {
    if thread.archived_at.is_some() {
        return Ok(false);
    }
    promote_queued(thread.id, stopped).await
}

/// A stopped or usage-limited reply holds the queue unless a message asked to go now.
///
/// `stop_active_turn`, `finish`, and `promote_queued` call each other inside nested
/// transactions; their futures are boxed so the combined future doesn't overflow the stack.
pub async fn promote_queued(thread_id: Ulid, stopped: bool) -> laravel::Result<bool> {
    Box::pin(db::transaction_with_attempts(
        WRITE_ATTEMPTS,
        async move |_tx| {
            let now = now();
            let queue: Vec<QueuedMessage> = QueuedMessage::query()
                .filter(QueuedMessage::thread_id.eq(thread_id))
                .order_by(QueuedMessage::created_at.asc())
                .order_by(QueuedMessage::id.asc())
                .get()
                .await?
                .into_iter()
                .filter(|queued| queued.turn_id.is_none() && !is_edit_held(queued, now))
                .collect();
            let next = queue
                .iter()
                .find(|queued| queued.send_now_requested)
                .or(if stopped { None } else { queue.first() });
            let Some(next) = next.cloned() else {
                return Ok(false);
            };
            let mut thread = Thread::find_or_fail(thread_id).await?;
            if let Some(id) = thread.worktree_id {
                let worktree = Worktree::find_or_fail(id).await?;
                if worktree.removed_at.is_none() && worktree.setup_status != SetupStatus::Ready {
                    return Ok(false);
                }
            }
            let attachments = Attachment::query()
                .filter(Attachment::queued_message_id.eq(next.id))
                .order_by(Attachment::created_at.asc())
                .get()
                .await?;
            // The attachments move from the queued row to the new message before the row goes.
            thread.model_options = next.model_options.clone();
            start_thread_turn(
                &mut thread,
                &next.content,
                &next.model,
                &attachments,
                Some(next.id),
                next.hidden,
            )
            .await?;
            let id = next.id.to_string();
            next.delete().await?;
            changes::record_delete(EntityKind::QueuedMessage, &id).await?;
            Ok(true)
        },
    ))
    .await
}

/// Newest messages first by `created_at`, then `id`; the wire carries them oldest first. Only
/// the first page (`before` is `None`) carries the thread's checklist rows.
pub async fn page(
    thread_id: ThreadId,
    before: Option<MessageId>,
) -> laravel::Result<protocol::MessagePage> {
    db::transaction(async move |_tx| {
        let thread = live_thread(thread_id.0).await?;
        let mut query = Message::query().filter(Message::thread_id.eq(thread.id));
        let mut cursor = None;
        if let Some(before) = before {
            let found = Message::find(before.0)
                .await?
                .filter(|message| message.thread_id == thread.id)
                .ok_or_else(|| ApiError::NotFound(NOT_FOUND_FALLBACK.to_owned()))?;
            query = query.filter(
                Message::created_at.lt(found.created_at)
                    | (Message::created_at.eq(found.created_at) & Message::id.lt(found.id)),
            );
            cursor = Some(found);
        }
        let mut messages = query
            .order_by(Message::created_at.desc())
            .order_by(Message::id.desc())
            .limit(PAGE_SIZE + 1)
            .get()
            .await?;
        let has_more = messages.len() as u64 > PAGE_SIZE;
        messages.truncate(PAGE_SIZE as usize);
        messages.reverse();

        let ids: Vec<Ulid> = messages.iter().map(|message| message.id).collect();
        let (tool_events, tasks, attachments) = if ids.is_empty() {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            (
                ToolEvent::query()
                    .filter(ToolEvent::message_id.is_in(ids.clone()))
                    .order_by(ToolEvent::started_at.asc())
                    .get()
                    .await?,
                Task::query()
                    .filter(Task::message_id.is_in(ids.clone()))
                    .order_by(Task::started_at.asc())
                    .get()
                    .await?,
                Attachment::query()
                    .filter(Attachment::message_id.is_in(ids.into_iter().map(Some)))
                    .order_by(Attachment::created_at.asc())
                    .get()
                    .await?,
            )
        };
        let mut approvals_query = Approval::query()
            .filter(Approval::thread_id.eq(thread.id) & Approval::answered_at.is_not_null());
        if has_more && let Some(oldest) = messages.first() {
            approvals_query = approvals_query.filter(Approval::created_at.ge(oldest.created_at));
        }
        if let Some(cursor) = &cursor {
            approvals_query = approvals_query.filter(Approval::created_at.lt(cursor.created_at));
        }
        let approvals = approvals_query
            .order_by(Approval::created_at.asc())
            .get()
            .await?;
        let mut questions_query = Question::query()
            .filter(Question::thread_id.eq(thread.id) & Question::status.ne(QuestionStatus::Open));
        if has_more && let Some(oldest) = messages.first() {
            questions_query = questions_query.filter(Question::created_at.ge(oldest.created_at));
        }
        if let Some(cursor) = &cursor {
            questions_query = questions_query.filter(Question::created_at.lt(cursor.created_at));
        }
        let questions = questions_query
            .order_by(Question::created_at.asc())
            .get()
            .await?;
        let turn_ids: Vec<Ulid> = messages
            .iter()
            .filter_map(|message| message.turn_id)
            .collect();
        let turns = Turn::query()
            .filter(Turn::id.is_in(turn_ids))
            .order_by(Turn::created_at.asc())
            .get()
            .await?;
        let (checklist, checklist_tasks, checklist_agent_runs) = match before {
            None => match checklist::view(ThreadId(thread.id)).await? {
                Some((checklist, tasks, runs)) => (Some(checklist), tasks, runs),
                None => (None, Vec::new(), Vec::new()),
            },
            Some(_) => (None, Vec::new(), Vec::new()),
        };
        Ok(protocol::MessagePage {
            messages: messages.iter().map(Into::into).collect(),
            tool_events: tool_events.iter().map(Into::into).collect(),
            tasks: tasks.iter().map(Into::into).collect(),
            attachments: attachments.iter().map(Into::into).collect(),
            approvals: approvals.iter().map(Into::into).collect(),
            questions: questions.iter().map(Into::into).collect(),
            turns: turns.iter().map(Into::into).collect(),
            checklist,
            checklist_tasks,
            checklist_agent_runs,
            has_more,
        })
    })
    .await
}

pub async fn fork(input: protocol::Fork) -> laravel::Result<()> {
    commands::once(input.command_id, async move {
        let reply = Message::find_or_fail(input.message_id.0).await?;
        let original = live_thread(reply.thread_id).await?;
        if reply.role != Role::Assistant || reply.streaming || reply.hidden || reply.error.is_some()
        {
            return Err(ApiError::Invalid("Choose a completed reply.".into()).into());
        }
        let now = now();
        let thread = create!(Thread {
            id: input.thread_id.0,
            forked_from: Some(db::Json(protocol::ForkOrigin {
                thread_id: ThreadId(original.id),
                message_id: input.message_id
            })),
            pending_fork: reply.fork_point.clone(),
            permission_revision: 1,
            project_id: original.project_id,
            worktree_id: original.worktree_id,
            title: format!("Fork · {}", original.title)
                .chars()
                .take(MAX_THREAD_TITLE_LENGTH)
                .collect::<String>(),
            provider: original.provider,
            interaction_mode: original.interaction_mode,
            model_options: original.model_options.clone(),
            model: original.model.as_str(),
            read_at: Some(now),
            created_at: now,
            last_message_at: now,
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;
        let history = Message::query()
            .filter(Message::thread_id.eq(original.id))
            .filter(Message::created_at.le(reply.created_at))
            .order_by(Message::created_at.asc())
            .order_by(Message::id.asc())
            .get()
            .await?;
        for row in history {
            if !row.hidden {
                let copy = create!(Message {
                    thread_id: thread.id,
                    fork_point: row.fork_point.clone(),
                    role: row.role,
                    content: row.content.as_str(),
                    created_at: row.created_at,
                })
                .await?;
                changes::record(Entity::Message((&copy).into())).await?;
            }
            if row.id == reply.id {
                break;
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn search_messages(query: &str) -> laravel::Result<Vec<ThreadId>> {
    let needle = query.trim();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    if needle.len() > 1024 {
        return Err(ApiError::Invalid("Search for a shorter phrase.".into()).into());
    }
    let rows = db::query!("SELECT DISTINCT m.thread_id FROM messages m JOIN threads t ON t.id = m.thread_id WHERE t.deleted_at IS NULL AND m.hidden = 0 AND instr(lower(m.content), lower({needle})) > 0").select().await?;
    let mut threads = Vec::with_capacity(rows.len());
    for row in rows {
        threads.push(ThreadId(row.try_get::<Ulid>("thread_id")?));
    }
    Ok(threads)
}
