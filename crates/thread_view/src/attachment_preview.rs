use std::sync::Arc;

use gpui_kit::{Context, Image, ImageFormat};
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
fn image_format(mime: &str) -> Option<ImageFormat> {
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
                            "failed to fetch attachment attachment_id={} error={error:#}",
                            id.0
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
}
