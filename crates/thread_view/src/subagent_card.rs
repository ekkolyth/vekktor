use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Entity, IntoElement as _, ParentElement as _, SharedString, Styled as _,
    prelude::FluentBuilder as _,
};
use protocol::{Task, TaskStatus, ToolEvent};

use crate::{ThreadView, toggle_listener, tool_step};

/// One subagent with its own tool steps and the subagents it started, nested.
pub(crate) fn render(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    task: &Task,
    events: &[ToolEvent],
    tasks: &[Task],
    ix: usize,
) -> AnyElement {
    let key = format!("subagent-{}", task.id.0);
    let open = view.expanded.contains(&key);
    let (tag, status) = match task.status {
        TaskStatus::Running => (Tag::info(), "Running"),
        TaskStatus::Completed => (Tag::success(), "Completed"),
        TaskStatus::Failed => (Tag::danger(), "Failed"),
        TaskStatus::Stopped => (Tag::secondary(), "Stopped"),
    };
    // Button and Tag paint their text as plain strings, which UI tests can't read, so
    // the text is also recorded for them; outside tests `test_text` changes nothing.
    let title = h_flex()
        .gap_2()
        .items_center()
        .child(
            Button::new(SharedString::from(key.clone()))
                .ghost()
                .xsmall()
                .label(task.description.clone())
                .on_click(toggle_listener(entity, key, ix))
                .test_text(task.description.clone()),
        )
        .child(tag.small().child(status).test_text(status));
    GroupBox::new()
        .id(SharedString::from(format!("subagent-card-{}", task.id.0)))
        .outline()
        .title(title)
        .when(open, |card| {
            let tracking_ended = task.status != TaskStatus::Running;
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
            card.child(
                v_flex()
                    .gap_2()
                    .children(
                        steps.into_iter().map(|event| {
                            tool_step::render(view, entity, event, tracking_ended, ix)
                        }),
                    )
                    .children(
                        children
                            .into_iter()
                            .map(|child| render(view, entity, child, events, tasks, ix)),
                    ),
            )
        })
        .into_any_element()
}
