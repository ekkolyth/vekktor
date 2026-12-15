use laravel::http::{NoContent, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::{AddPrLink, CommandOnly, PrLinkId, ThreadId};

use crate::http::input;
use crate::pr_links;

pub async fn store(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: AddPrLink = input::body(&request)?;
    pr_links::add(ThreadId(id), input).await?;
    Ok(NoContent)
}

pub async fn destroy(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    pr_links::remove(PrLinkId(id), input.command_id).await?;
    Ok(NoContent)
}
