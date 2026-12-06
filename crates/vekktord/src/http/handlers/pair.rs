use laravel::http::{Json, Request};

use crate::auth;
use crate::http::input;

pub async fn store(request: Request) -> laravel::Result<Json<protocol::PairResponse>> {
    let pair: protocol::Pair = input::body(&request)?;
    Ok(Json(auth::redeem(pair).await?))
}
