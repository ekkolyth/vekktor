use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{
    WindowExt as _,
    button::Button,
    h_flex,
    input::{Input, InputState},
    label::Label,
    notification::Notification,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    prelude::FluentBuilder as _, px,
};
use protocol::{CommandId, GitAction, GitDraft, GitRequest, GitStatus, ThreadId};
use runner_client::{
    Runner,
    commands::{DraftGit, GetGit, RunGit},
};

pub fn open(runner: Entity<Runner>, thread_id: ThreadId, window: &mut Window, cx: &mut App) {
    let request = runner.update(cx, |r, cx| r.send(GetGit { thread_id }, cx));
    window
        .spawn(cx, async move |cx| {
            let result = request.await;
            cx.update(|window, cx| match result {
                Err(e) => window.push_notification(Notification::error(e.user_message()), cx),
                Ok(status) => {
                    let panel = cx.new(|cx| Panel {
                        runner,
                        thread_id,
                        status,
                        confirmed: false,
                        busy: false,
                        selected: vec![],
                        title: cx.new(|cx| {
                            InputState::new(window, cx).placeholder("Commit message or PR title")
                        }),
                        body: cx.new(|cx| {
                            TextareaState::new(window, cx)
                                .placeholder("PR description")
                                .auto_grow(3, 8)
                        }),
                    });
                    window.open_dialog(cx, move |d, _, _| {
                        d.title("Git").width(px(620.)).child(panel.clone())
                    });
                }
            })
            .ok();
        })
        .detach()
}
struct Panel {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    status: GitStatus,
    confirmed: bool,
    busy: bool,
    selected: Vec<String>,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
}
impl Panel {
    fn draft(&mut self, for_pr: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let request = self.runner.update(cx, |r, cx| {
            r.send(
                DraftGit {
                    thread_id: self.thread_id,
                    body: GitDraft {
                        files: self.selected.clone(),
                        for_pr,
                    },
                },
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(text) => {
                        this.title
                            .update(cx, |input, cx| input.set_value(text.title, window, cx));
                        if for_pr {
                            this.body
                                .update(cx, |input, cx| input.set_value(text.body, window, cx));
                        }
                    }
                    Err(e) => window.push_notification(Notification::error(e.user_message()), cx),
                }
                cx.notify()
            })
            .ok();
        })
        .detach();
        cx.notify()
    }
    fn apply(&mut self, action: GitAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let request = self.runner.update(cx, |r, cx| {
            r.send(
                RunGit {
                    thread_id: self.thread_id,
                    body: GitRequest {
                        command_id: CommandId::new(),
                        branch: self.status.branch.clone(),
                        action,
                        confirm_default: self.confirmed,
                    },
                },
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(_) => window.close_dialog(cx),
                    Err(e) => window.push_notification(Notification::error(e.user_message()), cx),
                }
                cx.notify()
            })
            .ok();
        })
        .detach();
        cx.notify()
    }
}
impl Render for Panel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.status.files.iter().enumerate().map(|(i, file)| {
            let name = file.clone();
            let selected = self.selected.contains(file);
            Button::new(SharedString::from(format!("file-{i}")))
                .label(format!("{} {file}", if selected { "✓" } else { "+" }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if selected {
                        this.selected.retain(|f| f != &name)
                    } else {
                        this.selected.push(name.clone())
                    }
                    cx.notify()
                }))
        });
        v_flex()
            .gap_2()
            .child(Label::new(self.status.branch.clone()))
            .child(
                v_flex()
                    .gap_1()
                    .id("changed-files")
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .children(files),
            )
            .child(Input::new(&self.title))
            .child(Textarea::new(&self.body))
            .child(Label::new(
                "Drafting sends the selected changes or branch diff to Claude.",
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("draft-commit")
                            .label("Draft commit")
                            .on_click(cx.listener(|this, _, w, cx| this.draft(false, w, cx))),
                    )
                    .child(
                        Button::new("draft-pr")
                            .label("Draft PR")
                            .on_click(cx.listener(|this, _, w, cx| this.draft(true, w, cx))),
                    ),
            )
            .when(self.busy, |col| col.child(Label::new("Working…")))
            .when_else(
                self.status.default_branch && !self.confirmed,
                |col| {
                    col.child(
                        Button::new("confirm-default")
                            .label("Allow actions on the default branch")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirmed = true;
                                cx.notify()
                            })),
                    )
                },
                |col| {
                    col.child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("commit").label("Commit selected").on_click(
                                cx.listener(|this, _, w, cx| {
                                    this.apply(
                                        GitAction::Commit {
                                            files: this.selected.clone(),
                                            message: this.title.read(cx).value().to_string(),
                                        },
                                        w,
                                        cx,
                                    )
                                }),
                            ))
                            .child(Button::new("push").label("Push").on_click(
                                cx.listener(|this, _, w, cx| this.apply(GitAction::Push, w, cx)),
                            ))
                            .child(Button::new("pull").label("Pull").on_click(
                                cx.listener(|this, _, w, cx| this.apply(GitAction::Pull, w, cx)),
                            ))
                            .child(Button::new("create-pr").label("Create PR").on_click(
                                cx.listener(|this, _, w, cx| {
                                    this.apply(
                                        GitAction::CreatePr {
                                            title: this.title.read(cx).value().to_string(),
                                            body: this.body.read(cx).value().to_string(),
                                        },
                                        w,
                                        cx,
                                    )
                                }),
                            )),
                    )
                },
            )
    }
}
