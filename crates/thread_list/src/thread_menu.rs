use std::cell::Cell;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window,
};
use protocol::{SnoozeDuration, Thread, ThreadAction, ThreadId};
use runner_client::commands::{AddPrLinkCmd, DeleteThread, UpdateThreadCmd};
use runner_client::{Runner, send};

const SNOOZE_OPTIONS: [(&str, SnoozeDuration); 4] = [
    ("1 hour", SnoozeDuration::OneHour),
    ("3 hours", SnoozeDuration::ThreeHours),
    ("1 day", SnoozeDuration::OneDay),
    ("1 week", SnoozeDuration::OneWeek),
];

/// The actions for one thread, shared by its sidebar row and the details row.
pub fn build(
    menu: PopupMenu,
    runner: Entity<Runner>,
    thread: &Thread,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let thread_id = thread.id;
    let archived = thread.archived_at.is_some();
    let snoozed = thread.snoozed_until.is_some();

    let (label, action) = if archived {
        ("Unarchive", ThreadAction::Unarchive)
    } else {
        ("Archive", ThreadAction::Archive)
    };
    let mut menu = menu.item(update_item(label, &runner, thread_id, action));
    if !archived && !snoozed {
        let runner = runner.clone();
        menu = menu.submenu("Snooze", window, cx, move |mut submenu, _, _| {
            for (label, duration) in SNOOZE_OPTIONS {
                submenu = submenu.item(update_item(
                    label,
                    &runner,
                    thread_id,
                    ThreadAction::Snooze(duration),
                ));
            }
            submenu
        });
    }
    if snoozed {
        menu = menu.item(update_item(
            "Unsnooze",
            &runner,
            thread_id,
            ThreadAction::Unsnooze,
        ));
    }
    menu = menu.separator();
    if archived {
        let runner = runner.clone();
        menu = menu.item(
            PopupMenuItem::new("Delete")
                .danger()
                .on_click(move |_, window, cx| open_delete(runner.clone(), thread_id, window, cx)),
        );
    }
    let title = thread.title.clone();
    let rename_runner = runner.clone();
    menu.item(
        PopupMenuItem::new("Rename…").on_click(move |_, window, cx| {
            open_rename(rename_runner.clone(), thread_id, title.clone(), window, cx)
        }),
    )
    .item(
        PopupMenuItem::new("Add pull request…").on_click(move |_, window, cx| {
            open_add_pull_request(runner.clone(), thread_id, window, cx)
        }),
    )
}

fn update_item(
    label: &'static str,
    runner: &Entity<Runner>,
    thread_id: ThreadId,
    action: ThreadAction,
) -> PopupMenuItem {
    let runner = runner.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        send(
            &runner,
            UpdateThreadCmd::new(thread_id, action.clone()),
            window,
            cx,
        )
    })
}

fn open_rename(
    runner: Entity<Runner>,
    thread_id: ThreadId,
    title: String,
    window: &mut Window,
    cx: &mut App,
) {
    // The dialog builder may run again while open, so the input and footer are made once here.
    let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
    let footer = cx.new(|cx| RenameFooter::new(runner, thread_id, input.clone(), window, cx));
    let focus_input = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus_input.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        dialog
            .title("Rename thread")
            .child(Input::new(&input).id("rename-title"))
            .footer(footer.clone())
    });
}

struct RenameFooter {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl RenameFooter {
    fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> RenameFooter {
        let subscription = cx.subscribe_in(
            &input,
            window,
            |footer, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => footer.save(window, cx),
                _ => {}
            },
        );
        RenameFooter {
            runner,
            thread_id,
            input,
            _subscription: subscription,
        }
    }

    fn title(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn save(&self, window: &mut Window, cx: &mut App) {
        let title = self.title(cx);
        if title.is_empty() {
            return;
        }
        send(
            &self.runner,
            UpdateThreadCmd::new(self.thread_id, ThreadAction::Rename(title)),
            window,
            cx,
        );
        window.close_dialog(cx);
    }
}

impl Render for RenameFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        DialogFooter::new().child(
            Button::new("rename-save")
                .primary()
                .label("Save")
                .disabled(self.title(cx).is_empty())
                .on_click(cx.listener(|footer, _, window, cx| footer.save(window, cx))),
        )
    }
}

fn open_add_pull_request(
    runner: Entity<Runner>,
    thread_id: ThreadId,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| {
        InputState::new(window, cx).placeholder("https://github.com/owner/repo/pull/123")
    });
    let footer = cx.new(|cx| AddPrFooter::new(runner, thread_id, input.clone(), window, cx));
    let focus_input = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus_input.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        dialog
            .title("Add pull request")
            .child(
                v_flex()
                    .gap_2()
                    .child(Label::new("Pull request URL"))
                    .child(Input::new(&input).id("pr-url")),
            )
            .footer(footer.clone())
    });
}

struct AddPrFooter {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    input: Entity<InputState>,
    sending: bool,
    _subscription: Subscription,
}

impl AddPrFooter {
    fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AddPrFooter {
        let subscription = cx.subscribe_in(
            &input,
            window,
            |footer, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => footer.save(window, cx),
                _ => {}
            },
        );
        AddPrFooter {
            runner,
            thread_id,
            input,
            sending: false,
            _subscription: subscription,
        }
    }

    fn url(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url(cx);
        if url.is_empty() || self.sending {
            return;
        }
        self.sending = true;
        cx.notify();
        let request = self.runner.update(cx, |runner, cx| {
            runner.send(AddPrLinkCmd::new(self.thread_id, url), cx)
        });
        cx.spawn_in(window, async move |footer, cx| {
            let result = request.await;
            // the window may have closed while the link was added
            cx.update(|window, cx| match result {
                Ok(_) => window.close_dialog(cx),
                Err(error) => {
                    window.push_notification(Notification::error(error.user_message()), cx)
                }
            })
            .ok();
            footer
                .update(cx, |footer, cx| {
                    footer.sending = false;
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }
}

impl Render for AddPrFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        DialogFooter::new().child(
            Button::new("add-pr")
                .primary()
                .label("Add PR")
                .disabled(self.url(cx).is_empty() || self.sending)
                .on_click(cx.listener(|footer, _, window, cx| footer.save(window, cx))),
        )
    }
}

fn open_delete(runner: Entity<Runner>, thread_id: ThreadId, window: &mut Window, cx: &mut App) {
    delete_checked(runner, vec![thread_id], window, cx)
}

pub(super) fn delete_checked(
    runner: Entity<Runner>,
    ids: Vec<ThreadId>,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let runner = runner.clone();
        let ids = ids.clone();
        alert
            .title(if ids.len() == 1 {
                "Delete thread?".to_owned()
            } else {
                format!("Delete {} threads?", ids.len())
            })
            .description(
                "This permanently deletes the selected threads, messages, and attachments.",
            )
            .ok_text("Delete")
            .ok_variant(ButtonVariant::Danger)
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                for &id in &ids {
                    send(&runner, DeleteThread::new(id), window, cx);
                }
                true
            })
    });
}
