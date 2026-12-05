use std::path::Path;

use laravel::queue::{Queueable, job};
use laravel::str::Ulid;
use protocol::ProviderTaskStatus;

use crate::models::{Provider, ProviderTask};
use crate::sign_in::{CLAUDE_SIGN_IN_FAILED, CODEX_SIGN_IN_FAILED};
use crate::{codex_install, git, provider_tasks, sign_in};

#[derive(Queueable)]
pub struct SignIn {
    pub task_id: Ulid,
}

// the flow waits up to 15 minutes for the user's paste
#[job(tries = 1, timeout = 16.minutes())]
impl SignIn {
    async fn handle(self) -> laravel::Result<()> {
        if provider_tasks::is_canceled(self.task_id).await? {
            return Ok(());
        }
        let Some(task) = ProviderTask::find(self.task_id).await? else {
            return Ok(());
        };
        match task.provider {
            Provider::Claude => sign_in::claude(task.id, Path::new("claude")).await,
            Provider::Codex => match codex_install::executable(&git::runner_home()) {
                Some(binary) => sign_in::codex(task.id, &binary).await,
                None => {
                    provider_tasks::set(
                        task.id,
                        ProviderTaskStatus::Failed,
                        None,
                        Some(CODEX_SIGN_IN_FAILED.to_owned()),
                    )
                    .await?;
                    Ok(())
                }
            },
        }
    }

    pub async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        let Some(task) = ProviderTask::find(self.task_id).await? else {
            return Ok(());
        };
        let message = match task.provider {
            Provider::Claude => CLAUDE_SIGN_IN_FAILED,
            Provider::Codex => CODEX_SIGN_IN_FAILED,
        };
        provider_tasks::set(
            task.id,
            ProviderTaskStatus::Failed,
            None,
            Some(message.to_owned()),
        )
        .await?;
        Ok(())
    }
}
