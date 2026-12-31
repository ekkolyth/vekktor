use gpui_kit::assets::IconName;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::attachment::{
    Attachment, AttachmentContent, AttachmentGroup, AttachmentStatus, AttachmentTitle,
};
use gpui_kit::component::bubble::{Bubble, BubbleContent, BubbleVariant};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Position, RopeExt as _, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::message::MessageAlignment;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, rems,
};
use protocol::{QueuedMessage, QueuedMessageId, ThreadId, TurnStatus};
use runner_client::commands::{
    CancelEditQueued, RemoveQueued, SendQueuedNow, StartEditQueued, SteerQueued, UpdateQueuedCmd,
};
use runner_client::{Runner, StoreEvent, send};

/// The messages waiting for the running turn, above the composer.
pub struct QueuePanel {
    runner: Entity<Runner>,
    thread_id: ThreadId,
    editing: Option<Editing>,
    _subscriptions: Vec<Subscription>,
}

struct Editing {
    id: QueuedMessageId,
    input: Entity<TextareaState>,
    _subscription: Subscription,
}

impl QueuePanel {
    pub fn new(
        runner: Entity<Runner>,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<QueuePanel>,
    ) -> QueuePanel {
        let store = runner.read(cx).store();
        let subscriptions =
            vec![cx.subscribe_in(
            &store,
            window,
            move |this, _, event: &StoreEvent, _, cx| {
                if matches!(event, StoreEvent::ThreadUpdated(thread) if *thread == this.thread_id) {
                    cx.notify();
                }
            },
        ), cx.on_release(|this, cx| {
            // the editor closes with the panel, so its hold would otherwise last until it expires
            if let Some(editing) = this.editing.take() {
                this.runner
                    .update(cx, |runner, cx| {
                        runner.send(CancelEditQueued::new(editing.id), cx)
                    })
                    .detach();
            }
        })];
        QueuePanel {
            runner,
            thread_id,
            editing: None,
            _subscriptions: subscriptions,
        }
    }

    fn queued(&self, cx: &Context<Self>) -> Vec<QueuedMessage> {
        self.runner
            .read(cx)
            .store()
            .read(cx)
            .queued_for(self.thread_id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Only a running turn can take a message into itself.
    fn can_steer(&self, cx: &Context<Self>) -> bool {
        let store = self.runner.read(cx).store();
        let store = store.read(cx);
        store.thread(self.thread_id).is_some()
            && store.latest_turn(self.thread_id).is_some_and(|turn| {
                matches!(turn.status, TurnStatus::Pending | TurnStatus::Running)
            })
    }

    fn start_editing(&mut self, row: &QueuedMessage, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .editing
            .as_ref()
            .is_some_and(|editing| editing.id == row.id)
        {
            return;
        }
        self.cancel_editing(window, cx);
        send(&self.runner, StartEditQueued::new(row.id), window, cx);
        let content = row.content.clone();
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true);
            state.set_value(content, window, cx);
            let last_line = state.text().lines_len().saturating_sub(1) as u32;
            state.set_cursor_position(Position::new(last_line, u32::MAX), window, cx);
            state
        });
        let (id, model) = (row.id, (row.model.clone(), row.model_options.clone()));
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = event {
                    let content = input.read(cx).value().trim().to_string();
                    this.save(id, content, model.clone(), window, cx);
                }
            },
        );
        self.editing = Some(Editing {
            id,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Closes the open editor and releases its message's hold.
    fn cancel_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editing) = self.editing.take() {
            send(&self.runner, CancelEditQueued::new(editing.id), window, cx);
            cx.notify();
        }
    }

    /// The editor stays open until the daemon accepts the text, so a refusal keeps the draft.
    fn save(
        &mut self,
        id: QueuedMessageId,
        content: String,
        model: (String, protocol::ModelOptions),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = self.runner.update(cx, |runner, cx| {
            let mut command = UpdateQueuedCmd::new(id, content, model.0);
            command.body.model_options = model.1;
            runner.send(command, cx)
        });
        cx.spawn_in(window, async move |this, cx| match request.await {
            Ok(_) => {
                this.update(cx, |this, cx| {
                    if this
                        .editing
                        .as_ref()
                        .is_some_and(|editing| editing.id == id)
                    {
                        this.editing = None;
                        cx.notify();
                    }
                })
                .ok();
            }
            Err(error) => {
                cx.update(|window, cx| {
                    window.push_notification(Notification::error(error.user_message()), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn render_row(
        &self,
        row: &QueuedMessage,
        can_steer: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = row.id;
        let key = id.0.to_string();
        let runner = self.runner.clone();
        let editing = self
            .editing
            .as_ref()
            .filter(|editing| editing.id == id)
            .map(|editing| editing.input.clone());
        let is_editing = editing.is_some();
        let content: AnyElement = match editing {
            Some(input) => div()
                .id(SharedString::from(format!("queue-edit-input-{key}")))
                .w_full()
                .child(Textarea::new(&input))
                .into_any_element(),
            None => v_flex()
                .text_color(cx.theme().muted_foreground)
                .children(row.content.split('\n').map(|line| match line {
                    "" => div().h_5().into_any_element(),
                    line => Label::new(line.to_string()).into_any_element(),
                }))
                .into_any_element(),
        };
        let bubble = Bubble::new()
            .with_variant(BubbleVariant::Outline)
            .alignment(MessageAlignment::End)
            .content(BubbleContent::new().border_dashed())
            .child(content);
        let attachments = self
            .runner
            .read(cx)
            .store()
            .read(cx)
            .attachments_for_queued(id)
            .into_iter()
            .map(|attachment| {
                Attachment::new()
                    .id(SharedString::from(format!(
                        "queue-attachment-{}",
                        attachment.id.0
                    )))
                    .status(AttachmentStatus::Complete)
                    .content(
                        AttachmentContent::new()
                            .title(AttachmentTitle::new(attachment.name.clone())),
                    )
                    // the title paints as a plain string, which UI tests can't read
                    .test_text(attachment.name.clone())
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let edit_row = row.clone();
        let actions = row.turn_id.is_none().then(|| {
            let store = self.runner.read(cx).store();
            let store = store.read(cx);
            let skills = store
                .thread(self.thread_id)
                .and_then(|thread| store.provider(thread.provider))
                .map_or(&[][..], |s| s.skills.as_slice());
            let steer = (can_steer
                && !is_editing
                && !protocol::skill_mention::requires_new_turn(&row.content, skills))
            .then(|| {
                Button::new(SharedString::from(format!("queue-steer-{key}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::CornerDownRight)
                    .tooltip("Steer")
                    .on_click({
                        let runner = runner.clone();
                        move |_, window, cx| send(&runner, SteerQueued::new(id), window, cx)
                    })
            });
            let send_now = (!is_editing).then(|| {
                Button::new(SharedString::from(format!("queue-send-now-{key}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Send)
                    .tooltip("Send now")
                    .on_click({
                        let runner = runner.clone();
                        move |_, window, cx| send(&runner, SendQueuedNow::new(id), window, cx)
                    })
            });
            h_flex()
                .gap_1()
                .children(steer)
                .children(send_now)
                .child(
                    Button::new(SharedString::from(format!("queue-edit-{key}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Pencil)
                        .tooltip("Edit")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_editing(&edit_row, window, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("queue-remove-{key}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Trash)
                        .tooltip("Remove")
                        .on_click(move |_, window, cx| {
                            send(&runner, RemoveQueued::new(id), window, cx)
                        }),
                )
        });
        v_flex()
            .id(SharedString::from(format!("queue-row-{key}")))
            .gap_1()
            .items_end()
            // the input has no escape event of its own
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && this
                        .editing
                        .as_ref()
                        .is_some_and(|editing| editing.id == id)
                {
                    this.cancel_editing(window, cx);
                }
            }))
            .child(bubble)
            .when(!attachments.is_empty(), |column| {
                column.child(
                    AttachmentGroup::new(SharedString::from(format!("queue-attachments-{key}")))
                        .children(attachments),
                )
            })
            .children(actions)
            .into_any_element()
    }
}

impl Render for QueuePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let queued = self.queued(cx);
        if let Some(editing) = &self.editing
            && !queued.iter().any(|row| row.id == editing.id)
        {
            // the message was sent or removed while it was being edited
            self.editing = None;
        }
        let can_steer = self.can_steer(cx);
        let rows: Vec<AnyElement> = queued
            .iter()
            .map(|row| self.render_row(row, can_steer, cx))
            .collect();
        v_flex()
            .id("queue-panel")
            .gap_2()
            .max_h(rems(16.))
            .overflow_y_scroll()
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Harness, open_view, painted};
    use gpui_kit::TestAppContext;
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use runner_client::test_support::sample_value;
    use serde_json::json;

    /// Two queued messages on one thread; the second asked to be sent next. `edit` changes the
    /// snapshot (given the ids of the first and second row) before the panel opens.
    fn open_queue(
        cx: &mut TestAppContext,
        edit: impl FnOnce(&mut serde_json::Value, &QueuedMessageId, &QueuedMessageId),
    ) -> (Harness<QueuePanel>, Vec<QueuedMessage>) {
        let mut first = sample_value("change-queued-message.json")["row"]["row"].clone();
        let thread: ThreadId = serde_json::from_value(first["thread_id"].clone()).unwrap();
        let mut second = first.clone();
        second["id"] = json!(QueuedMessageId::new().0.to_string());
        second["content"] = json!("Then ship it.");
        second["send_now_requested"] = json!(true);
        second["created_at"] = json!("2026-12-04T10:03:00Z");
        first["id"] = json!(QueuedMessageId::new().0.to_string());
        let rows: Vec<QueuedMessage> = [&first, &second]
            .iter()
            .map(|row| serde_json::from_value((*row).clone()).unwrap())
            .collect();
        let mut snapshot = sample_value("snapshot.json");
        snapshot["queued_messages"] = json!([first, second]);
        snapshot["queued_attachments"] = json!([]);
        edit(&mut snapshot, &rows[0].id, &rows[1].id);
        let harness = open_view(
            cx,
            snapshot,
            |daemon| {
                for row in &rows {
                    let id = row.id.0;
                    for route in [
                        format!("POST /api/queued/{id}/send-now"),
                        format!("POST /api/queued/{id}/steer"),
                        format!("POST /api/queued/{id}/edit"),
                        format!("POST /api/queued/{id}/edit/cancel"),
                        format!("PATCH /api/queued/{id}"),
                        format!("DELETE /api/queued/{id}"),
                    ] {
                        daemon.respond(&route, 204, json!(null));
                    }
                }
            },
            |runner, window, cx| QueuePanel::new(runner, thread, window, cx),
        );
        (harness, rows)
    }

    fn unchanged(_: &mut serde_json::Value, _: &QueuedMessageId, _: &QueuedMessageId) {}

    /// The id of the edit field's own element; `Textarea` takes none of ours.
    fn edit_field(harness: &Harness<QueuePanel>, cx: &mut TestAppContext) -> gpui_kit::ElementId {
        harness.view.read_with(cx, |panel, _| {
            let editing = panel.editing.as_ref().expect("a row is being edited");
            ("input", editing.input.entity_id()).into()
        })
    }

    fn requested(harness: &Harness<QueuePanel>, route: String) -> bool {
        harness.daemon.requests().iter().any(|r| r.0 == route)
    }

    #[gpui_kit::test]
    fn queued_rows_show_their_attachments(cx: &mut TestAppContext) {
        let (harness, _) = open_queue(cx, |snapshot, first, _| {
            let mut notes = sample_value("snapshot.json")["queued_attachments"][0].clone();
            notes["queued_message_id"] = json!(first.0.to_string());
            notes["name"] = json!("notes.md");
            snapshot["queued_attachments"] = json!([notes]);
        });
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                painted(window).iter().filter(|t| *t == "notes.md").count(),
                1,
                "{:?}",
                painted(window)
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn steer_shows_for_both_providers_while_running(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, unchanged);
        let first = rows[0].id.0;
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("queue-steer-{first}"), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(requested(
            &harness,
            format!("POST /api/queued/{first}/steer")
        ));

        let (harness, rows) = open_queue(cx, |snapshot, _, _| {
            snapshot["turns"][0]["status"] = json!("completed");
        });
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(format!("queue-steer-{}", rows[0].id.0))
                    .is_none()
            );
        })
        .unwrap();

        let (harness, rows) = open_queue(cx, |snapshot, _, _| {
            snapshot["threads"][0]["provider"] = json!("codex");
        });
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(format!("queue-steer-{}", rows[0].id.0))
                    .is_some()
            );
            assert!(
                window
                    .try_find(format!("queue-send-now-{}", rows[0].id.0))
                    .is_some()
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_steered_message_shows_no_actions(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, |snapshot, _, _| {
            snapshot["queued_messages"][0]["turn_id"] =
                json!(protocol::TurnId::new().0.to_string());
        });
        let first = &rows[0];
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            for action in ["send-now", "edit", "remove", "steer"] {
                assert!(
                    window
                        .try_find(format!("queue-{action}-{}", first.id.0))
                        .is_none(),
                    "{action}"
                );
            }
            assert!(painted(window).contains(&first.content));
            assert!(
                window
                    .try_find(format!("queue-edit-{}", rows[1].id.0))
                    .is_some()
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn edit_holds_saves_on_enter_and_cancels_on_escape(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, unchanged);
        let (first, second) = (&rows[0], &rows[1]);
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("queue-edit-{}", first.id.0), cx);
            window.render_frame(cx);
        })
        .unwrap();
        let field = edit_field(&harness, cx);
        cx.update_window(harness.window, |_, window, cx| {
            assert_eq!(
                window.find(field.clone()).value(),
                Some(first.content.as_str())
            );
            window.input(" more", cx);
            window.press("shift-enter", cx);
            window.input("x", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(requested(
            &harness,
            format!("POST /api/queued/{}/edit", first.id.0)
        ));
        let requests = harness.daemon.requests();
        let (_, _, body) = requests
            .iter()
            .find(|r| r.0 == format!("PATCH /api/queued/{}", first.id.0))
            .expect("the edit was saved");
        let body: protocol::UpdateQueued = serde_json::from_slice(body).unwrap();
        assert_eq!(body.content, format!("{} more\nx", first.content));
        assert_eq!(body.model, first.model);
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find(format!("queue-edit-input-{}", first.id.0))
                    .is_none(),
                "a saved edit closes"
            );
            window.click(format!("queue-edit-{}", second.id.0), cx);
            window.click(format!("queue-edit-{}", first.id.0), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let order: Vec<String> = harness
            .daemon
            .requests()
            .into_iter()
            .map(|r| r.0)
            .filter(|route| route.contains("/edit"))
            .collect();
        let (first_id, second_id) = (first.id.0, second.id.0);
        assert_eq!(
            order,
            [
                format!("POST /api/queued/{first_id}/edit"),
                format!("POST /api/queued/{second_id}/edit"),
                format!("POST /api/queued/{second_id}/edit/cancel"),
                format!("POST /api/queued/{first_id}/edit"),
            ]
        );
        cx.update_window(harness.window, |_, window, cx| {
            window.input(" later", cx);
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find(format!("queue-edit-input-{}", first.id.0))
                    .is_none()
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert!(requested(
            &harness,
            format!("POST /api/queued/{first_id}/edit/cancel")
        ));
        let patches = harness
            .daemon
            .requests()
            .iter()
            .filter(|r| r.0 == format!("PATCH /api/queued/{first_id}"))
            .count();
        assert_eq!(patches, 1, "escape saves nothing");
    }

    #[gpui_kit::test]
    fn send_now_and_steer_hide_on_the_row_being_edited(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, unchanged);
        let (first, second) = (rows[0].id.0, rows[1].id.0);
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("queue-edit-{first}"), cx);
            window.render_frame(cx);
            for action in ["send-now", "steer"] {
                assert!(
                    window.try_find(format!("queue-{action}-{first}")).is_none(),
                    "{action} stays hidden while the editor is open"
                );
            }
            assert!(window.try_find(format!("queue-edit-{first}")).is_some());
            assert!(window.try_find(format!("queue-remove-{first}")).is_some());
            for action in ["send-now", "steer"] {
                assert!(
                    window
                        .try_find(format!("queue-{action}-{second}"))
                        .is_some(),
                    "{action} on another row stays"
                );
            }
            window.press("escape", cx);
            window.render_frame(cx);
            for action in ["send-now", "steer"] {
                assert!(
                    window.try_find(format!("queue-{action}-{first}")).is_some(),
                    "{action} returns when the editor closes"
                );
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn dropping_the_panel_releases_an_open_edit_hold(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, unchanged);
        let first = rows[0].id.0;
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("queue-edit-{first}"), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let route = format!("POST /api/queued/{first}/edit/cancel");
        assert!(!requested(&harness, route.clone()));
        let Harness {
            window,
            view,
            daemon,
            ..
        } = harness;
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        drop(view);
        // entities are released when effects flush
        cx.update(|_| {});
        cx.run_until_parked();
        assert!(daemon.requests().iter().any(|r| r.0 == route));
    }

    #[gpui_kit::test]
    fn a_failed_save_keeps_the_draft_open(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, unchanged);
        let first = &rows[0];
        harness.daemon.respond_once(
            &format!("PATCH /api/queued/{}", first.id.0),
            400,
            sample_value("command-error.json"),
        );
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("queue-edit-{}", first.id.0), cx);
            window.render_frame(cx);
        })
        .unwrap();
        let field = edit_field(&harness, cx);
        cx.update_window(harness.window, |_, window, cx| {
            window.input(" more", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find(field.clone()).value(),
                Some(format!("{} more", first.content).as_str())
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn send_now_rows_come_first_and_remove_works(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, unchanged);
        let (first, second) = (&rows[0], &rows[1]);
        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            let text = painted(window);
            let at = |content: &str| text.iter().position(|t| t == content).unwrap();
            assert!(
                at(&second.content) < at(&first.content),
                "the send-now row comes first: {text:?}"
            );
            window.click(format!("queue-send-now-{}", first.id.0), cx);
            window.click(format!("queue-remove-{}", second.id.0), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(requested(
            &harness,
            format!("POST /api/queued/{}/send-now", first.id.0)
        ));
        assert!(requested(
            &harness,
            format!("DELETE /api/queued/{}", second.id.0)
        ));
    }

    #[gpui_kit::test]
    fn renders_in_light_and_dark(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx, unchanged);
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update_window(harness.window, |_, window, cx| {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
                assert!(painted(window).contains(&rows[0].content));
            })
            .unwrap();
        }
    }
}
