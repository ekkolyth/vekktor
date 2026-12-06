use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div,
};
use protocol::{QueuedMessage, QueuedMessageId, ThreadId};
use runner_client::commands::{RemoveQueued, SendQueuedNow, UpdateQueuedCmd};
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
    input: Entity<InputState>,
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
        let subscriptions = vec![cx.subscribe_in(
            &store,
            window,
            move |this, _, event: &StoreEvent, _, cx| {
                if matches!(event, StoreEvent::ThreadUpdated(thread) if *thread == this.thread_id) {
                    cx.notify();
                }
            },
        )];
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

    fn start_editing(&mut self, row: &QueuedMessage, window: &mut Window, cx: &mut Context<Self>) {
        let content = row.content.clone();
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx);
            state.set_value(content, window, cx);
            state
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let (id, model) = (row.id, row.model.clone());
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let content = input.read(cx).value().trim().to_string();
                    this.editing = None;
                    send(
                        &this.runner,
                        UpdateQueuedCmd::new(id, content, model.clone()),
                        window,
                        cx,
                    );
                    cx.notify();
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

    fn render_row(&self, row: &QueuedMessage, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id;
        let key = id.0.to_string();
        let runner = self.runner.clone();
        let editing = self
            .editing
            .as_ref()
            .filter(|editing| editing.id == id)
            .map(|editing| editing.input.clone());
        let content: AnyElement = match editing {
            Some(input) => Input::new(&input)
                .id(SharedString::from(format!("queue-edit-input-{key}")))
                .into_any_element(),
            None => Label::new(row.content.clone())
                .truncate()
                .into_any_element(),
        };
        let edit_row = row.clone();
        h_flex()
            .id(SharedString::from(format!("queue-row-{key}")))
            .gap_2()
            .items_center()
            // the input has no escape event of its own
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape"
                    && this
                        .editing
                        .as_ref()
                        .is_some_and(|editing| editing.id == id)
                {
                    this.editing = None;
                    cx.notify();
                }
            }))
            .child(div().flex_1().min_w_0().child(content))
            .child(
                Button::new(SharedString::from(format!("queue-send-now-{key}")))
                    .ghost()
                    .xsmall()
                    .label("Send now")
                    .on_click({
                        let runner = runner.clone();
                        move |_, window, cx| send(&runner, SendQueuedNow::new(id), window, cx)
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("queue-edit-{key}")))
                    .ghost()
                    .xsmall()
                    .label("Edit")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_editing(&edit_row, window, cx)
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("queue-remove-{key}")))
                    .ghost()
                    .xsmall()
                    .label("Remove")
                    .on_click(move |_, window, cx| {
                        send(&runner, RemoveQueued::new(id), window, cx)
                    }),
            )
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
        let rows: Vec<AnyElement> = queued.iter().map(|row| self.render_row(row, cx)).collect();
        v_flex().gap_1().children(rows)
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

    /// Two queued messages on one thread; the second asked to be sent next.
    fn open_queue(cx: &mut TestAppContext) -> (Harness<QueuePanel>, Vec<QueuedMessage>) {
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
        let harness = open_view(
            cx,
            snapshot,
            |daemon| {
                for row in &rows {
                    let id = row.id.0;
                    daemon.respond(&format!("POST /api/queued/{id}/send-now"), 204, json!(null));
                    daemon.respond(&format!("PATCH /api/queued/{id}"), 204, json!(null));
                    daemon.respond(&format!("DELETE /api/queued/{id}"), 204, json!(null));
                }
            },
            |runner, window, cx| QueuePanel::new(runner, thread, window, cx),
        );
        (harness, rows)
    }

    #[gpui_kit::test]
    fn queued_messages_can_be_sent_now_edited_and_removed(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx);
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
            window.click(format!("queue-edit-{}", first.id.0), cx);
            window.render_frame(cx);
            assert_eq!(
                window
                    .find(format!("queue-edit-input-{}", first.id.0))
                    .value(),
                Some(first.content.as_str())
            );
            window.input(" more", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let requests = harness.daemon.requests();
        assert!(
            requests
                .iter()
                .any(|r| r.0 == format!("POST /api/queued/{}/send-now", first.id.0))
        );
        let (_, _, body) = requests
            .iter()
            .find(|r| r.0 == format!("PATCH /api/queued/{}", first.id.0))
            .expect("the edit was saved");
        let body: protocol::UpdateQueued = serde_json::from_slice(body).unwrap();
        assert_eq!(body.content, format!("{} more", first.content));
        assert_eq!(body.model, first.model);

        cx.update_window(harness.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("queue-edit-{}", second.id.0), cx);
            window.input(" later", cx);
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find(format!("queue-edit-input-{}", second.id.0))
                    .is_none()
            );
            assert!(painted(window).contains(&second.content));
            window.click(format!("queue-remove-{}", second.id.0), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let requests = harness.daemon.requests();
        assert!(
            !requests
                .iter()
                .any(|r| r.0 == format!("PATCH /api/queued/{}", second.id.0)),
            "escape saves nothing"
        );
        assert!(
            requests
                .iter()
                .any(|r| r.0 == format!("DELETE /api/queued/{}", second.id.0))
        );
    }

    #[gpui_kit::test]
    fn renders_in_light_and_dark(cx: &mut TestAppContext) {
        let (harness, rows) = open_queue(cx);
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
