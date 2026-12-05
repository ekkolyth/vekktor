use laravel::http::{Next, Request, Response, middleware};
use protocol::{PROTOCOL_HEADER, PROTOCOL_VERSION};

use crate::errors::ApiError;

pub const VERSION_MISMATCH: &str = "This runner runs a different version of Vekktor. Update Vekktor and the runner to the same version.";

/// Refuses a client that speaks another protocol version. Requests without the header pass.
#[middleware]
pub async fn check_protocol(request: Request, next: Next) -> laravel::Result<Response> {
    if let Some(version) = request.header(PROTOCOL_HEADER)
        && version.trim() != PROTOCOL_VERSION.to_string()
    {
        return Err(ApiError::VersionMismatch(VERSION_MISMATCH.to_owned()).into());
    }
    Ok(next.run(request).await)
}
