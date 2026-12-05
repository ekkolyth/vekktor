use laravel::model::update;
use protocol::{CommandId, Entity, EntityKind, QueuedMessageId, UpdateQueued};

use crate::attachments;
use crate::changes;
use crate::commands;
use crate::errors::ApiError;
use crate::models::{Attachment, QueuedMessage, Thread};
use crate::threads::{self, live_thread, parse_content, require_model};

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
        require_model(thread.provider.into(), &input.model)?;
        let content = parse_content(&input.content)?;
        update!(queued {
            content,
            model: input.model.as_str(),
        })
        .await?;
        changes::record(Entity::QueuedMessage((&queued).into())).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn remove(id: QueuedMessageId, command_id: CommandId) -> laravel::Result<()> {
    require_queued(id).await?;
    let removed = commands::once(command_id, async move {
        let (queued, _) = require_queued(id).await?;
        let attachments = Attachment::query()
            .filter(Attachment::queued_message_id.eq(queued.id))
            .get()
            .await?;
        for attachment in &attachments {
            attachment.clone().delete().await?;
            changes::record_delete(EntityKind::Attachment, &attachment.id.to_string()).await?;
        }
        let queued_id = queued.id.to_string();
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
