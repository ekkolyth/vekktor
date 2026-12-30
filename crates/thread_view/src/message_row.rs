use composer::provider_logo::provider_logo;
use gpui_kit::base::text::TextViewState;
use gpui_kit::base::{TestSupportExt as _, TestTextExt as _};
use gpui_kit::component::bubble::{Bubble, BubbleVariant};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::label::Label;
use gpui_kit::component::message::{Message, MessageAlignment, MessageContent};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, img,
    prelude::FluentBuilder as _, px,
};
use protocol::attachments::is_image;
use protocol::skill_mention::match_mentions;
use protocol::{Attachment, MessageId, Role, Task, ToolEvent};

use crate::activity::{
    failed_turn_label, finished_activity_line, finished_summary, is_waiting_on_first_token,
};
use crate::file_link::{find_file_link, open_external_link};
use crate::question_rows::{self, RowKey};
use crate::{ThreadView, subagent_card, toggle_listener, tool_step, usage_limit_card};

/// A user message's text, a piece at a time: plain text and the `$skill` mentions between.
#[derive(Debug, PartialEq, Eq)]
enum Piece<'a> {
    Text(&'a str),
    Chip(&'a str),
}

/// The message's lines, each split at the mentions of the skills in `names`.
fn user_lines<'a>(content: &'a str, names: &[&str]) -> Vec<Vec<Piece<'a>>> {
    let mentions = match_mentions(content, names);
    let mut offset = 0;
    content
        .split('\n')
        .map(|line| {
            let end = offset + line.len();
            let mut cursor = offset;
            let mut pieces = Vec::new();
            for mention in mentions
                .iter()
                .filter(|mention| mention.start >= offset && mention.end <= end)
            {
                if mention.start > cursor {
                    pieces.push(Piece::Text(&content[cursor..mention.start]));
                }
                pieces.push(Piece::Chip(&content[mention.start + 1..mention.end]));
                cursor = mention.end;
            }
            if cursor < end {
                pieces.push(Piece::Text(&content[cursor..end]));
            }
            offset = end + 1;
            pieces
        })
        .collect()
}

pub(crate) fn user_text(id: impl std::fmt::Display, content: &str, names: &[&str]) -> AnyElement {
    v_flex()
        .children(
            user_lines(content, names)
                .into_iter()
                .enumerate()
                .map(|(line, pieces)| {
                    let label_id =
                        |piece: usize| SharedString::from(format!("message-{id}-{line}-{piece}"));
                    match pieces.as_slice() {
                        [] => div().h_5().into_any_element(),
                        [Piece::Text(text)] => Label::new(*text).id(label_id(0)).into_any_element(),
                        _ => h_flex()
                            .flex_wrap()
                            .items_center()
                            .children(pieces.into_iter().enumerate().map(|(piece, content)| {
                                match content {
                                    Piece::Text(text) => {
                                        Label::new(text).id(label_id(piece)).into_any_element()
                                    }
                                    // Tag paints its text as a plain string, which UI tests
                                    // can't read, so it is also recorded for them.
                                    Piece::Chip(name) => Tag::secondary()
                                        .small()
                                        .child(name.to_string())
                                        .test_text(name.to_string())
                                        .into_any_element(),
                                }
                            }))
                            .into_any_element(),
                    }
                }),
        )
        .into_any_element()
}

fn attachment(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    attachment: &Attachment,
    cx: &App,
) -> AnyElement {
    let id = attachment.id;
    let name = attachment.name.clone();
    let target = entity.clone();
    match view.preview(id).filter(|_| is_image(&attachment.mime)) {
        Some(image) => div()
            .id(SharedString::from(format!("attachment-image-{}", id.0)))
            .test_support()
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                target.update(cx, |view, cx| view.open_image(id, &name, window, cx))
            })
            .child(img(image).max_h(px(160.)).rounded(cx.theme().radius))
            .into_any_element(),
        None => div()
            .id(SharedString::from(format!("attachment-{}", id.0)))
            .test_support()
            .cursor_pointer()
            .max_w(px(240.))
            .truncate()
            .on_click(move |_, window, cx| {
                target.update(cx, |view, cx| view.save_attachment(id, &name, window, cx))
            })
            .child(
                Tag::secondary()
                    .child(attachment.name.clone())
                    .test_text(attachment.name.clone()),
            )
            .into_any_element(),
    }
}

/// What the activity element of one reply or subagent shows.
pub(crate) struct Activity<'a> {
    /// The key of the finished summary's disclosure in `ThreadView::expanded`.
    pub key: String,
    pub steps: Vec<&'a ToolEvent>,
    /// The reasoning disclosure's key suffix is the message id; `None` for a subagent.
    pub reasoning: Option<Reasoning>,
    pub live: bool,
    pub failed: Option<&'static str>,
}

pub(crate) struct Reasoning {
    pub key: String,
    pub text: Option<Entity<TextViewState>>,
}

fn reasoning_disclosure(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    reasoning: &Reasoning,
    live: bool,
    ix: usize,
) -> AnyElement {
    let open = live || view.expanded.contains(&reasoning.key);
    let content = match &reasoning.text {
        Some(state) => TextView::new(state)
            .selectable(true)
            .image_source(view.image_source())
            .into_any_element(),
        None => div().into_any_element(),
    };
    Collapsible::new()
        .open(open)
        .child(
            Button::new(SharedString::from(reasoning.key.clone()))
                .ghost()
                .xsmall()
                .label("Reasoning")
                .on_click(toggle_listener(entity, reasoning.key.clone(), ix))
                .test_text("Reasoning"),
        )
        .content(content)
        .into_any_element()
}

/// The reasoning disclosure with no steps, one live line while steps run, and a collapsed
/// summary of the steps once the work has ended.
pub(crate) fn activity(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    activity: Activity,
    ix: usize,
    cx: &App,
) -> Option<AnyElement> {
    let reasoning = activity
        .reasoning
        .as_ref()
        .map(|reasoning| reasoning_disclosure(view, entity, reasoning, activity.live, ix));
    if activity.steps.is_empty() {
        return reasoning;
    }
    if activity.live {
        return crate::activity::latest_activity_event(&activity.steps)
            .map(|event| tool_step::live_line(event, cx));
    }
    let line = finished_activity_line(
        Some(finished_summary(&activity.steps).0),
        activity.steps.len(),
        activity.failed,
    );
    let open = view.expanded.contains(&activity.key);
    Some(
        Collapsible::new()
            .open(open)
            .child(
                Button::new(SharedString::from(activity.key.clone()))
                    .ghost()
                    .xsmall()
                    .label(line.clone())
                    .on_click(toggle_listener(entity, activity.key.clone(), ix))
                    .test_text(line),
            )
            .content(
                v_flex().gap_2().children(reasoning).children(
                    activity
                        .steps
                        .iter()
                        .map(|event| tool_step::render(view, entity, event, true, ix, cx)),
                ),
            )
            .into_any_element(),
    )
}

pub(crate) fn render(entity: &Entity<ThreadView>, ix: usize, cx: &App) -> AnyElement {
    match entity.read(cx).rows.get(ix) {
        Some(RowKey::Message(id)) => message(entity, ix, *id, cx),
        Some(key) => question_rows::render(entity, *key, cx),
        None => div().into_any_element(),
    }
}

fn message(entity: &Entity<ThreadView>, ix: usize, message_id: MessageId, cx: &App) -> AnyElement {
    let view = entity.read(cx);
    let store = view.store(cx);
    let store = store.read(cx);
    let Some(transcript) = store.transcript(view.thread_id) else {
        return div().into_any_element();
    };
    let Some(message) = transcript
        .messages
        .binary_search_by_key(&message_id, |message| message.id)
        .ok()
        .map(|found| &transcript.messages[found])
    else {
        return div().into_any_element();
    };
    let thread = store.thread(view.thread_id);
    let id = message.id.0;
    match message.role {
        Role::User if message.hidden => Label::new(
            message
                .content
                .strip_prefix(protocol::BACKGROUND_NOTICE)
                .unwrap_or_default()
                .to_owned(),
        )
        .text_color(cx.theme().muted_foreground)
        .into_any_element(),
        Role::User => {
            let skills = thread
                .and_then(|thread| store.provider(thread.provider))
                .map(|status| status.skills.as_slice())
                .unwrap_or_default();
            let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
            let attachments = transcript
                .attachments
                .get(&message.id)
                .filter(|attachments| !attachments.is_empty())
                .map(|attachments| {
                    h_flex().flex_wrap().gap_2().children(
                        attachments
                            .iter()
                            .map(|item| attachment(view, entity, item, cx)),
                    )
                });
            Message::new()
                .id(SharedString::from(format!("message-{id}")))
                .alignment(MessageAlignment::End)
                .content(
                    MessageContent::new()
                        .children(attachments)
                        .child(crate::checkpoint_panel::controls(
                            view,
                            message,
                            store.prompt_turn(message.id),
                            thread.is_some_and(|t| t.worktree_id.is_some()),
                        ))
                        .bubble(
                            Bubble::new()
                                .alignment(MessageAlignment::End)
                                .with_variant(BubbleVariant::Muted)
                                .child(user_text(id, &message.content, &names)),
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
            let link_view = entity.clone();
            let body = view.bodies.get(&message.id).map(|state| {
                TextView::new(state)
                    .selectable(true)
                    .image_source(view.image_source())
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
            let waiting = is_waiting_on_first_token(message, steps.len());
            let thinking = view
                .thinking
                .get(&message.id)
                .filter(|_| message.thinking.is_some())
                .cloned();
            let turn = message.turn_id.and_then(|turn| store.turn(turn));
            let activity = activity(
                view,
                entity,
                Activity {
                    key: format!("activity-{id}"),
                    steps,
                    reasoning: (thinking.is_some() || waiting).then(|| Reasoning {
                        key: format!("reasoning-{id}"),
                        text: thinking,
                    }),
                    live: message.streaming,
                    failed: turn.and_then(|turn| failed_turn_label(turn.status)),
                },
                ix,
                cx,
            );
            let usage_limit = thread.zip(turn).and_then(|(thread, turn)| {
                (turn.usage_limited && turn.assistant_message_id == Some(message.id))
                    .then(|| usage_limit_card::render(&view.runner, thread, turn))
            });
            use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
            let copy = message.content.clone();
            let fork_runner = view.runner.clone();
            let message_id = message.id;
            let can_fork = !message.streaming && message.error.is_none();
            let share = format!(
                "{}\n\n{}",
                thread.map_or("Vekktor", |t| t.title.as_str()),
                copy
            );
            let links = events
                .iter()
                .filter(|event| event.name.to_lowercase().contains("web"))
                .flat_map(|event| event.preview.iter().chain(event.output.iter()))
                .flat_map(|text| crate::link_preview::collect_links(text))
                .filter(|url| !copy.contains(url))
                .collect::<std::collections::BTreeSet<_>>();
            let column = v_flex()
                .id(SharedString::from(format!("reply-{id}")))
                .test_support()
                .gap_2()
                .children(activity)
                .when(message.events_truncated, |column| {
                    column.child(
                        Label::new(
                            "Some later steps were dropped to keep this reply within its size limit.",
                        )
                        .text_color(cx.theme().muted_foreground),
                    )
                })
                .children(body)
                .children(
                    (!message.streaming)
                        .then(|| crate::link_preview::cards(view, &message.content, cx))
                        .into_iter()
                        .flatten(),
                )
                .children(subagents.into_iter().map(|task| {
                    subagent_card::render(view, entity, task, events, tasks, ix, cx)
                }))
                .when_some(message.error.clone(), |column, error| {
                    column.child(Label::new(error).text_color(cx.theme().danger))
                })
                .children(turn.and_then(usage_label).map(|text|Label::new(text).text_color(cx.theme().muted_foreground)))
                .children(usage_limit)
                .context_menu(move |menu,_,_|{
                    let copy=copy.clone();
                    let share=share.clone();
                    let runner = fork_runner.clone();
                    let mut menu = menu.item(PopupMenuItem::new("Copy reply").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy.clone()))
                    })).item(PopupMenuItem::new("Share as Markdown…").on_click(move |_, window, cx| {
                        share_reply(share.clone(), window, cx);
                    }));
                    if can_fork {
                        menu = menu.item(PopupMenuItem::new("Fork from this reply").on_click(move |_, window, cx| {
                            runner_client::send(&runner, runner_client::commands::ForkCmd(protocol::Fork {
                                command_id: protocol::CommandId::new(),
                                thread_id: protocol::ThreadId::new(),
                                message_id,
                            }), window, cx);
                        }));
                    }
                    for url in &links {
                        let url=url.clone();
                        menu=menu.item(PopupMenuItem::new(format!("Source · {url}")).on_click(move |_,_,cx|open_external_link(&url,cx)));
                    }
                    menu
                });
            let mut row = Message::new()
                .id(SharedString::from(format!("message-{id}")))
                .alignment(MessageAlignment::Start)
                .content(MessageContent::new().child(column));
            if let Some(thread) = thread {
                row = row.avatar(
                    div()
                        .id(SharedString::from(format!("provider-logo-{id}")))
                        .test_support()
                        .child(provider_logo(thread.provider)),
                );
            }
            row.into_any_element()
        }
    }
}

fn share_reply(text: String, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    use gpui_kit::component::{WindowExt as _, notification::Notification};
    let chosen = cx.prompt_for_new_path(
        &crate::attachment_preview::download_directory(),
        Some("reply.md"),
    );
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            use std::io::Write as _;
            let result = options
                .open(&path)
                .and_then(|mut file| file.write_all(text.as_bytes()));
            cx.update(|window, cx| match result {
                Ok(()) => cx.reveal_path(&path),
                Err(e) => {
                    window.push_notification(Notification::error(e.to_string()), cx);
                }
            })
            .ok();
        })
        .detach();
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_become_chips_and_lines_stay_apart() {
        assert_eq!(
            user_lines(
                "Run $commit please\n# not a heading\n\n$5 and $commit",
                &["commit"]
            ),
            [
                vec![
                    Piece::Text("Run "),
                    Piece::Chip("commit"),
                    Piece::Text(" please")
                ],
                vec![Piece::Text("# not a heading")],
                vec![],
                vec![Piece::Text("$5 and "), Piece::Chip("commit")],
            ]
        );
    }
}

fn usage_label(turn: &protocol::Turn) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(c) = &turn.compaction {
        parts.push(match (c.before, c.after) {
            (Some(a), Some(b)) => format!("Context compacted from {a} to {b} tokens"),
            _ => "Context compacted".to_owned(),
        });
    }
    if let Some(u) = &turn.usage {
        if let Some(used) = u.context_used {
            parts.push(match u.context_limit {
                Some(limit) => format!("Context {used} / {limit}"),
                None => format!("Context {used}"),
            });
        }
        for (name, count) in [
            ("input", u.input),
            ("cached", u.cached),
            ("output", u.output),
            ("reasoning", u.reasoning),
        ] {
            if let Some(n) = count {
                parts.push(format!("{n} {name}"));
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}
