use laravel::http::{File, Json, Query, Request, StatusCode};
use laravel::routing::Params;
use laravel::str::Ulid;

use crate::errors::ApiError;
use crate::models::{Attachment, Thread};

#[laravel::query]
pub struct UploadQuery {
    #[default]
    pub thread_id: String,
    #[default]
    pub name: String,
}

/// The body is the file's raw bytes and `content-type` its MIME type. The thread may not exist
/// yet: the client uploads before it sends `CreateThread` with the same id.
pub async fn store(
    Query(query): Query<UploadQuery>,
    request: Request,
) -> laravel::Result<(StatusCode, Json<protocol::Attachment>)> {
    let thread_id: Ulid = query
        .thread_id
        .parse()
        .map_err(|_| ApiError::not_found::<Thread>())?;
    if Thread::find(thread_id)
        .await?
        .is_some_and(|thread| thread.deleted_at.is_some())
    {
        return Err(ApiError::not_found::<Thread>().into());
    }
    let mime = request
        .header("content-type")
        .unwrap_or("application/octet-stream");
    let bytes = request
        .content()
        .map(|bytes| &bytes[..])
        .unwrap_or_default();
    let attachment = crate::attachments::store(thread_id, &query.name, mime, bytes).await?;
    Ok((
        StatusCode::CREATED,
        Json(protocol::Attachment::from(&attachment)),
    ))
}

pub async fn show(Params(id): Params<Ulid>) -> laravel::Result<File> {
    let attachment = Attachment::find_or_fail(id).await?;
    Ok(File::new(attachment.storage_path).content_type(attachment.mime))
}
