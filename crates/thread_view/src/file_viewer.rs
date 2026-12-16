use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::text::TextViewState;
use gpui_kit::base::{TestSupportExt as _, TestTextExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, prelude::FluentBuilder as _,
};
use protocol::{ErrorCode, FileContent, ThreadId};
use runner_client::commands::ReadFile;
use runner_client::{ClientError, Runner};

use crate::file_link::{
    FileLink, directory_of, extension_of, find_file_link, open_external_link,
    resolve_relative_link, viewed_file_link_path,
};
use crate::link_preview::HostCheck;
use crate::markdown_images::MarkdownImages;

enum Body {
    Markdown(Entity<TextViewState>),
    Code(Entity<EditorState>),
}

enum Contents {
    Loading,
    Failed(&'static str),
    Ready { body: Body, truncated: bool },
}

pub(crate) struct FileViewer {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    path: String,
    focus: FocusHandle,
    contents: Contents,
    /// Set until the first paint after a code file opens, because the editor can only scroll
    /// once it has laid out its text.
    reveal_pending: bool,
    line: Option<u32>,
    images: MarkdownImages,
    host_check: HostCheck,
    _read: Task<()>,
}

impl EventEmitter<DismissEvent> for FileViewer {}

impl Focusable for FileViewer {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FileViewer {
    pub(crate) fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        link: FileLink,
        images: MarkdownImages,
        host_check: HostCheck,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut viewer = FileViewer {
            runner,
            thread_id,
            path: String::new(),
            focus: cx.focus_handle(),
            contents: Contents::Loading,
            reveal_pending: false,
            line: None,
            images,
            host_check,
            _read: Task::ready(()),
        };
        viewer.load(link, window, cx);
        viewer
    }

    /// Reads `link`'s file in place of the one shown.
    fn load(&mut self, link: FileLink, window: &mut Window, cx: &mut Context<Self>) {
        self.path = link.path.clone();
        self.line = link.line;
        self.contents = Contents::Loading;
        self.reveal_pending = false;
        window.focus(&self.focus, cx);
        let request = self.runner.update(cx, |runner, cx| {
            runner.send(
                ReadFile {
                    thread_id: self.thread_id,
                    path: link.path,
                },
                cx,
            )
        });
        self._read = cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| this.finish(result, window, cx))
                .ok();
        });
        cx.notify();
    }

    fn finish(
        &mut self,
        result: Result<FileContent, ClientError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.contents = match result {
            Ok(file) => {
                let body = self.body(&file.content, window, cx);
                Contents::Ready {
                    body,
                    truncated: file.truncated,
                }
            }
            Err(ClientError::Offline) => Contents::Failed("Runner offline"),
            Err(ClientError::Api(error)) => Contents::Failed(match error.code {
                ErrorCode::NotFound => "File not found.",
                ErrorCode::OutsideWorktree => "This file is outside the thread's worktree.",
                _ => "Can't preview this file.",
            }),
            Err(_) => Contents::Failed("Can't preview this file."),
        };
        cx.notify();
    }

    fn body(&mut self, content: &str, window: &mut Window, cx: &mut Context<Self>) -> Body {
        let extension = extension_of(&self.path);
        if matches!(extension.as_str(), "md" | "mdx") {
            return Body::Markdown(cx.new(|cx| TextViewState::markdown(content, cx)));
        }
        let text = SharedString::from(content.to_string());
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(highlight_language(&extension))
                .default_value(text)
        });
        if let Some(line) = self.line {
            let range = line_range(content, line);
            editor.update(cx, |state, cx| state.set_selected_range(range, cx));
            self.reveal_pending = true;
        }
        Body::Code(editor)
    }

    #[cfg(test)]
    pub(crate) fn target_line(&self) -> Option<u32> {
        self.line
    }

    /// The selected text and the editor's vertical scroll offset, for code files.
    #[cfg(test)]
    pub(crate) fn code_view(&self, cx: &gpui_kit::App) -> Option<(String, f32)> {
        let Contents::Ready {
            body: Body::Code(editor),
            ..
        } = &self.contents
        else {
            return None;
        };
        let state = editor.read(cx);
        let value = state.value().to_string();
        let selected = value[state.selected_range()].to_string();
        Some((selected, state.scroll_offset().y.into()))
    }

    fn reveal_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (
            Contents::Ready {
                body: Body::Code(editor),
                ..
            },
            Some(line),
        ) = (&self.contents, self.line)
        else {
            return;
        };
        let editor = editor.clone();
        cx.on_next_frame(window, move |this, _, cx| {
            let Contents::Ready {
                body: Body::Code(current),
                ..
            } = &this.contents
            else {
                return;
            };
            if *current != editor {
                return;
            }
            let content = editor.read(cx).value().to_string();
            let range = line_range(&content, line);
            editor.update(cx, |state, cx| state.set_selected_range(range, cx));
        });
    }
}

/// The bytes of the 1-based `line`, without its newline; the last line when `line` is past
/// the end.
fn line_range(content: &str, line: u32) -> Range<usize> {
    let mut start = 0;
    let mut lines = content.split('\n').peekable();
    let mut number = 1;
    while let Some(text) = lines.next() {
        if number == line || lines.peek().is_none() {
            return start..start + text.trim_end_matches('\r').len();
        }
        start += text.len() + 1;
        number += 1;
    }
    0..0
}

impl Render for FileViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.reveal_pending) {
            self.reveal_line(window, cx);
        }
        let theme = cx.theme();
        let (border, muted, background) = (theme.border, theme.muted_foreground, theme.background);
        let viewer = cx.entity();
        let name = self
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&self.path)
            .to_string();
        let directory = directory_of(&self.path).to_string();
        let copied_path = self.path.clone();
        let header = h_flex()
            .gap_2()
            .px_4()
            .py_2()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(Label::new(name).font_medium())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(Label::new(directory).text_color(muted)),
            )
            .child(
                Button::new("file-viewer-copy")
                    .ghost()
                    .small()
                    .icon(IconName::Copy)
                    .accessibility_label("Copy path")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied_path.clone()))
                    })
                    .test_text("Copy path"),
            )
            .child(
                Button::new("file-viewer-close")
                    .ghost()
                    .small()
                    .label("Close")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
                    .test_text("Close"),
            );
        let body = div().id("file-viewer-body").flex_1().min_h_0().p_4();
        let body = match &self.contents {
            Contents::Loading => body.child(
                div()
                    .id("file-viewer-loading")
                    .test_support()
                    .child(Spinner::new()),
            ),
            Contents::Failed(message) => body.child(Label::new(*message)),
            Contents::Ready {
                body: Body::Markdown(state),
                truncated,
            } => {
                let path = self.path.clone();
                body.overflow_y_scroll()
                    .child(
                        TextView::new(state)
                            .selectable(true)
                            .image_source(self.images.resolver(self.host_check))
                            .on_link_click(move |href, _, window, cx| {
                                let resolved = resolve_relative_link(href, directory_of(&path));
                                let target = viewed_file_link_path(&resolved, &path);
                                match find_file_link(&target) {
                                    Some(link) => viewer
                                        .update(cx, |viewer, cx| viewer.load(link, window, cx)),
                                    None => open_external_link(href, cx),
                                }
                            }),
                    )
                    .when(*truncated, |body| body.child(truncated_note(muted)))
            }
            Contents::Ready {
                body: Body::Code(editor),
                truncated,
            } => body
                .flex()
                .flex_col()
                .child(
                    Editor::new(editor)
                        .readonly(true)
                        .bordered(false)
                        .flex_1()
                        .min_h_0(),
                )
                .when(*truncated, |body| body.child(truncated_note(muted))),
        };
        v_flex()
            .id("file-viewer")
            .test_support()
            .absolute()
            .inset_0()
            .bg(background)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &gpui_kit::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.emit(DismissEvent);
                }
            }))
            .child(header)
            .child(body)
    }
}

/// The grammar name for a file extension; the highlighter has no alias for these three.
fn highlight_language(extension: &str) -> String {
    match extension {
        "jsx" | "mjs" | "cjs" => "javascript".to_string(),
        other => other.to_string(),
    }
}

fn truncated_note(muted: gpui_kit::Hsla) -> impl IntoElement {
    div()
        .id("file-viewer-truncated")
        .test_support()
        .child(Label::new("Showing the first 256 KB.").text_color(muted))
}

#[cfg(test)]
mod tests {
    use super::{highlight_language, line_range};

    #[test]
    fn script_extensions_without_a_grammar_name_use_javascript() {
        for extension in ["jsx", "mjs", "cjs"] {
            assert_eq!(highlight_language(extension), "javascript", "{extension}");
        }
        assert_eq!(highlight_language("rs"), "rs");
    }

    #[test]
    fn line_ranges_cover_one_line_without_its_newline() {
        let content = "one\ntwo\r\nthree";
        assert_eq!(line_range(content, 1), 0..3);
        assert_eq!(line_range(content, 2), 4..7);
        assert_eq!(line_range(content, 3), 9..14);
        assert_eq!(line_range(content, 99), 9..14);
    }
}
