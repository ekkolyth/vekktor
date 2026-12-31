use std::path::PathBuf;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::attachment::{
    Attachment, AttachmentContent, AttachmentGroup, AttachmentStatus, AttachmentTitle,
};
use gpui_kit::component::notification::Notification;
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, IntoElement as _,
    ParentElement as _, PathPromptOptions, Task, Window,
};
use protocol::AttachmentId;
use protocol::attachments::{
    AttachmentFile, MAX_ATTACHMENTS, TOO_MANY_ATTACHMENTS, attachment_limit_error,
};

use crate::Composer;

#[derive(Clone, Debug)]
pub(crate) struct PendingAttachment {
    /// Stable across removals, so a finished upload finds its chip.
    key: u64,
    name: String,
    mime: String,
    size_bytes: u64,
    pub(crate) status: AttachmentStatus,
    pub(crate) id: Option<AttachmentId>,
    pub(super) saved: Option<protocol::Attachment>,
}

/// The MIME type the daemon and providers see, guessed from the file name.
fn mime_for(name: &str) -> String {
    mime_guess::from_path(name)
        .first_or_octet_stream()
        .essence_str()
        .to_string()
}

impl Composer {
    pub(super) fn load_files(&mut self, rows: Vec<protocol::Attachment>) {
        for file in rows
            .into_iter()
            .filter(|a| a.thread_id == self.thread_id)
            .take(MAX_ATTACHMENTS)
        {
            self.next_key += 1;
            let expired = file
                .expires_at
                .is_some_and(|t| t <= protocol::Timestamp::now());
            self.attachments.push(PendingAttachment {
                key: self.next_key,
                name: file.name.clone(),
                mime: file.mime.clone(),
                size_bytes: file.size_bytes.max(0) as u64,
                status: if expired {
                    AttachmentStatus::Failed
                } else {
                    AttachmentStatus::Complete
                },
                id: Some(file.id),
                saved: Some(file),
            });
        }
    }
    pub(super) fn restore_attachments(
        &mut self,
        mut chips: Vec<PendingAttachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let space = MAX_ATTACHMENTS.saturating_sub(self.attachments.len() + self.reserved);
        if chips.len() > space {
            chips.truncate(space);
            window.push_notification(Notification::error(TOO_MANY_ATTACHMENTS), cx);
        }
        self.attachments.splice(0..0, chips);
    }
    /// The first limit the staged attachments plus `incoming` break, if any.
    fn limit_error(&self, incoming: &[(String, String, u64)]) -> Option<&'static str> {
        let files: Vec<AttachmentFile<'_>> = self
            .attachments
            .iter()
            .map(|attachment| AttachmentFile {
                name: &attachment.name,
                mime: &attachment.mime,
                size_bytes: attachment.size_bytes,
            })
            .chain(
                incoming
                    .iter()
                    .map(|(name, mime, size_bytes)| AttachmentFile {
                        name,
                        mime,
                        size_bytes: *size_bytes,
                    }),
            )
            .collect();
        attachment_limit_error(&files)
    }

    pub fn attachment_count(&self) -> usize {
        self.attachments.len()
    }

    /// Refuses the whole batch when it breaks a harness limit (`attachment_limit_error`),
    /// otherwise uploads it.
    pub fn add_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.attachments.len() + self.reserved + paths.len() > MAX_ATTACHMENTS {
            window.push_notification(Notification::error(TOO_MANY_ATTACHMENTS), cx);
            return;
        }
        let batch = paths.len();
        self.reserved += batch;
        let sizes = cx.background_spawn(async move {
            paths
                .into_iter()
                .map(|path| {
                    let size = std::fs::metadata(&path).map(|metadata| metadata.len());
                    (path, size)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let files = sizes.await;
            this.update_in(cx, |this, window, cx| {
                this.reserved -= batch;
                let mut staged = Vec::new();
                for (path, size) in files {
                    match size {
                        Ok(size) => {
                            let name = path.file_name().map_or_else(String::new, |name| {
                                name.to_string_lossy().into_owned()
                            });
                            staged.push((path, name, size));
                        }
                        Err(_error) => window
                            .push_notification(Notification::error("Couldn’t read this file."), cx),
                    }
                }
                let incoming: Vec<(String, String, u64)> = staged
                    .iter()
                    .map(|(_, name, size)| (name.clone(), mime_for(name), *size))
                    .collect();
                if let Some(error) = this.limit_error(&incoming) {
                    window.push_notification(Notification::error(error), cx);
                    return;
                }
                for ((path, ..), (name, mime, size)) in staged.into_iter().zip(incoming) {
                    let bytes = cx.background_spawn(async move { std::fs::read(&path) });
                    this.upload(name, mime, size, bytes, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = match picked.await {
                Ok(Ok(Some(paths))) => paths,
                // cancelled, or the picker went away with the window
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(_error)) => {
                    cx.update(|window, cx| {
                        window
                            .push_notification(Notification::error("Couldn’t read this file."), cx)
                    })
                    .ok();
                    return;
                }
            };
            this.update_in(cx, |this, window, cx| this.add_files(paths, window, cx))
                .ok();
        })
        .detach();
    }

    /// Copied files attach like picked ones; a copied image uploads as `pasted-<n>.<ext>`.
    /// Text falls through to the editor.
    pub(crate) fn paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut consumed = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => {
                    self.add_files(paths.paths().to_vec(), window, cx);
                    consumed = true;
                }
                ClipboardEntry::Image(image) => {
                    let name = format!("pasted-{}.{}", self.pasted + 1, image.format.extension());
                    let mime = mime_for(&name);
                    let size = image.bytes.len() as u64;
                    if self.attachments.len() + self.reserved >= MAX_ATTACHMENTS {
                        window.push_notification(Notification::error(TOO_MANY_ATTACHMENTS), cx);
                    } else if let Some(error) =
                        self.limit_error(&[(name.clone(), mime.clone(), size)])
                    {
                        window.push_notification(Notification::error(error), cx);
                    } else {
                        self.pasted += 1;
                        let bytes = Task::ready(Ok(image.bytes.clone()));
                        self.upload(name, mime, size, bytes, window, cx);
                    }
                    consumed = true;
                }
                ClipboardEntry::String(_) => {}
            }
        }
        consumed
    }

    fn upload(
        &mut self,
        name: String,
        mime: String,
        size_bytes: u64,
        bytes: Task<std::io::Result<Vec<u8>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.next_key += 1;
        let key = self.next_key;
        self.attachments.push(PendingAttachment {
            key,
            name: name.clone(),
            mime: mime.clone(),
            size_bytes,
            status: AttachmentStatus::Uploading,
            saved: None,
            id: None,
        });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = match bytes.await {
                Ok(bytes) => {
                    let Ok(request) = this.update(cx, |this, cx| {
                        let thread = this.thread_id;
                        this.runner.update(cx, |runner, cx| {
                            runner.upload_attachment(thread, name, mime, bytes, cx)
                        })
                    }) else {
                        return;
                    };
                    request.await.map_err(|error| error.user_message())
                }
                Err(_) => Err("Couldn’t read this file.".to_owned()),
            };
            this.update_in(cx, |this, window, cx| {
                // removed while it uploaded
                let Some(pending) = this.attachments.iter_mut().find(|a| a.key == key) else {
                    return;
                };
                match result {
                    Ok(attachment) => {
                        pending.status = AttachmentStatus::Complete;
                        pending.id = Some(attachment.id);
                        pending.saved = Some(attachment);
                        this.persist(None, cx);
                    }
                    Err(message) => {
                        pending.status = AttachmentStatus::Failed;
                        window.push_notification(Notification::error(message), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn remove_attachment(&mut self, key: u64, cx: &mut Context<Self>) {
        self.attachments.retain(|attachment| attachment.key != key);
        self.persist(None, cx);
        cx.notify();
    }
}

pub(crate) fn render(composer: &Composer, entity: &Entity<Composer>) -> AnyElement {
    AttachmentGroup::new("composer-attachments")
        .children(composer.attachments.iter().map(|attachment| {
            let key = attachment.key;
            let entity = entity.clone();
            Attachment::new()
                .id(("composer-attachment", key))
                .status(attachment.status)
                .content(
                    AttachmentContent::new().title(AttachmentTitle::new(attachment.name.clone())),
                )
                .on_remove(move |_, _, cx| {
                    entity.update(cx, |composer, cx| composer.remove_attachment(key, cx))
                })
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use crate::ComposerEvent;
    use crate::tests::open_composer;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn more_than_ten_files_or_files_over_20_mib_are_refused(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let dir = tempfile::tempdir().unwrap();
        let small: Vec<_> = (0..11)
            .map(|i| {
                let p = dir.path().join(format!("f{i}.txt"));
                std::fs::write(&p, b"x").unwrap();
                p
            })
            .collect();
        let big = dir.path().join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(20 * 1024 * 1024 + 1)
            .unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.add_files(small.clone(), window, cx));
            fixture
                .composer
                .update(cx, |c, cx| c.add_files(vec![big.clone()], window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        // A notification paints its message as plain text, which UI tests can't read; the
        // two messages are the daemon's own (`protocol::attachments`), so the count shows
        // both refusals.
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(window.notifications(cx).len(), 2);
        })
        .unwrap();
        fixture
            .composer
            .read_with(cx, |c, _| assert_eq!(c.attachment_count(), 0));
        assert!(
            !fixture
                .daemon
                .requests()
                .iter()
                .any(|r| r.0.starts_with("POST /api/attachments")),
            "nothing is uploaded"
        );
    }

    fn upload_content_type(
        fixture: &crate::tests::Fixture,
        cx: &mut TestAppContext,
        name: &str,
    ) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, b"x").unwrap();
        let attachment = runner_client::test_support::sample_value("change-attachment.json")["row"]
            ["row"]
            .clone();
        let thread = fixture.composer.read_with(cx, |c, _| c.thread_id());
        fixture.daemon.respond(
            &format!("POST /api/attachments?thread_id={}&name={name}", thread.0),
            201,
            attachment,
        );
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.add_files(vec![path.clone()], window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        fixture
            .daemon
            .content_types()
            .into_iter()
            .find(|r| r.0.contains(&format!("name={name}")))
            .and_then(|r| r.1)
    }

    #[gpui_kit::test]
    fn uploads_carry_the_guessed_mime_type(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        assert_eq!(
            upload_content_type(&fixture, cx, "notes.md").as_deref(),
            Some("text/markdown")
        );
        assert_eq!(
            upload_content_type(&fixture, cx, "README").as_deref(),
            Some("application/octet-stream")
        );
    }

    #[gpui_kit::test]
    fn an_oversized_image_and_a_long_name_are_refused(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("shot.png");
        std::fs::File::create(&shot)
            .unwrap()
            .set_len(3_932_161)
            .unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.add_files(vec![shot.clone()], window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
        })
        .unwrap();
        // a 256-character name can't exist on disk (names stop at 255 bytes), so the name
        // limit is checked where `add_files` and `paste` ask it
        fixture.composer.read_with(cx, |c, _| {
            let name = |length: usize| "a".repeat(length - 4) + ".txt";
            let check = |length: usize| c.limit_error(&[(name(length), "text/plain".into(), 1)]);
            assert_eq!(check(256), Some(protocol::attachments::NAME_TOO_LONG));
            assert_eq!(check(255), None);
        });
        fixture
            .composer
            .read_with(cx, |c, _| assert_eq!(c.attachment_count(), 0));
        assert!(
            !fixture
                .daemon
                .requests()
                .iter()
                .any(|r| r.0.starts_with("POST /api/attachments")),
            "nothing is uploaded"
        );
    }

    #[gpui_kit::test]
    fn two_quick_batches_cannot_pass_the_limit_together(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let dir = tempfile::tempdir().unwrap();
        let batch = |prefix: &str| -> Vec<_> {
            (0..6)
                .map(|i| {
                    let p = dir.path().join(format!("{prefix}{i}.txt"));
                    std::fs::write(&p, b"x").unwrap();
                    p
                })
                .collect()
        };
        let (first, second) = (batch("a"), batch("b"));
        let attachment = runner_client::test_support::sample_value("change-attachment.json")["row"]
            ["row"]
            .clone();
        let thread = fixture.composer.read_with(cx, |c, _| c.thread_id());
        for i in 0..6 {
            fixture.daemon.respond(
                &format!("POST /api/attachments?thread_id={}&name=a{i}.txt", thread.0),
                201,
                attachment.clone(),
            );
        }
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.composer.update(cx, |c, cx| {
                c.add_files(first.clone(), window, cx);
                c.add_files(second.clone(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        fixture
            .composer
            .read_with(cx, |c, _| assert_eq!(c.attachment_count(), 6));
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn pasted_images_upload_with_numbered_names(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let image = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, b"png".to_vec());
        let item = gpui_kit::ClipboardItem::new_image(&image);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.composer.update(cx, |c, cx| {
                assert!(c.paste(&item, window, cx));
                assert!(c.paste(&item, window, cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
        let thread = fixture.composer.read_with(cx, |c, _| c.thread_id());
        // the two uploads run side by side, so their arrival order is not fixed
        let mut uploads: Vec<(String, Option<String>)> = fixture
            .daemon
            .content_types()
            .into_iter()
            .filter(|r| r.0.starts_with("POST /api/attachments"))
            .collect();
        uploads.sort();
        assert_eq!(
            uploads,
            ["pasted-1.png", "pasted-2.png"].map(|name| (
                format!("POST /api/attachments?thread_id={}&name={name}", thread.0),
                Some("image/png".to_string())
            ))
        );
    }

    #[gpui_kit::test]
    fn an_uploaded_file_is_sent_with_the_message(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let attachment = runner_client::test_support::sample_value("change-attachment.json")["row"]
            ["row"]
            .clone();
        let thread = fixture.composer.read_with(cx, |c, _| c.thread_id());
        fixture.daemon.respond(
            &format!("POST /api/attachments?thread_id={}&name=notes.md", thread.0),
            201,
            attachment.clone(),
        );
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("notes.md");
        std::fs::write(&notes, b"# notes").unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.add_files(vec![notes.clone()], window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx);
            window.input("see attached", cx);
            window.press("enter", cx);
        })
        .unwrap();
        let id: protocol::AttachmentId = serde_json::from_value(attachment["id"].clone()).unwrap();
        assert!(
            matches!(&fixture.events.borrow()[0], ComposerEvent::Submit { attachment_ids, .. } if *attachment_ids == vec![id])
        );
        let (_, _, body) = fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0.starts_with("POST /api/attachments"))
            .unwrap();
        assert_eq!(body, b"# notes");
    }

    #[gpui_kit::test]
    fn restoring_a_draft_cannot_exceed_ten_attachments(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.composer.update(cx, |composer, cx| {
                let chip = super::PendingAttachment {
                    key: 1,
                    name: "sample".into(),
                    mime: "text/plain".into(),
                    size_bytes: 1,
                    status: super::AttachmentStatus::Complete,
                    saved: None,
                    id: Some(protocol::AttachmentId::new()),
                };
                composer.attachments.push(chip.clone());
                composer.restore(
                    crate::Draft {
                        content: "prompt".into(),
                        attachments: vec![chip; 10],
                    },
                    window,
                    cx,
                );
                assert!(composer.attachment_count() <= 10);
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_failed_upload_holds_send_until_it_is_removed(cx: &mut TestAppContext) {
        let fixture = open_composer(cx, Some(protocol::Provider::Claude));
        let thread = fixture.composer.read_with(cx, |c, _| c.thread_id());
        fixture.daemon.respond(
            &format!("POST /api/attachments?thread_id={}&name=notes.md", thread.0),
            500,
            serde_json::Value::Null,
        );
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("notes.md");
        std::fs::write(&notes, b"# notes").unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            fixture
                .composer
                .update(cx, |c, cx| c.add_files(vec![notes.clone()], window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(fixture.input.clone(), cx);
            window.input("see attached", cx);
            window.press("enter", cx);
        })
        .unwrap();

        assert!(fixture.events.borrow().is_empty());
        assert_eq!(
            fixture.composer.read_with(cx, |c, _| c.attachments.len()),
            1
        );
    }
}
