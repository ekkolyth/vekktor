use gpui_kit::assets::IconName;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, prelude::FluentBuilder as _, px,
};
use jiff::tz::TimeZone;
use protocol::{Task, TaskStatus, ToolEvent};

use crate::message_row::{self, Activity};
use crate::{ThreadView, toggle_listener};

/// One subagent with its own tool steps and the subagents it started, nested.
pub(crate) fn render(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    task: &Task,
    events: &[ToolEvent],
    tasks: &[Task],
    ix: usize,
    cx: &App,
) -> AnyElement {
    let key = format!("subagent-{}", task.id.0);
    let open = view.expanded.contains(&key);
    let status = match task.status {
        TaskStatus::Running => "Running",
        TaskStatus::Completed => "Completed",
        TaskStatus::Failed => "Failed",
        TaskStatus::Stopped => "Stopped",
    };
    let theme = cx.theme();
    // Button paints its text as a plain string, which UI tests can't read, so the text is
    // also recorded for them; outside tests `test_text` changes nothing.
    let title = h_flex()
        .gap_2()
        .items_center()
        .child(Icon::new(IconName::Bot))
        .child(
            Button::new(SharedString::from(key.clone()))
                .ghost()
                .xsmall()
                .label(task.description.clone())
                .on_click(toggle_listener(entity, key, ix))
                .test_text(task.description.clone()),
        )
        .child(Label::new(status).text_color(theme.muted_foreground));
    GroupBox::new()
        .id(SharedString::from(format!("subagent-card-{}", task.id.0)))
        .outline()
        .title(title)
        .when(open, |card| {
            let mut steps: Vec<&ToolEvent> = events
                .iter()
                .filter(|event| event.task_id == Some(task.id))
                .collect();
            steps.sort_by_key(|event| (event.started_at, event.id));
            let mut children: Vec<&Task> = tasks
                .iter()
                .filter(|child| child.parent_task_id == Some(task.id))
                .collect();
            children.sort_by_key(|child| (child.started_at, child.id));
            let last_active = task
                .completed_at
                .or_else(|| {
                    steps
                        .iter()
                        .map(|event| event.completed_at.unwrap_or(event.started_at))
                        .max()
                })
                .unwrap_or(task.started_at);
            let last_tool = task
                .last_tool
                .as_deref()
                .filter(|tool| !events.iter().any(|event| event.name == *tool));
            let details = [
                Some(
                    last_active
                        .to_zoned_datetime(TimeZone::system())
                        .strftime("%-I:%M %p")
                        .to_string(),
                ),
                task.subagent_type.clone(),
                last_tool.map(str::to_string),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let activity = message_row::activity(
                view,
                entity,
                Activity {
                    key: format!("subagent-activity-{}", task.id.0),
                    steps,
                    reasoning: None,
                    live: task.status == TaskStatus::Running,
                    failed: None,
                },
                ix,
                cx,
            );
            card.child(
                v_flex()
                    .gap_2()
                    .id(SharedString::from(format!("subagent-body-{}", task.id.0)))
                    .max_h(px(256.))
                    .overflow_y_scroll()
                    .child(Label::new(task.description.clone()))
                    .child(Label::new(details).text_color(theme.muted_foreground))
                    .children(task.summary.clone().map(Label::new))
                    .children(activity)
                    .children(
                        children
                            .into_iter()
                            .map(|child| render(view, entity, child, events, tasks, ix, cx)),
                    ),
            )
        })
        .into_any_element()
}
