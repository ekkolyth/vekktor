use laravel::axum;
use laravel::context::Context;
use tower::ServiceExt as _;

use crate::errors::ApiError;
use crate::mcp::{self, McpCaller};
use crate::models::Turn;
use crate::secrets;

const NOT_FROM_THIS_THREAD: &str = "This request is not from this thread.";

/// The bearer is the thread capability. Its SHA-256 is matched by equality: the capability is
/// 256 random bits, so lookup timing reveals nothing usable.
pub async fn handle(
    mut request: axum::extract::Request,
) -> laravel::Result<axum::response::Response> {
    let turn = authenticate(request.headers()).await?;
    let context =
        Context::current().ok_or_else(|| laravel::Error::msg("no application context"))?;
    request.extensions_mut().insert(McpCaller {
        thread_id: turn.thread_id,
        context,
    });
    let response = mcp::service()
        .clone()
        .oneshot(request)
        .await
        .unwrap_or_else(|never| match never {});
    Ok(response.map(axum::body::Body::new))
}

fn unauthorized() -> laravel::Error {
    ApiError::Unauthorized(NOT_FROM_THIS_THREAD.to_owned()).into()
}

pub(crate) async fn authenticate(headers: &axum::http::HeaderMap) -> laravel::Result<Turn> {
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|bearer| !bearer.is_empty())
        .ok_or_else(unauthorized)?;
    let turn = Turn::query()
        .filter(Turn::secret_capability_hash.eq(secrets::capability_hash(bearer)))
        .order_by(Turn::created_at.desc())
        .first()
        .await?
        .ok_or_else(unauthorized)?;
    Ok(turn)
}
