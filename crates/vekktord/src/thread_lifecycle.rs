use laravel::db;
use laravel::model::update;
use laravel::time::{SignedDuration, Timestamp};
use protocol::{CommandId, Entity, SnoozeDuration, ThreadAction, ThreadId, UpdateThread};

use crate::changes;
use crate::commands::{self, WRITE_ATTEMPTS};
use crate::errors::ApiError;
use crate::models::Thread;
use crate::secrets;
use crate::threads::{self, live_thread, normalize_title};
use crate::workflows::{ContinueOnReset, DeleteThread, SnoozeWake};
use crate::worktrees::stored_precision;

pub const CONTINUE_PROMPT: &str = "Continue from where you left off.";
pub const NO_KNOWN_RESET: &str =
    "This thread isn't waiting on a usage limit with a known reset time.";
pub const ARCHIVE_BEFORE_DELETING: &str = "Archive the thread before deleting it.";

fn now() -> Timestamp {
    stored_precision(laravel::now().timestamp())
}

fn snooze_hours(duration: SnoozeDuration) -> i64 {
    match duration {
        SnoozeDuration::OneHour => 1,
        SnoozeDuration::ThreeHours => 3,
        SnoozeDuration::OneDay => 24,
        SnoozeDuration::OneWeek => 168,
    }
}

async fn save(thread: &Thread) -> laravel::Result<()> {
    changes::record(Entity::Thread(thread.into())).await?;
    Ok(())
}

pub async fn update(thread_id: ThreadId, input: UpdateThread) -> laravel::Result<()> {
    live_thread(thread_id.0).await?;
    commands::once(input.command_id, async move {
        let mut thread = live_thread(thread_id.0).await?;
        match input.action {
            ThreadAction::SetInteractionMode(mode) => {
                update!(thread {
                    interaction_mode: laravel::db::Json(mode)
                })
                .await?;
                save(&thread).await?;
            }
            ThreadAction::SetPermissionMode(mode) => {
                if thread.permission_mode.0 == mode {
                    return Ok(());
                }
                let revision = thread.permission_revision + 1;
                update!(thread {
                    permission_revision: revision,
                    permission_mode: laravel::db::Json(mode)
                })
                .await?;
                save(&thread).await?;
            }
            ThreadAction::Archive => {
                crate::terminal::close(thread.id).await?;
                Box::pin(crate::archive::prepare(&thread)).await?;
                crate::canvas::clear(&mut thread).await?;
                update!(thread {
                    archived_at: Some(now()),
                    snoozed_until: None,
                    continue_at: None,
                })
                .await?;
                save(&thread).await?;
                threads::stop_active_turn(thread.id).await?;
                secrets::revoke_thread(thread.id).await?;
            }
            ThreadAction::Unarchive => {
                update!(thread {
                    archived_at: None,
                    snoozed_until: None,
                })
                .await?;
                save(&thread).await?;
            }
            ThreadAction::Snooze(duration) => {
                let until = now() + SignedDuration::from_hours(snooze_hours(duration));
                update!(thread {
                    snoozed_until: Some(until)
                })
                .await?;
                save(&thread).await?;
                SnoozeWake { thread_id, until }
                    .start()
                    .attribute("thread", thread_id.0.to_string())
                    .await?;
            }
            // the sleeping wake run finds its value stale and ends
            ThreadAction::Unsnooze => {
                update!(thread {
                    snoozed_until: None
                })
                .await?;
                save(&thread).await?;
            }
            ThreadAction::Rename(title) => {
                let title = normalize_title(&title);
                if !title.is_empty() {
                    update!(thread {
                        title,
                        renamed_at: Some(now()),
                    })
                    .await?;
                    save(&thread).await?;
                }
            }
            ThreadAction::MarkRead => {
                update!(thread {
                    read_at: Some(now())
                })
                .await?;
                save(&thread).await?;
            }
            ThreadAction::ContinueOnReset => {
                let at = threads::limited_turn(thread.id)
                    .await?
                    .and_then(|turn| turn.usage_resets_at)
                    .ok_or_else(|| ApiError::Invalid(NO_KNOWN_RESET.to_owned()))?;
                update!(thread {
                    continue_at: Some(at)
                })
                .await?;
                save(&thread).await?;
                ContinueOnReset { thread_id, at }
                    .start()
                    .attribute("thread", thread_id.0.to_string())
                    .await?;
            }
            // cancelled by value: the sleeping run wakes, sees `continue_at` changed, and ends
            ThreadAction::CancelContinue => {
                update!(thread { continue_at: None }).await?;
                save(&thread).await?;
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// Marks the thread deleted and starts its cleanup. Deleting an already deleted thread is a
/// no-op.
pub async fn delete(thread_id: ThreadId, command_id: CommandId) -> laravel::Result<()> {
    delete_if_archived(thread_id, command_id, None).await
}

pub async fn purge() -> laravel::Result<()> {
    let cutoff = now() - SignedDuration::from_hours(7 * 24);
    for thread in Thread::query()
        .filter(Thread::deleted_at.is_null() & !Thread::archived_at.is_null())
        .get()
        .await?
    {
        if thread.archived_at.is_some_and(|at| at <= cutoff) {
            delete_if_archived(ThreadId(thread.id), CommandId::new(), Some(cutoff)).await?;
        }
    }
    Ok(())
}

async fn delete_if_archived(
    thread_id: ThreadId,
    command_id: CommandId,
    cutoff: Option<Timestamp>,
) -> laravel::Result<()> {
    Thread::find(thread_id.0)
        .await?
        .ok_or_else(ApiError::not_found::<Thread>)?;
    commands::once(command_id, async move {
        let mut thread = Thread::find(thread_id.0)
            .await?
            .ok_or_else(ApiError::not_found::<Thread>)?;
        if cutoff.is_some_and(|limit| thread.archived_at.is_none_or(|at| at > limit)) {
            return Ok(());
        }
        if thread.archived_at.is_none() {
            return Err(ApiError::Invalid(ARCHIVE_BEFORE_DELETING.to_owned()).into());
        }
        if thread.deleted_at.is_some() {
            return Ok(());
        }
        update!(thread {
            deleted_at: Some(now()),
            continue_at: None,
        })
        .await?;
        save(&thread).await?;
        threads::stop_active_turn(thread.id).await?;
        DeleteThread { thread_id }
            .start()
            .attribute("thread", thread_id.0.to_string())
            .await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Clears the snooze only when it is still the one this wake was started for; a later snooze
/// has its own wake.
pub async fn wake(thread_id: ThreadId, until: Timestamp) -> laravel::Result<()> {
    db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let Some(mut thread) = Thread::find(thread_id.0).await? else {
            return Ok(());
        };
        if thread.deleted_at.is_some()
            || thread.snoozed_until.map(stored_precision) != Some(stored_precision(until))
        {
            return Ok(());
        }
        update!(thread {
            snoozed_until: None
        })
        .await?;
        save(&thread).await
    })
    .await
}

/// Sends the continue prompt, unless the continue was cancelled, sent by hand (a new turn
/// clears `continue_at`), or rescheduled (that run has its own `at`). Like a reply the user
/// starts, it doesn't wait for an active turn.
pub async fn continue_thread(thread_id: ThreadId, at: Timestamp) -> laravel::Result<()> {
    Box::pin(db::transaction_with_attempts(
        WRITE_ATTEMPTS,
        async move |_tx| {
            let Some(mut thread) = Thread::find(thread_id.0).await? else {
                return Ok(());
            };
            if thread.deleted_at.is_some()
                || thread.continue_at.map(stored_precision) != Some(stored_precision(at))
            {
                return Ok(());
            }
            let model = thread.model.clone();
            threads::start_thread_turn(&mut thread, CONTINUE_PROMPT, &model, &[], None, true)
                .await?;
            Ok(())
        },
    ))
    .await
}
