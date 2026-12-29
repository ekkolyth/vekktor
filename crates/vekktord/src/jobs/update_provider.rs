use std::ffi::OsString;
use std::time::Duration;

use laravel::container::Inject;
use laravel::process::Process;
use laravel::queue::{Queueable, job};
use laravel::str::Ulid;
use protocol::ProviderTaskStatus;
use protocol::cli::{ProviderInstalled, failure_line};

use crate::config::services::Vktr;
use crate::diagnostics;
use crate::models::{Provider, ProviderStatus, ProviderTask, Thread, Turn, TurnStatus};
use crate::providers_runtime::{self, ProviderFactory};
use crate::{codex_install, git, provider_sandbox, provider_status, provider_tasks};

const BUSY_CHECK: Duration = Duration::from_secs(5);

#[derive(Queueable)]
pub struct UpdateProvider {
    pub task_id: Ulid,
}

#[job(tries = 1)]
impl UpdateProvider {
    async fn handle(self, factory: Inject<ProviderFactory>) -> laravel::Result<()> {
        if provider_tasks::is_canceled(self.task_id).await? {
            return Ok(());
        }
        let Some(task) = ProviderTask::find(self.task_id).await? else {
            return Ok(());
        };
        // a cancel that landed after the check above leaves the task canceled: don't update
        if !provider_tasks::set(task.id, ProviderTaskStatus::Running, None, None).await? {
            return Ok(());
        }
        // the wait for running replies and the install have no time limit, and the worker kills
        // a job at its timeout, so they run outside the queue; boot recovery fails a task the
        // daemon stopped under
        laravel::task::spawn(async move {
            if let Err(error) = run(task.id, task.provider, factory).await {
                tracing::error!(error = %error, "provider update failed");
                if let Err(error) = provider_tasks::set(
                    task.id,
                    ProviderTaskStatus::Failed,
                    None,
                    Some(fallback(task.provider)),
                )
                .await
                {
                    tracing::error!(error = %error, "failed to store the provider update failure");
                }
                if let Err(error) = dispatch_held_turns(task.provider).await {
                    tracing::error!(error = %error, "failed to release turns held by the update");
                }
            }
        });
        Ok(())
    }

    pub async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        let Some(task) = ProviderTask::find(self.task_id).await? else {
            return Ok(());
        };
        provider_tasks::set(
            task.id,
            ProviderTaskStatus::Failed,
            None,
            Some(fallback(task.provider)),
        )
        .await?;
        dispatch_held_turns(task.provider).await
    }
}

fn fallback(provider: Provider) -> String {
    format!(
        "{} update failed",
        protocol::Provider::from(provider).as_str()
    )
}

async fn run(
    task_id: Ulid,
    provider: Provider,
    factory: Inject<ProviderFactory>,
) -> laravel::Result<()> {
    // replacing a binary under a running reply would break it
    while is_busy(provider).await? {
        laravel::task::sleep(BUSY_CHECK).await;
    }
    match update(provider).await {
        Ok(()) => {
            provider_tasks::set(task_id, ProviderTaskStatus::Completed, None, None).await?;
            if provider == Provider::Codex {
                factory.set_codex(providers_runtime::codex_provider(git::runner_home()));
            }
            if let Err(error) = provider_status::refresh().await {
                tracing::warn!(error = %error, "failed to refresh provider status");
            }
        }
        Err(error) => {
            provider_tasks::set(task_id, ProviderTaskStatus::Failed, None, Some(error)).await?;
        }
    }
    dispatch_held_turns(provider).await
}

async fn is_busy(provider: Provider) -> laravel::Result<bool> {
    let running = Turn::query()
        .filter(Turn::status.eq(TurnStatus::Running))
        .get()
        .await?;
    for turn in running {
        if Thread::find(turn.thread_id)
            .await?
            .is_some_and(|thread| thread.provider == provider)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Runs `vktr provider install|update`. `Err` is the failure text to store.
async fn update(provider: Provider) -> Result<(), String> {
    let Some(arguments) = arguments(provider).await else {
        return Err(fallback(provider));
    };
    let vktr = laravel::config().section::<Vktr>().bin.clone();
    let command =
        std::iter::once(OsString::from(vktr)).chain(arguments.into_iter().map(OsString::from));
    // killing an installer partway leaves the provider half replaced
    let result = match Process::new(command).forever().run().await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(error = %error, "failed to run vktr provider");
            return Err(fallback(provider));
        }
    };
    let credentials = diagnostics::environment_credentials(std::env::vars());
    if !result.successful() {
        let stderr = diagnostics::redact(&result.error_output(), &credentials);
        return Err(failure_line(&stderr).unwrap_or_else(|| fallback(provider)));
    }
    let installed = result
        .output()
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .and_then(|line| serde_json::from_str::<ProviderInstalled>(line).ok())
        .filter(|installed| installed.provider == provider.into());
    if installed.is_none() {
        let output = diagnostics::redact(&result.output(), &credentials);
        let output = protocol::text::last_chars(&output, diagnostics::DIAGNOSTIC_LIMIT);
        tracing::warn!(output = %output, "vktr provider exited without its result line");
        return Err(fallback(provider));
    }
    Ok(())
}

/// The `vktr provider …` arguments; `None` when Codex's newest version isn't known.
async fn arguments(provider: Provider) -> Option<Vec<String>> {
    let words = |words: &[&str]| {
        words
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>()
    };
    match provider {
        Provider::Codex => match codex_install::executable(&git::runner_home()) {
            None => Some(words(&[
                "provider",
                "install",
                "codex",
                "--version",
                codex_app_server::CODEX_VERSION,
            ])),
            Some(_) => {
                let stored = ProviderStatus::find("codex".to_owned())
                    .await
                    .ok()
                    .flatten()
                    .and_then(|status| status.latest_version);
                let latest = match stored {
                    Some(latest) => latest,
                    None => codex_install::latest().await?,
                };
                Some(words(&[
                    "provider",
                    "update",
                    "codex",
                    "--version",
                    &latest,
                ]))
            }
        },
        Provider::Claude => {
            let installed = provider_sandbox::run(
                protocol::Provider::Claude,
                ["claude", "--version"],
                &std::env::temp_dir(),
                4,
            )
            .await
            .is_ok_and(|result| result.successful());
            Some(if installed {
                words(&["provider", "update", "claude"])
            } else {
                words(&["provider", "install", "claude"])
            })
        }
    }
}

/// Turns held while the update ran.
pub(crate) async fn dispatch_held_turns(provider: Provider) -> laravel::Result<()> {
    let pending = Turn::query()
        .filter(Turn::status.eq(TurnStatus::Pending))
        .get()
        .await?;
    for turn in pending {
        let held = Thread::find(turn.thread_id)
            .await?
            .is_some_and(|thread| thread.provider == provider && thread.deleted_at.is_none());
        if held {
            crate::jobs::RunTurn {
                turn_id: protocol::TurnId(turn.id),
            }
            .dispatch()
            .await?;
        }
    }
    Ok(())
}
