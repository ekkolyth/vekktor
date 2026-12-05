use laravel::model::update;
use laravel::str::Ulid;
use protocol::AttachmentId;
use protocol::attachments::is_image;

use crate::errors::ApiError;
use crate::models::Attachment;

pub const MISSING: &str = "That file is missing or its details do not match. Attach it again.";

const MAX_ATTACHMENTS: usize = 10;
const MAX_ATTACHMENT_BYTES: i64 = 20 * 1024 * 1024;
const MAX_ATTACHMENT_NAME_LENGTH: usize = 255;
const MAX_NATIVE_IMAGE_BYTES: i64 = 3_932_160;
const MAX_NATIVE_IMAGES_BASE64_BYTES: i64 = 25_165_824;
const IMAGE_LIMIT_ERROR: &str = "Images can be up to 3.75 MiB each and 18 MiB combined.";

/// What the size limits look at, for a stored row or an upload that has no row yet.
pub struct AttachedFile<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub size_bytes: i64,
}

impl<'a> From<&'a Attachment> for AttachedFile<'a> {
    fn from(attachment: &'a Attachment) -> Self {
        Self {
            name: &attachment.name,
            mime: &attachment.mime,
            size_bytes: attachment.size_bytes,
        }
    }
}

/// Images go to the provider base64-encoded, so their combined limit counts encoded bytes.
pub fn limit_error(files: &[AttachedFile]) -> Option<&'static str> {
    if files.len() > MAX_ATTACHMENTS {
        return Some("Attach up to 10 files.");
    }
    let mut encoded_image_bytes = 0;
    for file in files {
        // JS `.length` counts UTF-16 units.
        if file.name.encode_utf16().count() > MAX_ATTACHMENT_NAME_LENGTH {
            return Some("Filenames can be up to 255 characters.");
        }
        if is_image(file.mime) {
            encoded_image_bytes += 4 * ((file.size_bytes + 2) / 3);
            if file.size_bytes > MAX_NATIVE_IMAGE_BYTES
                || encoded_image_bytes > MAX_NATIVE_IMAGES_BASE64_BYTES
            {
                return Some(IMAGE_LIMIT_ERROR);
            }
        } else if file.size_bytes > MAX_ATTACHMENT_BYTES {
            return Some("Files can be up to 20 MiB.");
        }
    }
    None
}

/// Loads the staged uploads `ids` names for `thread_id`. Each must still be unclaimed and
/// unexpired. The caller moves them onto a message or a queued message in the same transaction.
pub async fn consume(ids: &[AttachmentId], thread_id: Ulid) -> laravel::Result<Vec<Attachment>> {
    let now = laravel::now().timestamp();
    let mut attachments = Vec::with_capacity(ids.len());
    for id in ids {
        let staged = Attachment::find(id.0).await?.filter(|attachment| {
            attachment.thread_id == thread_id
                && attachment.message_id.is_none()
                && attachment.queued_message_id.is_none()
                && attachment
                    .expires_at
                    .is_some_and(|expires_at| expires_at > now)
        });
        match staged {
            Some(attachment) => attachments.push(attachment),
            None => return Err(ApiError::Invalid(MISSING.to_owned()).into()),
        }
    }
    let files: Vec<AttachedFile> = attachments.iter().map(Into::into).collect();
    if let Some(message) = limit_error(&files) {
        return Err(ApiError::Invalid(message.to_owned()).into());
    }
    Ok(attachments)
}

/// Clears the upload's expiry: an owned attachment lives as long as its owner.
pub(crate) async fn claim(
    attachment: &mut Attachment,
    message_id: Option<Ulid>,
    queued_message_id: Option<Ulid>,
) -> laravel::Result<()> {
    update!(attachment {
        message_id,
        queued_message_id,
        expires_at: None,
    })
    .await?;
    crate::changes::record(protocol::Entity::Attachment((&*attachment).into())).await?;
    Ok(())
}
