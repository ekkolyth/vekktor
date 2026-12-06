use laravel::http::Request;
use serde::de::DeserializeOwned;

use crate::errors::ApiError;

pub const INVALID_BODY: &str = "That request isn't valid. Update Vekktor and try again.";

pub fn body<T: DeserializeOwned>(request: &Request) -> Result<T, ApiError> {
    let bytes = request
        .content()
        .ok_or_else(|| ApiError::Invalid(INVALID_BODY.to_owned()))?;
    serde_json::from_slice(bytes).map_err(|_| ApiError::Invalid(INVALID_BODY.to_owned()))
}
