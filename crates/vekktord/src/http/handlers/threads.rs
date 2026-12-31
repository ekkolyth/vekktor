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

pub async fn stop_background(
    Params(id): Params<Ulid>,
    request: Request,
) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    threads::stop_background(ThreadId(id), input.command_id).await?;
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

pub async fn find(
    Params(id): Params<Ulid>,
    request: Request,
) -> laravel::Result<Json<Vec<MessageId>>> {
    use crate::models::{Message, Turn};
    threads::live_thread(id).await?;
    let search: protocol::Search = input::body(&request)?;
    let needle = search.query.trim().to_lowercase();
    if needle.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let plans: std::collections::HashSet<_> = Turn::query()
        .filter(Turn::thread_id.eq(id) & Turn::plan.is_not_null())
        .get()
        .await?
        .into_iter()
        .filter(|turn| {
            turn.plan
                .as_ref()
                .is_some_and(|p| p.0.markdown.to_lowercase().contains(&needle))
        })
        .filter_map(|turn| turn.assistant_message_id)
        .collect();
    let matches = Message::query()
        .filter(Message::thread_id.eq(id) & Message::hidden.eq(false))
        .order_by(Message::id.asc())
        .get()
        .await?
        .into_iter()
        .filter(|m| plans.contains(&m.id) || m.content.to_lowercase().contains(&needle))
        .map(|m| MessageId(m.id))
        .collect();
    Ok(Json(matches))
}

pub async fn fork(request: Request) -> laravel::Result<NoContent> {
    threads::fork(input::body(&request)?).await?;
    Ok(NoContent)
}

pub async fn search(request: Request) -> laravel::Result<Json<Vec<ThreadId>>> {
    let input: protocol::Search = input::body(&request)?;
    Ok(Json(threads::search_messages(&input.query).await?))
}
