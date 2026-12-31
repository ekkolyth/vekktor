use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Image, ImageFormat, Window};
use protocol::attachments::is_image;
use protocol::{Attachment, AttachmentId, MessageId};

use crate::ThreadView;

pub(crate) enum Preview {
    Loading,
    Ready(Arc<Image>),
    /// Shown as the plain attachment chip.
    Failed,
}

/// The four MIME values of `protocol::attachments::IMAGE_TYPES`.
pub(crate) fn image_format(mime: &str) -> Option<ImageFormat> {
    match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

impl ThreadView {
    pub(crate) fn preview(&self, id: AttachmentId) -> Option<Arc<Image>> {
        match self.previews.get(&id) {
            Some(Preview::Ready(image)) => Some(image.clone()),
            _ => None,
        }
    }

    /// Fetches each image attachment's bytes the first time it appears in the transcript.
    pub(crate) fn ensure_previews(&mut self, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let Some(transcript) = store.read(cx).transcript(self.thread_id) else {
            return;
        };
        let wanted: Vec<(AttachmentId, MessageId, String)> = transcript
            .attachments
            .iter()
            .flat_map(|(message, attachments)| {
                attachments
                    .iter()
                    .filter(|attachment| {
                        is_image(&attachment.mime) && !self.previews.contains_key(&attachment.id)
                    })
                    .map(|Attachment { id, mime, .. }| (*id, *message, mime.clone()))
            })
            .collect();
        for (id, message, mime) in wanted {
            self.previews.insert(id, Preview::Loading);
            let request = self
                .runner
                .update(cx, |runner, cx| runner.fetch_attachment(id, cx));
            cx.spawn(async move |this, cx| {
                let preview = match (request.await, image_format(&mime)) {
                    (Ok(bytes), Some(format)) => {
                        Preview::Ready(Arc::new(Image::from_bytes(format, bytes)))
                    }
                    (Ok(_), None) => Preview::Failed,
                    (Err(error), _) => {
                        log::warn!(
                            attachment_id:% = id.0, error = error.log_kind(); "failed to fetch attachment"
                        );
                        Preview::Failed
                    }
                };
                this.update(cx, |this, cx| {
                    this.previews.insert(id, preview);
                    this.remeasure_message(message, cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Opens the image in the system viewer, from a copy in the temp folder.
    pub(crate) fn open_image(
        &mut self,
        id: AttachmentId,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = self
            .runner
            .update(cx, |runner, cx| runner.fetch_attachment(id, cx));
        let path = std::env::temp_dir().join(format!("vekktor-{}-{}", id.0, safe_file_name(name)));
        window
            .spawn(cx, async move |cx| {
                let written = match request.await {
                    Ok(bytes) => write_private_copy(&path, &bytes)
                        .map_err(|_| "Couldn’t save this file.".to_owned()),
                    Err(error) => Err(error.user_message()),
                };
                cx.update(|window, cx| match written {
                    Ok(()) => cx.open_with_system(&path),
                    Err(message) => window.push_notification(Notification::error(message), cx),
                })
                .ok();
            })
            .detach();
    }

    /// Asks where to save the attachment, then writes its bytes there.
    pub(crate) fn save_attachment(
        &mut self,
        id: AttachmentId,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = self
            .runner
            .update(cx, |runner, cx| runner.fetch_attachment(id, cx));
        let chosen = cx.prompt_for_new_path(&download_directory(), Some(&safe_file_name(name)));
        window
            .spawn(cx, async move |cx| {
                let path = match chosen.await {
                    Ok(Ok(Some(path))) => path,
                    // cancelled, or the picker went away with the window
                    Ok(Ok(None)) | Err(_) => return,
                    Ok(Err(_error)) => {
                        cx.update(|window, cx| {
                            window.push_notification(
                                Notification::error("Couldn’t save this file."),
                                cx,
                            )
                        })
                        .ok();
                        return;
                    }
                };
                let written = match request.await {
                    Ok(bytes) => std::fs::write(&path, bytes)
                        .map_err(|_| "Couldn’t save this file.".to_owned()),
                    Err(error) => Err(error.user_message()),
                };
                if let Err(message) = written {
                    cx.update(|window, cx| {
                        window.push_notification(Notification::error(message), cx)
                    })
                    .ok();
                }
            })
            .detach();
    }
}

/// Writes `bytes` to a new file only this user can read. A file or link already at `path` is
/// removed first rather than written through, since `/tmp` is shared.
fn write_private_copy(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = platform::private_file()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)
}

/// The attachment's name without any folders, so it cannot point outside the folder it is
/// written to.
fn safe_file_name(name: &str) -> String {
    Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment")
        .to_string()
}

pub(crate) fn download_directory() -> PathBuf {
    let Some(home) = platform::user_home() else {
        return std::env::temp_dir();
    };
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::write_private_copy;

    #[test]
    fn the_viewer_copy_is_private_and_never_written_through_a_planted_link() {
        let folder = tempfile::tempdir().unwrap();
        let copy = folder.path().join("vekktor-image.png");
        let victim = folder.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        symlink(&victim, &copy).unwrap();

        write_private_copy(&copy, b"image").unwrap();

        assert_eq!(std::fs::read(&copy).unwrap(), b"image");
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        write_private_copy(&copy, b"second").unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"second");
    }
}
