use std::io::ErrorKind;

use laravel::container::Inject;
use laravel::db;
use laravel::queue::Queueable;
use laravel::str::Ulid;
use laravel::time::ToSpan;
use laravel::workflow::{Run, workflow};
use protocol::{EntityKind, ThreadId};

use crate::changes;
use crate::checklist;
use crate::commands::WRITE_ATTEMPTS;
use crate::errors::ApiError;
use crate::git;
use crate::models::{
    Attachment, Message, PrLink, Question, QueuedMessage, Secret, Task, Thread, ToolEvent, Turn,
    Worktree,
};
use crate::providers_runtime::ProviderFactory;
use crate::session_cleanup;
use crate::threads;
use crate::worktrees;

/// Waits between checks for a reply that is still stopping.
const ACTIVE_TURN_RETRY_SECONDS: i64 = 5;
/// Waits between tries of a cleanup step: 5 s, 30 s, then every 5 minutes. Cleanup retries with
/// no limit, because a run that fails leaves a deleted thread nothing will clean up again.
fn cleanup_backoff() -> [laravel::time::Span; 3] {
    [5.seconds(), 30.seconds(), 5.minutes()]
}
/// Rows deleted per step.
const PAGE_SIZE: usize = 100;

#[derive(Queueable)]
pub struct DeleteThread {
    pub thread_id: ThreadId,
}

#[workflow]
impl DeleteThread {
    async fn handle(self, run: &Run, factory: Inject<ProviderFactory>) -> laravel::Result<()> {
        let mut check = 0;
        while run
            .step(
                format!("active turn {check}"),
                has_active_turn(self.thread_id),
            )
            .await?
        {
            run.sleep(ACTIVE_TURN_RETRY_SECONDS.seconds()).await?;
            check += 1;
        }
        run.step("close session", close_session(self.thread_id, &factory))
            .tries(u32::MAX)
            .backoff(cleanup_backoff())
            .await?;
        run.step("remove folders", remove_folders(self.thread_id))
            .tries(u32::MAX)
            .backoff(cleanup_backoff())
            .await?;
        // step names differ per pass because a run replays its steps by name
        let mut page = 0;
        while run
            .step(
                format!("delete page {page}"),
                delete_page(self.thread_id, PAGE_SIZE),
            )
            .await?
        {
            page += 1;
        }
        let worktree = run
            .step("delete thread", delete_row(self.thread_id))
            .await?;
        if let Some(worktree_id) = worktree {
            run.step("remove worktree", remove_orphaned_worktree(worktree_id))
                .await?;
        }
        Ok(())
    }
}

pub async fn has_active_turn(thread_id: ThreadId) -> laravel::Result<bool> {
    Ok(threads::active_turn(thread_id.0).await?.is_some())
}

/// Ends the thread's provider session, then deletes the provider's own transcript of it.
pub async fn close_session(thread_id: ThreadId, factory: &ProviderFactory) -> laravel::Result<()> {
    factory.registry().close(thread_id).await;
    let Some(thread) = Thread::find(thread_id.0).await? else {
        return Ok(());
    };
    if let Some(session_id) = thread.provider_session_id.as_deref() {
        session_cleanup::delete_provider_session(thread.provider.into(), session_id)
            .await
            .map_err(|error| laravel::Error::msg(format!("{error:#}")))?;
    }
    Ok(())
}

pub async fn remove_folders(thread_id: ThreadId) -> laravel::Result<()> {
    let home = git::runner_home();
    let thread = thread_id.0.to_string();
    for folder in ["chats", "attachments", "secrets", "archives"] {
        match tokio::fs::remove_dir_all(home.join(folder).join(&thread)).await {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Deletes up to `budget` of the thread's child rows, children before their parents, and
/// reports whether the budget ran out (more may remain). Writes no change rows: clients drop a
/// deleted thread's children when they see the thread's delete.
pub async fn delete_page(thread_id: ThreadId, budget: usize) -> laravel::Result<bool> {
    let thread_id = thread_id.0;
    db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let message_ids = || {
            Message::query()
                .filter(Message::thread_id.eq(thread_id))
                .select_column(Message::id)
        };
        let mut left = budget;
        macro_rules! page {
            ($model:ident, $filter:expr) => {
                if left > 0 {
                    let rows = $model::query()
                        .filter($filter)
                        .limit(left as u64)
                        .get()
                        .await?;
                    left -= rows.len();
                    for row in rows {
                        row.delete().await?;
                    }
                }
            };
        }
        page!(ToolEvent, ToolEvent::message_id.is_in(message_ids()));
        page!(Task, Task::message_id.is_in(message_ids()));
        page!(Attachment, Attachment::thread_id.eq(thread_id));
        page!(QueuedMessage, QueuedMessage::thread_id.eq(thread_id));
        page!(Secret, Secret::thread_id.eq(thread_id));
        // a question points at its turn, so it goes before the turns
        page!(Question, Question::thread_id.eq(thread_id));
        page!(PrLink, PrLink::thread_id.eq(thread_id));
        // turns point at their user message, so they go first
        page!(Turn, Turn::thread_id.eq(thread_id));
        page!(Message, Message::thread_id.eq(thread_id));
        if left > 0 {
            left -= checklist::delete_page(thread_id, left).await?;
        }
        Ok(left == 0)
    })
    .await
}

/// Deletes the thread row and returns the worktree it used.
pub async fn delete_row(thread_id: ThreadId) -> laravel::Result<Option<Ulid>> {
    db::transaction_with_attempts(WRITE_ATTEMPTS, async move |_tx| {
        let Some(thread) = Thread::find(thread_id.0).await? else {
            return Ok(None);
        };
        let worktree_id = thread.worktree_id;
        thread.delete().await?;
        changes::record_delete(EntityKind::Thread, &thread_id.0.to_string()).await?;
        Ok(worktree_id)
    })
    .await
}

/// Removes the worktree once no thread uses it. A refusal (modified or untracked files, setup
/// or another removal still running) leaves it in place, since a plain removal never discards
/// uncommitted work; a later message on a thread that used it recreates it.
pub async fn remove_orphaned_worktree(worktree_id: Ulid) -> laravel::Result<()> {
    let Some(worktree) = Worktree::find(worktree_id).await? else {
        return Ok(());
    };
    let users = Thread::query()
        .filter(Thread::worktree_id.eq(Some(worktree_id)))
        .count()
        .await?;
    if users > 0 {
        return Ok(());
    }
    match worktrees::remove(worktree).await {
        Err(error) if error.downcast_ref::<ApiError>().is_some() => {
            tracing::warn!(worktree_id = %worktree_id, error = %error, "failed to remove worktree");
            Ok(())
        }
        result => result,
    }
}
