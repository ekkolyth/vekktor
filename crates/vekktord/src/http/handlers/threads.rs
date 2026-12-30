use laravel::http::{Json, NoContent, Query, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::{
    CommandOnly, CreateThread, MessageId, MessagePage, SendMessage, ThreadId, UpdateThread,
};

use crate::errors::ApiError;
use crate::http::input;
use crate::models::Thread;
use crate::{thread_lifecycle, threads};

pub async fn store(request: Request) -> laravel::Result<NoContent> {
    let input: CreateThread = input::body(&request)?;
    threads::create(input).await?;
    Ok(NoContent)
}

pub async fn messages(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: SendMessage = input::body(&request)?;
    threads::send(ThreadId(id), input).await?;
    Ok(NoContent)
}

pub async fn interrupt(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    threads::interrupt(ThreadId(id), input.command_id).await?;
    Ok(NoContent)
}

pub async fn update(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: UpdateThread = input::body(&request)?;
    thread_lifecycle::update(ThreadId(id), input).await?;
    Ok(NoContent)
}

pub async fn destroy(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    thread_lifecycle::delete(ThreadId(id), input.command_id).await?;
    Ok(NoContent)
}

#[laravel::query]
pub struct PageQuery {
    /// Empty on the first page.
    #[default]
    pub before: String,
}

pub async fn messages_page(
    Params(id): Params<Ulid>,
    Query(query): Query<PageQuery>,
) -> laravel::Result<Json<MessagePage>> {
    let before = match query.before.as_str() {
        "" => None,
        before => Some(MessageId(
            before
                .parse::<Ulid>()
                .map_err(|_| ApiError::not_found::<Thread>())?,
        )),
    };
    Ok(Json(threads::page(ThreadId(id), before).await?))
}

pub async fn implement_plan(
    Params(id): Params<Ulid>,
    request: Request,
) -> laravel::Result<NoContent> {
    crate::plans::implement(id, input::body(&request)?).await?;
    Ok(NoContent)
}

pub async fn save_plan(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    crate::plans::save(id, input::body(&request)?).await?;
    Ok(NoContent)
}

#[laravel::query]
pub struct DiffQuery {
    pub scope: String,
    #[default]
    pub turn_id: String,
}
pub async fn diff(
    Params(id): Params<Ulid>,
    Query(q): Query<DiffQuery>,
) -> laravel::Result<Json<protocol::CheckoutDiff>> {
    Ok(Json(
        crate::checkpoints::diff(id, &q.scope, &q.turn_id).await?,
    ))
}
pub async fn rewind(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    crate::checkpoints::rewind(id, input::body(&request)?).await?;
    Ok(NoContent)
}
