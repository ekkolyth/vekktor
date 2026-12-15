use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use laravel::db;
use laravel::model::{create, update};
use laravel::str::Ulid;
use laravel::time::SignedDuration;
use protocol::{AttachmentId, Entity, EntityKind};

pub use protocol::attachments::is_image;
use protocol::attachments::{
    ATTACHMENT_TOO_LARGE, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS, TOO_MANY_ATTACHMENTS,
};

use crate::changes;
use crate::commands::WRITE_ATTEMPTS;
use crate::errors::ApiError;
use crate::git;
use crate::models::Attachment;
use crate::worktrees::stored_precision;

pub const MISSING: &str = "That file is missing or its details do not match. Attach it again.";

const MAX_ATTACHMENT_NAME_LENGTH: usize = 255;
const MAX_NATIVE_IMAGE_BYTES: i64 = 3_932_160;
const MAX_NATIVE_IMAGES_BASE64_BYTES: i64 = 25_165_824;
const IMAGE_LIMIT_ERROR: &str = "Images can be up to 3.75 MiB each and 18 MiB combined.";
const UPLOAD_EXPIRY_HOURS: i64 = 1;
const MAX_FILE_NAME_BYTES: usize = 255;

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
        return Some(TOO_MANY_ATTACHMENTS);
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
        } else if file.size_bytes > MAX_ATTACHMENT_BYTES as i64 {
            return Some(ATTACHMENT_TOO_LARGE);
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

/// Stages an upload: a row with no owner that expires in an hour unless a send claims it, and
/// its bytes under `<home>/attachments/<thread_id>/`.
pub async fn store(
    thread_id: Ulid,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> laravel::Result<Attachment> {
    let size_bytes = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    let file = AttachedFile {
        name,
        mime,
        size_bytes,
    };
    if let Some(message) = limit_error(&[file]) {
        return Err(ApiError::Invalid(message.to_owned()).into());
    }
    let id = laravel::str::ulid();
    let folder = git::runner_home()
        .join("attachments")
        .join(thread_id.to_string());
    let path = folder.join(file_name(id, name));
    // Written before the row, so a row never points at a file that isn't there. A crash between
    // the write and the commit leaves the file until the thread's folder is deleted.
    tokio::fs::create_dir_all(&folder).await?;
    if let Err(error) = tokio::fs::write(&path, bytes).await {
        remove_file(&path);
        return Err(error.into());
    }
    let now = stored_precision(laravel::now().timestamp());
    let stored = db::transaction(async |_tx| {
        let attachment = create!(Attachment {
            id,
            thread_id,
            message_id: None,
            queued_message_id: None,
            name,
            mime,
            size_bytes,
            storage_path: path.to_string_lossy().into_owned(),
            created_at: now,
            expires_at: Some(now + SignedDuration::from_hours(UPLOAD_EXPIRY_HOURS)),
        })
        .await?;
        changes::record(Entity::Attachment((&attachment).into())).await?;
        Ok(attachment)
    })
    .await;
    if stored.is_err() {
        remove_file(&path);
    }
    stored
}

/// `{id}-{name}` with every character outside `[A-Za-z0-9._-]` replaced, at most 255 bytes. A
/// long name loses the end of its stem, not its extension, which providers read an image's type
/// from.
fn file_name(id: Ulid, name: &str) -> String {
    let prefix = format!("{id}-");
    let base = Path::new(name)
        .file_name()
        .map(|base| base.to_string_lossy().into_owned())
        .unwrap_or_default();
    let safe: String = base
        .chars()
        .map(|character| match character {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => character,
            _ => '_',
        })
        .collect();
    let safe = if safe.is_empty() {
        "file".to_owned()
    } else {
        safe
    };
    let room = MAX_FILE_NAME_BYTES - prefix.len();
    if safe.len() <= room {
        return format!("{prefix}{safe}");
    }
    let extension = safe
        .rfind('.')
        .filter(|dot| *dot > 0 && safe.len() - dot < room)
        .map_or("", |dot| &safe[dot..]);
    let stem = &safe[..room - extension.len()];
    format!("{prefix}{stem}{extension}")
}

fn remove_file(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), error = %error, "failed to remove attachment file");
    }
}

/// Deletes uploads no send claimed before they expired, with their files.
pub async fn prune_expired() -> laravel::Result<usize> {
    let now = laravel::now().timestamp();
    let candidates = Attachment::query()
        .filter(
            Attachment::message_id.is_null()
                & Attachment::queued_message_id.is_null()
                & Attachment::expires_at.le(now),
        )
        .get()
        .await?;
    let mut pruned = 0;
    for candidate in candidates {
        // a send may have claimed it since the read above
        let deleted = db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
            let Some(attachment) = Attachment::find(candidate.id).await? else {
                return Ok(None);
            };
            if attachment.message_id.is_some() || attachment.queued_message_id.is_some() {
                return Ok(None);
            }
            let id = attachment.id.to_string();
            let path = attachment.storage_path.clone();
            attachment.delete().await?;
            changes::record_delete(EntityKind::Attachment, &id).await?;
            Ok(Some(path))
        })
        .await?;
        if let Some(path) = deleted {
            remove_file(Path::new(&path));
            pruned += 1;
        }
    }
    Ok(pruned)
}

/// Removes the files of a queued message's attachments; the caller deletes the rows.
pub(crate) fn remove_files(attachments: &[Attachment]) {
    for attachment in attachments {
        remove_file(Path::new(&attachment.storage_path));
    }
}

/// The note appended to the user's message for each attached file. Names are JSON-quoted, with
/// the line separators JSON leaves raw escaped too, so a name can't break the note's line.
pub fn attachment_text(files: &[(String, PathBuf)]) -> String {
    files
        .iter()
        .map(|(name, path)| {
            let display_name = serde_json::to_string(name)
                .unwrap_or_default()
                .replace('\u{0085}', "\\u0085")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029");
            format!(
                "\n\n[Attached file {display_name} is saved at: {}]",
                path.display()
            )
        })
        .collect()
}

/// The message's attachments as the provider prompt carries them: the note for every file, the
/// images to send natively, and every file's path.
pub async fn prompt_parts(
    message_id: Ulid,
) -> laravel::Result<(String, Vec<PathBuf>, Vec<PathBuf>)> {
    let attachments = Attachment::query()
        .filter(Attachment::message_id.eq(message_id))
        .order_by(Attachment::created_at.asc())
        .order_by(Attachment::id.asc())
        .get()
        .await?;
    Ok(prompt_parts_of(&attachments))
}

/// `prompt_parts` for attachments already loaded, such as a queued message's.
pub fn prompt_parts_of(attachments: &[Attachment]) -> (String, Vec<PathBuf>, Vec<PathBuf>) {
    let files: Vec<(String, PathBuf)> = attachments
        .iter()
        .map(|attachment| {
            (
                attachment.name.clone(),
                PathBuf::from(&attachment.storage_path),
            )
        })
        .collect();
    let images = attachments
        .iter()
        .filter(|attachment| is_image(&attachment.mime))
        .map(|attachment| PathBuf::from(&attachment.storage_path))
        .collect();
    let paths = files.iter().map(|(_, path)| path.clone()).collect();
    (attachment_text(&files), images, paths)
}
