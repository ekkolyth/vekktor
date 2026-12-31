use laravel::model::update;
use laravel::time::{SignedDuration, Timestamp};
use protocol::{CommandId, Entity, EntityKind, QueuedMessageId, UpdateQueued};

use crate::attachments;
use crate::changes;
use crate::commands;
use crate::errors::ApiError;
use crate::models::{Attachment, ProviderStatus, QueuedMessage, Thread, TurnStatus};
use crate::secrets;
use crate::threads::{self, live_thread, parse_content};
use crate::workflows::ReleaseEditHold;
use crate::worktrees::stored_precision;

/// How long a message being edited stays out of the auto-send.
pub const EDIT_HOLD: SignedDuration = SignedDuration::from_mins(10);

pub fn is_edit_held(queued: &QueuedMessage, now: Timestamp) -> bool {
    queued
        .editing_at
        .is_some_and(|editing_at| editing_at + EDIT_HOLD > now)
}

/// Sends the next queued message when no reply is running, as a finished reply would: after an
/// interrupted or usage-limited reply only a message that asked to go now is sent.
async fn promote_if_idle(thread: &Thread) -> laravel::Result<()> {
    let latest = threads::latest_turn(thread.id).await?;
    let stopped = match &latest {
        Some(turn) => match turn.status {
            TurnStatus::Pending | TurnStatus::Running => return Ok(()),
            TurnStatus::Interrupted => true,
            TurnStatus::Failed => turn.usage_limited,
            TurnStatus::Completed => false,
        },
        None => false,
    };
    threads::promote_unless_archived(thread, stopped).await?;
    Ok(())
}

/// Callers check before `commands::once` too, so a gone row answers not found even when its
/// command id is replayed, then re-read inside the transaction.
async fn require_queued(id: QueuedMessageId) -> laravel::Result<(QueuedMessage, Thread)> {
    let queued = QueuedMessage::find(id.0)
        .await?
        .ok_or_else(ApiError::not_found::<QueuedMessage>)?;
    let thread = live_thread(queued.thread_id).await?;
    Ok((queued, thread))
}

pub async fn update(id: QueuedMessageId, input: UpdateQueued) -> laravel::Result<()> {
    require_queued(id).await?;
    commands::once(input.command_id, async move {
        let (mut queued, thread) = require_queued(id).await?;
        // a message already in the running reply can't change
        if queued.turn_id.is_some() {
            return Ok(());
        }
        crate::model_catalog::validate(thread.provider.into(), &input.model, &input.model_options)
            .await?;
        let content = parse_content(&input.content)?;
        update!(queued {
            content,
            model_options: laravel::db::Json(input.model_options),
            model: input.model.as_str(),
            editing_at: None,
        })
        .await?;
        changes::record(Entity::QueuedMessage((&queued).into())).await?;
        promote_if_idle(&thread).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn remove(id: QueuedMessageId, command_id: CommandId) -> laravel::Result<()> {
    require_queued(id).await?;
    let removed = commands::once(command_id, async move {
        let (queued, _) = require_queued(id).await?;
        if queued.turn_id.is_some() {
            return Ok(Vec::new());
        }
        let attachments = Attachment::query()
            .filter(Attachment::queued_message_id.eq(queued.id))
            .get()
            .await?;
        for attachment in &attachments {
            attachment.clone().delete().await?;
            changes::record_delete(EntityKind::Attachment, &attachment.id.to_string()).await?;
        }
        let queued_id = queued.id.to_string();
        secrets::delete_queued(queued.id).await?;
        queued.delete().await?;
        changes::record_delete(EntityKind::QueuedMessage, &queued_id).await?;
        Ok(attachments)
    })
    .await?;
    // after the commit, so a rolled-back removal keeps its files
    if let Some(attachments) = removed {
        attachments::remove_files(&attachments);
    }
    Ok(())
}

pub async fn send_now(id: QueuedMessageId, command_id: CommandId) -> laravel::Result<()> {
    require_queued(id).await?;
    commands::once(command_id, async move {
        let (mut queued, mut thread) = require_queued(id).await?;
        if queued.turn_id.is_some() || is_edit_held(&queued, now()) {
            return Ok(());
        }
        update!(queued {
            send_now_requested: true
        })
        .await?;
        changes::record(Entity::QueuedMessage((&queued).into())).await?;
        update!(thread {
            archived_at: None,
            snoozed_until: None,
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;
        // finishing the reply promotes the flagged message
        if !threads::stop_active_turn(thread.id).await? {
            threads::promote_queued(thread.id, true).await?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

fn now() -> Timestamp {
    stored_precision(laravel::now().timestamp())
}

/// Puts the message into the running reply. With no reply running it goes out as the next
/// turn instead.
pub async fn steer(id: QueuedMessageId, command_id: CommandId) -> laravel::Result<()> {
    require_queued(id).await?;
    commands::once(command_id, async move {
        let (mut queued, thread) = require_queued(id).await?;
        if queued.turn_id.is_some()
            || is_edit_held(&queued, now())
            || protocol::skill_mention::requires_new_turn(
                &queued.content,
                ProviderStatus::find(
                    protocol::Provider::from(thread.provider)
                        .as_str()
                        .to_owned(),
                )
                .await?
                .as_ref()
                .map_or(&[], |s| s.skills.0.as_slice()),
            )
        {
            return Ok(());
        }
        match threads::active_turn(thread.id).await? {
            Some(active) => {
                update!(queued {
                    turn_id: Some(active.id)
                })
                .await?;
                changes::record(Entity::QueuedMessage((&queued).into())).await?;
            }
            None => {
                update!(queued {
                    send_now_requested: true
                })
                .await?;
                changes::record(Entity::QueuedMessage((&queued).into())).await?;
                threads::promote_queued(thread.id, false).await?;
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// Keeps the message out of the auto-send for `EDIT_HOLD`.
pub async fn start_edit(id: QueuedMessageId, command_id: CommandId) -> laravel::Result<()> {
    require_queued(id).await?;
    commands::once(command_id, async move {
        let (mut queued, _) = require_queued(id).await?;
        if queued.turn_id.is_some() {
            return Ok(());
        }
        let editing_at = now();
        update!(queued {
            editing_at: Some(editing_at)
        })
        .await?;
        changes::record(Entity::QueuedMessage((&queued).into())).await?;
        ReleaseEditHold {
            queued_id: id,
            editing_at,
        }
        .start()
        .attribute("queued", id.0.to_string())
        .await?;
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn cancel_edit(id: QueuedMessageId, command_id: CommandId) -> laravel::Result<()> {
    require_queued(id).await?;
    commands::once(command_id, async move {
        let (mut queued, thread) = require_queued(id).await?;
        update!(queued { editing_at: None }).await?;
        changes::record(Entity::QueuedMessage((&queued).into())).await?;
        promote_if_idle(&thread).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Ends the hold that began at `editing_at`; a later edit's own hold stays.
pub async fn release_edit_hold(id: QueuedMessageId, editing_at: Timestamp) -> laravel::Result<()> {
    let Some(mut queued) = QueuedMessage::find(id.0).await? else {
        return Ok(());
    };
    if queued.editing_at != Some(editing_at) {
        return Ok(());
    }
    let thread = live_thread(queued.thread_id).await?;
    update!(queued { editing_at: None }).await?;
    changes::record(Entity::QueuedMessage((&queued).into())).await?;
    promote_if_idle(&thread).await
}
