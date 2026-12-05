use gpui_kit::assets::IconName;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Entity, IntoElement as _, ParentElement as _, Styled as _,
    prelude::FluentBuilder as _,
};
use protocol::{SetupStatus, Thread};
use runner_client::commands::RetrySetup;
use runner_client::{ConnectionState, Runner, RunnerStore};

use crate::send;

pub(crate) fn render(runner: &Entity<Runner>, thread: &Thread, store: &RunnerStore) -> AnyElement {
    let worktree = thread.worktree_id.and_then(|id| store.worktree(id));
    let offline = *store.connection() != ConnectionState::Connected;
    let creating = worktree.is_some_and(|worktree| {
        matches!(
            worktree.setup_status,
            SetupStatus::Pending | SetupStatus::Running
        )
    });
    let menu_runner = runner.clone();
    let menu_thread = thread.clone();
    // Tag paints its text as a plain string, which UI tests can't read, so the text is
    // also recorded for them; outside tests `test_text` changes nothing.
    let row = h_flex()
        .justify_between()
        .items_center()
        .gap_2()
        .child(Label::new(thread.title.clone()))
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .when(creating, |side| {
                    side.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(Spinner::new())
                            .child(Label::new("Creating worktree")),
                    )
                })
                .when(offline, |side| {
                    side.child(
                        Tag::warning()
                            .small()
                            .child("Runner offline")
                            .test_text("Runner offline"),
                    )
                })
                .when_some(worktree, |side, worktree| {
                    side.child(
                        Tag::secondary()
                            .small()
                            .child(worktree.branch.clone())
                            .test_text(worktree.branch.clone()),
                    )
                })
                .child(
                    Button::new("thread-actions")
                        .ghost()
                        .icon(IconName::Ellipsis)
                        .tooltip("Thread actions")
                        .accessibility_label("Thread actions")
                        .dropdown_menu(move |menu, window, cx| {
                            thread_list::thread_menu::build(
                                menu,
                                menu_runner.clone(),
                                &menu_thread,
                                window,
                                cx,
                            )
                        }),
                ),
        );
    let failed = worktree.filter(|worktree| worktree.setup_status == SetupStatus::Failed);
    v_flex()
        .gap_2()
        .px_4()
        .py_2()
        .child(row)
        .when_some(failed, |header, worktree| {
            let error = worktree.setup_error.clone().unwrap_or_default();
            let runner = runner.clone();
            let worktree_id = worktree.id;
            // Kit's Alert has no action slot, so the retry button sits under it.
            header.child(
                v_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        Alert::error("setup-failed", error.clone())
                            .title("Worktree setup failed")
                            .test_text("Worktree setup failed")
                            .test_text(error),
                    )
                    .child(Button::new("retry-setup").label("Retry setup").on_click(
                        move |_, window, cx| {
                            send(&runner, RetrySetup::new(worktree_id), window, cx)
                        },
                    )),
            )
        })
        .into_any_element()
}
