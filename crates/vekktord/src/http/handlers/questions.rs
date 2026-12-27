use laravel::http::{NoContent, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::{AnswerQuestion, CommandOnly, QuestionId};

use crate::http::input;
use crate::questions;

pub async fn answer_approval(
    Params(id): Params<Ulid>,
    request: Request,
) -> laravel::Result<NoContent> {
    crate::approvals::answer(id, input::body(&request)?).await?;
    Ok(NoContent)
}

pub async fn answer(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: AnswerQuestion = input::body(&request)?;
    questions::answer(QuestionId(id), input).await?;
    Ok(NoContent)
}

pub async fn dismiss(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    questions::dismiss(QuestionId(id), input.command_id).await?;
    Ok(NoContent)
}

pub async fn resume(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    questions::resume(QuestionId(id), input.command_id).await?;
    Ok(NoContent)
}
