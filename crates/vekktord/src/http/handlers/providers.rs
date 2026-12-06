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
