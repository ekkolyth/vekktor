use gpui_kit::assets::IconName;
use gpui_kit::base::{TestSupportExt as _, TestTextExt as _};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use protocol::{PrLink, SetupStatus, Thread};
use runner_client::commands::{RemovePrLink, RetrySetup};
use runner_client::{ConnectionState, Runner, RunnerStore};
use thread_list::status::is_working;
use thread_list::thread_row::pr_state_label;

use crate::send;

pub(crate) fn render(
    runner: &Entity<Runner>,
    thread: &Thread,
    store: &RunnerStore,
    cx: &App,
) -> AnyElement {
    let worktree = thread.worktree_id.and_then(|id| store.worktree(id));
    let offline = *store.connection() != ConnectionState::Connected;
    let creating = is_working(store.latest_turn(thread.id))
        && worktree.is_some_and(|worktree| worktree.path.is_none());
    let menu_runner = runner.clone();
    let git_runner = runner.clone();
    let thread_id = thread.id;
    let menu_thread = thread.clone();
    let badges = store
        .pr_links(thread.id)
        .into_iter()
        .map(|link| pr_badge(runner, link));
    let start = h_flex()
        .gap_2()
        .items_center()
        .flex_wrap()
        .children(badges)
        .when_some(
            thread
                .canvas
                .as_ref()
                .and_then(|page| runner.read(cx).canvas_url(thread_id, &page.url)),
            |bar, url| {
                let runner = runner.clone();
                bar.child(
                    Button::new("open-canvas")
                        .ghost()
                        .label("Open Canvas")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .child(
                    Button::new("stop-canvas")
                        .ghost()
                        .label("Stop Canvas")
                        .on_click(move |_, w, cx| {
                            send(
                                &runner,
                                runner_client::commands::StopCanvas::new(thread_id),
                                w,
                                cx,
                            )
                        }),
                )
            },
        )
        .when(worktree.is_some() && !offline, |bar| {
            bar.child(Button::new("git-actions").ghost().label("Git").on_click(
                move |_, window, cx| {
                    crate::git_panel::open(git_runner.clone(), thread_id, window, cx)
                },
            ))
        })
        .into_any_element();
    let end = h_flex()
        .gap_2()
        .items_center()
        .min_w_0()
        .when(offline, |side| side.child(Label::new("Runner offline")))
        .when(creating, |side| {
            side.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(Spinner::new())
                    .child(Label::new("Creating worktree")),
            )
        })
        .when_some(worktree, |side, worktree| {
            side.child(Icon::new(IconName::GitBranch).size_4())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(Label::new(worktree.name.clone())),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(Label::new(worktree.branch.clone())),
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
        )
        .into_any_element();
    composer::details_row::details_row(Some(start), Some(end), cx).into_any_element()
}

fn pr_badge(runner: &Entity<Runner>, link: &PrLink) -> AnyElement {
    let id = link.id;
    let url = link.url.clone();
    let runner = runner.clone();
    let text = format!("#{} {}", link.number, pr_state_label(link.state));
    // Tag paints its text as a plain string, which UI tests can't read, so the text is
    // also recorded for them; outside tests `test_text` changes nothing.
    h_flex()
        .gap_1()
        .items_center()
        .child(
            div()
                .id(SharedString::from(format!("pr-{}", id.0)))
                .test_support()
                .cursor_pointer()
                .on_click(move |_, _, cx| cx.open_url(&url))
                .child(
                    Tag::secondary()
                        .outline()
                        .small()
                        .child(text.clone())
                        .test_text(text),
                ),
        )
        .child(
            Button::new(SharedString::from(format!("remove-pr-{}", id.0)))
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .accessibility_label(format!("Remove PR #{}", link.number))
                .on_click(move |_, window, cx| send(&runner, RemovePrLink::new(id), window, cx)),
        )
        .into_any_element()
}

pub(crate) fn setup_alert(
    runner: &Entity<Runner>,
    thread: &Thread,
    store: &RunnerStore,
) -> Option<AnyElement> {
    let worktree = thread
        .worktree_id
        .and_then(|id| store.worktree(id))
        .filter(|worktree| worktree.setup_status == SetupStatus::Failed)?;
    let error = worktree.setup_error.clone().unwrap_or_default();
    let runner = runner.clone();
    let worktree_id = worktree.id;
    // Kit's Alert has no action slot, so the retry button sits under it.
    Some(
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
                move |_, window, cx| send(&runner, RetrySetup::new(worktree_id), window, cx),
            ))
            .into_any_element(),
    )
}
