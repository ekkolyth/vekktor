use laravel::http::{NoContent, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::{CommandOnly, QueuedMessageId, UpdateQueued};

use crate::http::input;
use crate::queued;

pub async fn update(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: UpdateQueued = input::body(&request)?;
    queued::update(QueuedMessageId(id), input).await?;
    Ok(NoContent)
}

pub async fn destroy(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    queued::remove(QueuedMessageId(id), input.command_id).await?;
    Ok(NoContent)
}

pub async fn send_now(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    queued::send_now(QueuedMessageId(id), input.command_id).await?;
    Ok(NoContent)
}
