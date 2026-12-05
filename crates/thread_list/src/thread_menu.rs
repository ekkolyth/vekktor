use std::cell::Cell;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Subscription, Window,
};
use protocol::{SnoozeDuration, Thread, ThreadAction, ThreadId};
use runner_client::commands::{DeleteThread, UpdateThreadCmd};
use runner_client::{Command, Runner};

const SNOOZE_OPTIONS: [(&str, SnoozeDuration); 4] = [
    ("1 hour", SnoozeDuration::OneHour),
    ("3 hours", SnoozeDuration::ThreeHours),
    ("1 day", SnoozeDuration::OneDay),
    ("1 week", SnoozeDuration::OneWeek),
];

/// The actions for one thread, shared by its sidebar row and its header.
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
    let title = thread.title.clone();
    let rename_runner = runner.clone();
    menu = menu.item(
        PopupMenuItem::new("Rename…").on_click(move |_, window, cx| {
            open_rename(rename_runner.clone(), thread_id, title.clone(), window, cx)
        }),
    );
    if archived {
        menu = menu.item(
            PopupMenuItem::new("Delete")
                .on_click(move |_, window, cx| open_delete(runner.clone(), thread_id, window, cx)),
        );
    }
    menu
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

/// Runs the command in the background; a failure shows as an error notification.
fn send<C: Command + 'static>(
    runner: &Entity<Runner>,
    command: C,
    window: &mut Window,
    cx: &mut App,
) where
    C::Response: Send + 'static,
{
    let request = runner.update(cx, |runner, cx| runner.send(command, cx));
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = request.await {
                // the window may have closed while the command ran
                cx.update(|window, cx| {
                    window.push_notification(Notification::error(error.user_message()), cx)
                })
                .ok();
            }
        })
        .detach();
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
    let footer = cx.new(|cx| RenameFooter::new(runner, thread_id, input.clone(), cx));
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
        cx: &mut Context<Self>,
    ) -> RenameFooter {
        let subscription = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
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
}

impl Render for RenameFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.title(cx);
        let runner = self.runner.clone();
        let thread_id = self.thread_id;
        DialogFooter::new().child(
            Button::new("rename-save")
                .primary()
                .label("Save")
                .disabled(title.is_empty())
                .on_click(move |_, window, cx| {
                    send(
                        &runner,
                        UpdateThreadCmd::new(thread_id, ThreadAction::Rename(title.clone())),
                        window,
                        cx,
                    );
                    window.close_dialog(cx);
                }),
        )
    }
}

fn open_delete(runner: Entity<Runner>, thread_id: ThreadId, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let runner = runner.clone();
        alert
            .title("Delete thread?")
            .description("This permanently deletes the thread, its messages, and its attachments.")
            .ok_text("Delete")
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                send(&runner, DeleteThread::new(thread_id), window, cx);
                true
            })
    });
}
