use laravel::http::{NoContent, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::{CommandOnly, Provider, ProviderTaskKind, RespondProviderTask};

use crate::commands;
use crate::errors::ApiError;
use crate::http::input;
use crate::jobs::ReadUsage;
use crate::models::ProviderTask;
use crate::provider_tasks;

const UNKNOWN_PROVIDER: &str = "That provider isn't available.";

fn provider(name: &str) -> Result<Provider, ApiError> {
    name.parse()
        .map_err(|_| ApiError::NotFound(UNKNOWN_PROVIDER.to_owned()))
}

/// Not route model binding: a well-formed id with no row is ignored, not a 404.
fn task_id(id: &str) -> Result<Ulid, ApiError> {
    id.parse()
        .map_err(|_| ApiError::not_found::<ProviderTask>())
}

pub async fn sign_in(Params(name): Params<String>, request: Request) -> laravel::Result<NoContent> {
    let provider = provider(&name)?;
    let input: CommandOnly = input::body(&request)?;
    provider_tasks::start(provider, ProviderTaskKind::SignIn, input.command_id).await?;
    Ok(NoContent)
}

pub async fn update(Params(name): Params<String>, request: Request) -> laravel::Result<NoContent> {
    let provider = provider(&name)?;
    let input: CommandOnly = input::body(&request)?;
    provider_tasks::start(provider, ProviderTaskKind::Update, input.command_id).await?;
    Ok(NoContent)
}

pub async fn usage(Params(name): Params<String>, request: Request) -> laravel::Result<NoContent> {
    let provider = provider(&name)?;
    let input: CommandOnly = input::body(&request)?;
    commands::once(input.command_id, async move {
        ReadUsage { provider }.dispatch().await?;
        Ok(())
    })
    .await?;
    Ok(NoContent)
}

pub async fn respond(Params(id): Params<String>, request: Request) -> laravel::Result<NoContent> {
    let task_id = task_id(&id)?;
    let input: RespondProviderTask = input::body(&request)?;
    provider_tasks::respond(task_id, input).await?;
    Ok(NoContent)
}

pub async fn cancel(Params(id): Params<String>, request: Request) -> laravel::Result<NoContent> {
    let task_id = task_id(&id)?;
    let input: CommandOnly = input::body(&request)?;
    provider_tasks::cancel(task_id, input.command_id).await?;
    Ok(NoContent)
}

pub async fn api_key(Params(name): Params<String>, request: Request) -> laravel::Result<NoContent> {
    let input: protocol::ProviderApiKey = input::body(&request)?;
    let key = input.api_key.trim();
    if key.is_empty()
        || key.len() > 4096
        || key.contains(char::is_whitespace)
        || key.contains(char::is_control)
    {
        return Err(ApiError::Invalid("Enter a valid API key.".into()).into());
    }
    change_login(provider(&name)?, input.command_id, Some(key.to_owned())).await
}

pub async fn sign_out(
    Params(name): Params<String>,
    request: Request,
) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    change_login(provider(&name)?, input.command_id, None).await
}

async fn change_login(
    provider: Provider,
    id: protocol::CommandId,
    key: Option<String>,
) -> laravel::Result<NoContent> {
    use crate::models::{Thread, Turn, TurnStatus};
    use laravel::model::update;
    commands::once(id, async move {
        if provider_tasks::active(provider.into()).await?.is_some() {
            return Err(ApiError::Conflict("Wait for the provider task to finish.".into()).into());
        }
        let threads = Thread::query()
            .filter(Thread::provider.eq(crate::models::Provider::from(provider)))
            .get()
            .await?;
        let ids = threads.iter().map(|thread| thread.id).collect::<Vec<_>>();
        if !ids.is_empty()
            && Turn::query()
                .filter(Turn::thread_id.is_in(ids) & Turn::status.eq(TurnStatus::Running))
                .first()
                .await?
                .is_some()
        {
            return Err(ApiError::Conflict("Wait for active turns to finish.".into()).into());
        }
        let failure = match provider {
            Provider::Claude => {
                "Could not change Claude sign-in. Check the CLI and unlock the OS credential store."
            }
            Provider::Codex => {
                "Could not change Codex sign-in. Check the managed installation and credentials."
            }
        };
        crate::sign_in::change_login(provider, key)
            .await
            .map_err(|_| ApiError::Conflict(failure.into()))?;
        for mut thread in threads {
            let revision = thread.permission_revision + 1;
            update!(thread {
                permission_revision: revision
            })
            .await?;
        }
        Ok(())
    })
    .await?;
    crate::provider_status::refresh().await?;
    Ok(NoContent)
}
