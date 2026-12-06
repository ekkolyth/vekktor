use laravel::http::{NoContent, Request};
use laravel::routing::Params;
use laravel::str::Ulid;
use protocol::{AnswerSecret, CommandOnly, SecretId};

use crate::http::input;
use crate::secrets;

pub async fn answer(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: AnswerSecret = input::body(&request)?;
    secrets::answer(SecretId(id), input).await?;
    Ok(NoContent)
}

pub async fn decline(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let input: CommandOnly = input::body(&request)?;
    secrets::decline(SecretId(id), input.command_id).await?;
    Ok(NoContent)
}
