use super::*;
use crate::models::{Task, TaskStatus};
use futures::stream::BoxStream;
use providers::{BackgroundLease, ProviderEvent, TaskUpdate};

async fn settle(id: Ulid, status: TaskStatus, event: Option<&TaskUpdate>) -> laravel::Result<()> {
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let Some(mut task) = Task::find(id).await? else {
            return Ok(());
        };
        if task.status != TaskStatus::Running {
            return Ok(());
        }
        let redactions = secrets::redactions(task.thread_id).await?;
        let clean = |text: &String| crate::diagnostics::redact_values(text, &redactions);
        let summary = event
            .and_then(|u| u.summary.as_ref())
            .map(clean)
            .or_else(|| task.summary.clone());
        let last_tool = event
            .and_then(|u| u.last_tool.as_ref())
            .map(clean)
            .or_else(|| task.last_tool.clone());
        let completed_at =
            (status != TaskStatus::Running).then(|| stored_precision(laravel::now().timestamp()));
        update!(task {
            status,
            completed_at,
            summary,
            last_tool
        })
        .await?;
        changes::record(Entity::Task((&task).into())).await?;
        if (status == TaskStatus::Stopped
            || (event.is_some() && matches!(status, TaskStatus::Completed | TaskStatus::Failed)))
            && let Some(mut thread) = Thread::find(task.thread_id).await?
            && thread.archived_at.is_none()
            && thread.deleted_at.is_none()
        {
            let kind = match task.kind.0 {
                protocol::TaskKind::Command => "Command",
                protocol::TaskKind::Monitor => "Monitor",
                protocol::TaskKind::Subagent => "Subagent",
            };
            let outcome = if status == TaskStatus::Completed {
                "finished"
            } else {
                "failed"
            };
            if status == TaskStatus::Stopped {
                let content = format!(
                    "{}Stopped · {}",
                    protocol::BACKGROUND_NOTICE,
                    task.description
                );
                let notice = create!(Message {
                    thread_id: task.thread_id,
                    role: Role::User,
                    content,
                    streaming: false,
                    events_truncated: false,
                    hidden: true,
                    created_at: stored_precision(laravel::now().timestamp()),
                })
                .await?;
                changes::record(Entity::Message((&notice).into())).await?;
                return Ok(());
            }
            let exit = event
                .and_then(|u| u.exit_code)
                .filter(|_| task.kind.0 == protocol::TaskKind::Command)
                .map(|code| format!(" (exit {code})"))
                .unwrap_or_default();
            let text = format!(
                "{}{kind} {outcome}{exit} · {}",
                protocol::BACKGROUND_NOTICE,
                task.description
            );
            let model = thread.model.clone();
            threads::send_or_queue(&mut thread, &text, &model, &[], true).await?;
        }
        Ok(())
    })
    .await
}

pub(super) async fn fail_remaining(ids: &[Ulid]) -> laravel::Result<()> {
    for &id in ids {
        settle(id, TaskStatus::Failed, None).await?;
    }
    Ok(())
}

pub(super) async fn listen(
    ids: &[Ulid],
    lease: Option<BackgroundLease>,
    mut events: BoxStream<'static, ProviderEvent>,
) -> laravel::Result<()> {
    let Some(lease) = lease else { return Ok(()) };
    let mut checks = tokio::time::interval(INTERRUPT_CHECK);
    loop {
        laravel::task::select! {
            event=events.next()=>match event{
                Some(ProviderEvent::TaskUpdated(update))=>{
                    for &id in ids{
                        if let Some(task)=Task::find(id).await? && task.native_task_id==update.native_task_id {
                            settle(id,update.status.into(),Some(&update)).await?;
                            break;
                        }
                    }
                },
                None=>break,
                _=>{}
            },
            _=checks.tick()=>{
                let mut running=Vec::new();
                for &id in ids{
                    if let Some(task)=Task::find(id).await? && task.status==TaskStatus::Running{running.push(task)}
                }
                if running.is_empty() || lease.closed(){break}
                let deleted = Thread::find(running[0].thread_id).await?.is_none_or(|t|t.deleted_at.is_some());
                if deleted || running.iter().any(|t|t.stop_requested){
                    let native=running.iter().map(|task|task.native_task_id.clone()).collect();
                    if let Err(error)=lease.stop_background(native).await{
                        tracing::warn!(%error,"background stop failed");
                        continue;
                    }
                    for task in running{settle(task.id,TaskStatus::Stopped,None).await?;}
                    break;
                }
            }
        }
    }
    Ok(())
}
