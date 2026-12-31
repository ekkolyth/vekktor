use crate::{ThreadView, attachment_preview::download_directory};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use protocol::{
    CommandId, ImplementPlan, PlanStatus, ProposedPlan, SavePlan, Thread, ThreadId, TurnId,
};
use runner_client::{
    Runner,
    commands::{ImplementPlanCmd, SavePlanCmd},
    send,
};

fn implement(
    runner: &Entity<Runner>,
    thread_id: ThreadId,
    turn_id: TurnId,
    new_thread_id: Option<ThreadId>,
    window: &mut Window,
    cx: &mut App,
) {
    let command = ImplementPlanCmd {
        thread_id,
        body: ImplementPlan {
            command_id: CommandId::new(),
            turn_id,
            new_thread_id,
        },
    };
    let response = runner.update(cx, |runner, cx| runner.send(command, cx));
    window
        .spawn(cx, async move |cx| {
            let result = response.await;
            cx.update(|window, cx| match result {
                Ok(_) => {
                    if let Some(thread_id) = new_thread_id {
                        window.dispatch_action(Box::new(thread_list::OpenThread { thread_id }), cx);
                    }
                }
                Err(error) => {
                    window.push_notification(Notification::error(error.user_message()), cx);
                }
            })
            .ok();
        })
        .detach();
}

pub(crate) fn render(
    view: &ThreadView,
    thread: &Thread,
    plan: &ProposedPlan,
    cx: &Context<ThreadView>,
) -> AnyElement {
    let thread_id = thread.id;
    let turn_id = plan.turn_id;
    let active = plan.status == PlanStatus::Active;
    let collapsed = view.collapsed_plan == Some(turn_id);
    let copy = plan.markdown.clone();
    let download = copy.clone();
    let runner = view.runner.clone();
    let fresh = runner.clone();
    let save = runner.clone();
    let toolbar = h_flex()
        .gap_2()
        .flex_wrap()
        .child(
            Button::new("plan-toggle")
                .ghost()
                .label(if collapsed { "Expand" } else { "Collapse" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.collapsed_plan = (!collapsed).then_some(turn_id);
                    cx.notify();
                })),
        )
        .child(
            Button::new("plan-copy")
                .ghost()
                .label("Copy")
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                }),
        )
        .child(
            Button::new("plan-download")
                .ghost()
                .label("Download")
                .on_click(move |_, window, cx| {
                    let path = cx.prompt_for_new_path(&download_directory(), Some("plan.md"));
                    let text = download.clone();
                    window
                        .spawn(cx, async move |cx| {
                            if let Ok(Ok(Some(path))) = path.await
                                && let Err(error) = std::fs::write(path, text)
                            {
                                cx.update(|window, cx| {
                                    window.push_notification(
                                        Notification::error(error.to_string()),
                                        cx,
                                    )
                                })
                                .ok();
                            }
                        })
                        .detach();
                }),
        )
        .when(active && thread.worktree_id.is_some(), |row| {
            row.child(
                Button::new("plan-save")
                    .label("Save to workspace")
                    .on_click(move |_, window, cx| {
                        send(
                            &save,
                            SavePlanCmd {
                                thread_id,
                                body: SavePlan {
                                    command_id: CommandId::new(),
                                    turn_id,
                                },
                            },
                            window,
                            cx,
                        )
                    }),
            )
        })
        .when(active, |row| {
            row.child(
                Button::new("plan-implement")
                    .primary()
                    .label("Implement plan")
                    .on_click(move |_, window, cx| {
                        implement(&runner, thread_id, turn_id, None, window, cx)
                    }),
            )
            .child(
                Button::new("plan-new")
                    .label("Implement in new thread")
                    .on_click(move |_, window, cx| {
                        implement(
                            &fresh,
                            thread_id,
                            turn_id,
                            Some(ThreadId::new()),
                            window,
                            cx,
                        )
                    }),
            )
        });
    GroupBox::new()
        .outline()
        .title(Label::new(if active { "Plan ready" } else { "Draft plan" }))
        .child(
            v_flex()
                .gap_2()
                .when(!collapsed, |column| {
                    column.child(
                        div()
                            .id("plan-scroll")
                            .max_h(px(280.))
                            .overflow_y_scroll()
                            .child(
                                TextView::markdown(
                                    SharedString::from(format!("plan-{}", turn_id.0)),
                                    plan.markdown.clone(),
                                )
                                .image_source(view.image_source()),
                            ),
                    )
                })
                .child(toolbar),
        )
        .into_any_element()
}
