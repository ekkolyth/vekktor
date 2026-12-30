use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{StyledExt as _, TestTextExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::sidebar::SidebarItem;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Collapsible, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, ElementId, Entity, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, WeakEntity, Window, div,
    prelude::FluentBuilder as _, pulsating_between,
};
use protocol::{PrState, Thread, ThreadAction, Timestamp};
use runner_client::commands::UpdateThreadCmd;
use runner_client::{Runner, send};

use crate::status::{ThreadStatus, elapsed};
use crate::{OpenThread, ThreadList, thread_menu};

/// The status colours of the EkkoOS harness (`code-thread-status.ts`).
pub fn status_color(status: ThreadStatus, theme: &Theme) -> Hsla {
    match status {
        ThreadStatus::PlanReady
        | ThreadStatus::Approval
        | ThreadStatus::Question
        | ThreadStatus::Secret
        | ThreadStatus::Unread => theme.success,
        ThreadStatus::Working => theme.info,
        ThreadStatus::Waiting => theme.sidebar_primary,
        ThreadStatus::Failed => theme.danger,
        ThreadStatus::Interrupted => theme.warning,
        ThreadStatus::Archived | ThreadStatus::Snoozed | ThreadStatus::Idle => {
            theme.muted_foreground
        }
    }
}

pub fn pr_state_label(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open",
        PrState::Merged => "merged",
        PrState::Closed => "closed",
    }
}

#[derive(Clone)]
pub struct ThreadRow {
    pub thread: Thread,
    pub status: ThreadStatus,
    pub branch: Option<SharedString>,
    /// The newest pull request: its number and state.
    pub pr: Option<(i64, PrState)>,
    pub started: Option<Timestamp>,
    pub selected: bool,
    pub menu_open: bool,
    pub focus: FocusHandle,
    pub runner: Entity<Runner>,
    pub list: WeakEntity<ThreadList>,
}

#[derive(Clone)]
pub struct ShowMore(pub Rc<dyn Fn(&mut App)>);

/// The rows of one sidebar group, with an optional trailing "Show more" button.
#[derive(Clone)]
pub struct ThreadRows {
    pub rows: Vec<ThreadRow>,
    pub show_more: Option<ShowMore>,
    pub collapsed: bool,
}

impl ThreadRows {
    pub fn new(rows: Vec<ThreadRow>, show_more: Option<ShowMore>) -> Self {
        Self {
            rows,
            show_more,
            collapsed: false,
        }
    }

    /// Paints the rows; the icon rail shows none.
    pub fn build(self, id: ElementId, window: &mut Window, cx: &mut App) -> AnyElement {
        if self.collapsed {
            return div().into_any_element();
        }
        v_flex()
            .id(id)
            .w_full()
            .gap_1()
            .children(self.rows.into_iter().map(|row| row.render(window, cx)))
            .when_some(self.show_more, |list, show_more| {
                list.child(
                    Button::new("show-more")
                        .ghost()
                        .w_full()
                        .label("Show more")
                        .on_click(move |_, _, cx| (show_more.0)(cx)),
                )
            })
            .into_any_element()
    }
}

impl Collapsible for ThreadRows {
    fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }
}

impl SidebarItem for ThreadRows {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        self.build(id.into(), window, cx)
    }
}

impl ThreadRow {
    fn render(self, window: &mut Window, cx: &mut App) -> AnyElement {
        let thread_id = self.thread.id;
        let group = SharedString::from(format!("thread-group-{}", thread_id.0));
        let color = status_color(self.status, cx.theme());
        let archived = self.thread.archived_at.is_some();
        let revealed = self.focus.is_focused(window) || self.menu_open;
        let theme = cx.theme().clone();

        let dot = div().size_2().rounded_full().bg(color);
        let dot = if self.status == ThreadStatus::Working {
            dot.with_animation(
                SharedString::from(format!("thread-pulse-{}", thread_id.0)),
                Animation::new(Duration::from_secs(2))
                    .repeat()
                    .with_easing(pulsating_between(0.4, 1.0)),
                |dot, level| dot.opacity(level),
            )
            .into_any_element()
        } else {
            dot.into_any_element()
        };

        let detail = (self.branch.is_some() || self.pr.is_some()).then(|| {
            let tooltip = self.branch.clone();
            h_flex()
                .id(SharedString::from(format!("thread-detail-{}", thread_id.0)))
                .gap_1()
                .text_color(theme.muted_foreground)
                .when_some(
                    self.branch.clone().filter(|_| self.pr.is_none()),
                    |line, branch| {
                        line.child(Icon::new(IconName::GitBranch).size_4())
                            .child(Label::new(branch).truncate())
                    },
                )
                .when_some(self.pr, |line, (number, state)| {
                    line.child(Icon::new(IconName::GitPullRequest).size_4())
                        .child(Label::new(format!("#{number} {}", pr_state_label(state))))
                })
                .when_some(tooltip, |line, branch| {
                    line.tooltip(move |window, cx| Tooltip::new(branch.clone()).build(window, cx))
                })
        });

        let runner = self.runner.clone();
        let archive_runner = self.runner.clone();
        let menu_thread = self.thread.clone();
        let list = self.list.clone();
        let (archive_label, archive_icon, archive_action) = if archived {
            (
                "Unarchive",
                IconName::ArchiveRestore,
                ThreadAction::Unarchive,
            )
        } else {
            ("Archive", IconName::Archive, ThreadAction::Archive)
        };
        let actions = h_flex()
            .absolute()
            .top_1()
            .right_1()
            .gap_1()
            // the row behind the buttons opens its thread on click
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!revealed, |actions| {
                actions
                    .invisible()
                    .group_hover(group.clone(), |style| style.visible())
            })
            .child(
                Button::new(SharedString::from(format!(
                    "thread-archive-{}",
                    thread_id.0
                )))
                .ghost()
                .xsmall()
                .icon(archive_icon)
                .tooltip(archive_label)
                .accessibility_label(archive_label)
                .on_click(move |_, window, cx| {
                    send(
                        &archive_runner,
                        UpdateThreadCmd::new(thread_id, archive_action.clone()),
                        window,
                        cx,
                    )
                }),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "thread-actions-{}",
                    thread_id.0
                )))
                .ghost()
                .xsmall()
                .icon(IconName::Ellipsis)
                .tooltip("Thread actions")
                .accessibility_label("Thread actions")
                .dropdown_menu({
                    let runner = runner.clone();
                    let thread = menu_thread.clone();
                    move |menu, window, cx| {
                        thread_menu::build(menu, runner.clone(), &thread, window, cx)
                    }
                })
                .on_open_change(move |open, _, cx| {
                    let open = *open;
                    list.update(cx, |list, cx| list.set_menu_open(thread_id, open, cx))
                        .ok();
                }),
            );

        let timer = self
            .started
            .filter(|_| self.status == ThreadStatus::Working && !archived)
            .map(|started| {
                let text = elapsed(started, jiff::Timestamp::now());
                div()
                    .absolute()
                    .bottom_2()
                    .right_2()
                    .child(Tag::secondary().small().child(text.clone()).test_text(text))
            });

        let select = self.list.clone();
        let checked = select
            .upgrade()
            .is_some_and(|list| list.read(cx).checked.contains(&thread_id));
        let selected = self.selected;
        let title = SharedString::from(self.thread.title.clone());
        let row = v_flex()
            .id(SharedString::from(format!("thread-item-{}", thread_id.0)))
            .test_support()
            .track_focus(&self.focus)
            .role(Role::TreeItem)
            .aria_label(title.clone())
            .aria_selected(selected)
            .w_full()
            .gap_1()
            .p_2()
            .rounded(theme.radius)
            .text_sm()
            .cursor_pointer()
            .hover(|style| {
                style
                    .bg(theme.sidebar_accent)
                    .text_color(theme.sidebar_accent_foreground)
            })
            .when(selected, |row| {
                row.font_medium()
                    .bg(theme.sidebar_accent)
                    .text_color(theme.sidebar_accent_foreground)
            })
            .on_click(move |_, window, cx| {
                window.dispatch_action(Box::new(OpenThread { thread_id }), cx)
            })
            .child(
                h_flex()
                    .gap_2()
                    .when(archived, |row| {
                        row.child(
                            Button::new(SharedString::from(format!("check-{}", thread_id.0)))
                                .ghost()
                                .small()
                                .label(if checked { "✓" } else { "□" })
                                .accessibility_label("Select for deletion")
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    select
                                        .update(cx, |list, cx| {
                                            if !list.checked.remove(&thread_id) {
                                                list.checked.insert(thread_id);
                                            }
                                            cx.notify();
                                        })
                                        .ok();
                                }),
                        )
                    })
                    .child(dot)
                    .child(Label::new(self.status.label()).text_color(color)),
            )
            .child(Label::new(title).truncate())
            .when_some(detail, |row, detail| row.child(detail));

        div()
            .id(SharedString::from(format!("thread-row-{}", thread_id.0)))
            .group(group)
            .relative()
            .w_full()
            .child(row)
            .child(actions)
            .children(timer)
            .context_menu(move |menu, window, cx| {
                thread_menu::build(menu, runner.clone(), &menu_thread, window, cx)
            })
            .into_any_element()
    }
}
