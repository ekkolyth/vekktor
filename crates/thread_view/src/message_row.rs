use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::attachment::{
    Attachment, AttachmentContent, AttachmentGroup, AttachmentMedia, AttachmentStatus,
    AttachmentTitle,
};
use gpui_kit::component::bubble::{Bubble, BubbleVariant};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::label::Label;
use gpui_kit::component::message::{Message, MessageAlignment, MessageContent};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, IntoElement as _, ParentElement as _, SharedString, Styled as _, div,
    prelude::FluentBuilder as _,
};
use protocol::attachments::is_image;
use protocol::{Role, Task, ToolEvent};

use crate::file_link::{find_file_link, open_external_link};
use crate::{ThreadView, subagent_card, toggle_listener, tool_step};

pub(crate) fn render(entity: &Entity<ThreadView>, ix: usize, cx: &App) -> AnyElement {
    let view = entity.read(cx);
    let store = view.store(cx);
    let Some(transcript) = store.read(cx).transcript(view.thread_id) else {
        return div().into_any_element();
    };
    let Some(message) = transcript.messages.get(ix) else {
        return div().into_any_element();
    };
    let id = message.id.0;
    match message.role {
        Role::User => {
            let attachments = transcript
                .attachments
                .get(&message.id)
                .filter(|attachments| !attachments.is_empty())
                .map(|attachments| {
                    AttachmentGroup::new(SharedString::from(format!("attachments-{id}"))).children(
                        attachments.iter().map(|attachment| {
                            let content = AttachmentContent::new()
                                .title(AttachmentTitle::new(attachment.name.clone()));
                            let chip = Attachment::new()
                                .id(SharedString::from(format!(
                                    "attachment-{}",
                                    attachment.id.0
                                )))
                                .status(AttachmentStatus::Complete);
                            match view
                                .preview(attachment.id)
                                .filter(|_| is_image(&attachment.mime))
                            {
                                Some(image) => chip
                                    .media(AttachmentMedia::new().src(image))
                                    .content(content),
                                None => chip.content(content),
                            }
                        }),
                    )
                });
            Message::new()
                .id(SharedString::from(format!("message-{id}")))
                .alignment(MessageAlignment::End)
                .content(
                    MessageContent::new().children(attachments).bubble(
                        Bubble::new()
                            .alignment(MessageAlignment::End)
                            .with_variant(BubbleVariant::Muted)
                            .child(
                                TextView::markdown(
                                    SharedString::from(format!("message-body-{id}")),
                                    message.content.clone(),
                                )
                                .selectable(true),
                            ),
                    ),
                )
                .into_any_element()
        }
        Role::Assistant => {
            let events: &[ToolEvent] = transcript
                .tool_events
                .get(&message.id)
                .map_or(&[], Vec::as_slice);
            let tasks: &[Task] = transcript.tasks.get(&message.id).map_or(&[], Vec::as_slice);
            let thinking = view
                .thinking
                .get(&message.id)
                .filter(|_| message.thinking.is_some())
                .map(|state| {
                    let key = format!("thinking-{id}");
                    Collapsible::new()
                        .open(view.expanded.contains(&key))
                        .child(
                            Button::new(SharedString::from(key.clone()))
                                .ghost()
                                .xsmall()
                                .label("Thinking")
                                .on_click(toggle_listener(entity, key, ix)),
                        )
                        .content(TextView::new(state).selectable(true))
                });
            let link_view = entity.clone();
            let body = view.bodies.get(&message.id).map(|state| {
                TextView::new(state)
                    .selectable(true)
                    .stream_fade(message.streaming)
                    .on_link_click(move |href, _, window, cx| match find_file_link(href) {
                        Some(link) => {
                            link_view.update(cx, |view, cx| view.open_file(link, window, cx))
                        }
                        None => open_external_link(href, cx),
                    })
            });
            let mut steps: Vec<&ToolEvent> = events
                .iter()
                .filter(|event| event.task_id.is_none())
                .collect();
            steps.sort_by_key(|event| (event.started_at, event.id));
            let mut subagents: Vec<&Task> = tasks
                .iter()
                .filter(|task| task.parent_task_id.is_none())
                .collect();
            subagents.sort_by_key(|task| (task.started_at, task.id));
            let column = v_flex()
                .gap_2()
                .children(thinking)
                .children(body)
                .children(
                    steps
                        .into_iter()
                        .map(|event| tool_step::render(view, entity, event, false, ix)),
                )
                .children(subagents.into_iter().map(|task| {
                    subagent_card::render(view, entity, task, events, tasks, ix)
                }))
                .when(message.events_truncated, |column| {
                    column.child(
                        Label::new(
                            "Some later steps were dropped to keep this reply within its size limit.",
                        )
                        .text_color(cx.theme().muted_foreground),
                    )
                })
                .when_some(message.error.clone(), |column, error| {
                    // Alert paints its message as a plain string, which UI tests can't
                    // read, so it is also recorded for them.
                    column.child(
                        Alert::error(SharedString::from(format!("message-error-{id}")), error.clone())
                            .test_text(error),
                    )
                });
            Message::new()
                .id(SharedString::from(format!("message-{id}")))
                .alignment(MessageAlignment::Start)
                .content(MessageContent::new().child(column))
                .into_any_element()
        }
    }
}
