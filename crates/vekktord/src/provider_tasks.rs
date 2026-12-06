use laravel::db;
use laravel::model::{create, update};
use laravel::str::Ulid;
use protocol::{CommandId, Entity, RespondProviderTask};

use crate::changes;
use crate::commands::{self, WRITE_ATTEMPTS};
use crate::errors::ApiError;
use crate::jobs::{SignIn, UpdateProvider};
use crate::models::{Provider, ProviderTask, ProviderTaskKind, ProviderTaskStatus};
use crate::worktrees::stored_precision;

const ALREADY_RUNNING: &str = "Wait for the current sign-in or update to finish.";
const PASTE_FIRST: &str = "Paste the code first.";
const PASTE_TOO_LONG: &str = "That paste is too long.";
const MAX_SIGN_IN_RESPONSE_LENGTH: usize = 4096;

fn now() -> laravel::time::Timestamp {
    stored_precision(laravel::now().timestamp())
}

fn is_active(status: ProviderTaskStatus) -> bool {
    matches!(
        status,
        ProviderTaskStatus::Pending | ProviderTaskStatus::Running | ProviderTaskStatus::Waiting
    )
}

pub async fn latest(provider: Provider) -> laravel::Result<Option<ProviderTask>> {
    ProviderTask::query()
        .filter(ProviderTask::provider.eq(provider))
        .order_by(ProviderTask::created_at.desc())
        .order_by(ProviderTask::id.desc())
        .first()
        .await
}

/// The provider's sign-in or update that hasn't finished yet.
pub async fn active(provider: Provider) -> laravel::Result<Option<ProviderTask>> {
    Ok(latest(provider)
        .await?
        .filter(|task| is_active(task.status)))
}

/// One sign-in or update per provider at a time. The job is pushed when the transaction commits.
pub async fn start(
    provider: protocol::Provider,
    kind: protocol::ProviderTaskKind,
    command_id: CommandId,
) -> laravel::Result<()> {
    let (provider, kind) = (Provider::from(provider), ProviderTaskKind::from(kind));
    commands::once(command_id, async move {
        if active(provider).await?.is_some() {
            return Err(ApiError::Conflict(ALREADY_RUNNING.to_owned()).into());
        }
        let task = create!(ProviderTask {
            provider,
            kind,
            status: ProviderTaskStatus::Pending,
            created_at: now(),
        })
        .await?;
        changes::record(Entity::ProviderTask((&task).into())).await?;
        match kind {
            ProviderTaskKind::SignIn => SignIn { task_id: task.id }.dispatch().await?,
            ProviderTaskKind::Update => UpdateProvider { task_id: task.id }.dispatch().await?,
        };
        Ok(())
    })
    .await?;
    Ok(())
}

/// Stores the pasted code for the waiting sign-in. A task that isn't a waiting sign-in, or no
/// task at all, is ignored. The paste never reaches a change row.
pub async fn respond(task_id: Ulid, input: RespondProviderTask) -> laravel::Result<()> {
    let RespondProviderTask {
        command_id,
        response,
    } = input;
    commands::once(command_id, async move {
        let Some(mut task) = ProviderTask::find(task_id).await? else {
            return Ok(());
        };
        if task.kind != ProviderTaskKind::SignIn || task.status != ProviderTaskStatus::Waiting {
            return Ok(());
        }
        let trimmed = response.trim();
        if trimmed.is_empty() {
            return Err(ApiError::Invalid(PASTE_FIRST.to_owned()).into());
        }
        if trimmed.chars().count() > MAX_SIGN_IN_RESPONSE_LENGTH {
            return Err(ApiError::Invalid(PASTE_TOO_LONG.to_owned()).into());
        }
        update!(task {
            response: Some(trimmed.to_owned())
        })
        .await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// A pending or waiting task becomes canceled; anything else, or no task, is left alone.
pub async fn cancel(task_id: Ulid, command_id: CommandId) -> laravel::Result<()> {
    commands::once(command_id, async move {
        let Some(mut task) = ProviderTask::find(task_id).await? else {
            return Ok(());
        };
        if !matches!(
            task.status,
            ProviderTaskStatus::Pending | ProviderTaskStatus::Waiting
        ) {
            return Ok(());
        }
        update!(task {
            status: ProviderTaskStatus::Canceled,
            completed_at: Some(now()),
            response: None,
        })
        .await?;
        changes::record(Entity::ProviderTask((&task).into())).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// The waiting sign-in's paste, once: reading it clears it.
pub async fn take_response(task_id: Ulid) -> laravel::Result<Option<String>> {
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let Some(mut task) = ProviderTask::find(task_id).await? else {
            return Ok(None);
        };
        if task.status != ProviderTaskStatus::Waiting {
            return Ok(None);
        }
        let Some(response) = task.response.clone() else {
            return Ok(None);
        };
        update!(task { response: None }).await?;
        Ok(Some(response))
    })
    .await
}

/// Missing reads as canceled, so a flow whose task is gone stops too.
pub async fn is_canceled(task_id: Ulid) -> laravel::Result<bool> {
    Ok(ProviderTask::find(task_id)
        .await?
        .is_none_or(|task| task.status == ProviderTaskStatus::Canceled))
}

/// The flow's progress. A finished or canceled task is left alone; `None` keeps the stored url
/// or error.
pub async fn set(
    task_id: Ulid,
    status: protocol::ProviderTaskStatus,
    url: Option<String>,
    error: Option<String>,
) -> laravel::Result<bool> {
    let status = ProviderTaskStatus::from(status);
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let Some(mut task) = ProviderTask::find(task_id).await? else {
            return Ok(false);
        };
        if !is_active(task.status) {
            return Ok(false);
        }
        let now = now();
        let started_at = task.started_at.or(Some(now));
        let finished = matches!(
            status,
            ProviderTaskStatus::Completed | ProviderTaskStatus::Failed
        );
        let completed_at = if finished {
            Some(now)
        } else {
            task.completed_at
        };
        let response = if finished {
            None
        } else {
            task.response.clone()
        };
        let url = url.clone().or_else(|| task.url.clone());
        let error = error.clone().or_else(|| task.error.clone());
        update!(task {
            status,
            url,
            error,
            started_at,
            completed_at,
            response,
        })
        .await?;
        changes::record(Entity::ProviderTask((&task).into())).await?;
        Ok(true)
    })
    .await
}
