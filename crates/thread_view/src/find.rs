use super::*;
use gpui_kit::{
    AnyElement, Focusable as _,
    component::{button::Button, h_flex, input::Input},
};
use runner_client::commands::FindMessages;

pub struct Find {
    pub(super) input: Entity<InputState>,
    _subscription: Subscription,
    hits: Vec<MessageId>,
    index: usize,
    pub(super) pending: Option<MessageId>,
    generation: u64,
}
impl ThreadView {
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in thread"));
            let subscription =
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => this.search_messages(window, cx),
                    InputEvent::PressEnter { shift, .. } => this.move_match(*shift, window, cx),
                    _ => {}
                });
            self.find = Some(Find {
                input,
                _subscription: subscription,
                hits: vec![],
                index: 0,
                pending: None,
                generation: 0,
            });
        }
        if let Some(find) = &self.find {
            find.input.focus_handle(cx).focus(window, cx)
        }
        cx.notify();
    }
    fn search_messages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let query = find.input.read(cx).value().to_string();
        find.generation += 1;
        let generation = find.generation;
        let input = find.input.clone();
        find.hits.clear();
        find.pending = None;
        find.index = 0;
        cx.notify();
        if query.trim().is_empty() {
            return;
        }
        let runner = self.runner.clone();
        let thread_id = self.thread_id;
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(180))
                .await;
            let Ok(Some(task)) = this.update(cx, |view, cx| {
                view.find
                    .as_ref()
                    .filter(|f| f.generation == generation && f.input == input)
                    .map(|_| {
                        runner.update(cx, |r, cx| {
                            r.send(
                                FindMessages {
                                    thread_id,
                                    body: protocol::Search { query },
                                },
                                cx,
                            )
                        })
                    })
            }) else {
                return;
            };
            let result = task.await;
            this.update_in(cx, |view, window, cx| {
                let Some(f) = view
                    .find
                    .as_mut()
                    .filter(|f| f.generation == generation && f.input == input)
                else {
                    return;
                };
                match result {
                    Ok(hits) => {
                        f.hits = hits;
                        f.pending = f.hits.first().copied();
                        view.jump_to_match(window, cx);
                    }
                    Err(error) => {
                        window.push_notification(Notification::error(error.user_message()), cx)
                    }
                }
                cx.notify()
            })
            .ok();
        })
        .detach();
    }
    fn move_match(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = &mut self.find else { return };
        let n = f.hits.len();
        if n == 0 {
            return;
        }
        f.index = if reverse {
            (f.index + n - 1) % n
        } else {
            (f.index + 1) % n
        };
        f.pending = Some(f.hits[f.index]);
        self.jump_to_match(window, cx);
        cx.notify()
    }
    pub(super) fn jump_to_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.find.as_ref().and_then(|f| f.pending) else {
            return;
        };
        if let Some(index) = self.rows.iter().position(|row| *row == RowKey::Message(id)) {
            if let Some(f) = &mut self.find {
                f.pending = None;
            }
            self.scroller
                .update(cx, |s, cx| s.scroll_to_item(index, cx));
        } else if self
            .store(cx)
            .read(cx)
            .transcript(self.thread_id)
            .is_some_and(|t| t.has_more && !t.loading_older)
        {
            self.load_older(window, cx);
        }
    }
    pub(super) fn find_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let f = self.find.as_ref()?;
        Some(
            h_flex()
                .gap_2()
                .child(Input::new(&f.input))
                .child(Label::new(format!(
                    "{} / {}",
                    if f.hits.is_empty() { 0 } else { f.index + 1 },
                    f.hits.len()
                )))
                .child(
                    Button::new("previous-match")
                        .label("Previous")
                        .on_click(cx.listener(|v, _, w, cx| v.move_match(true, w, cx))),
                )
                .child(
                    Button::new("next-match")
                        .label("Next")
                        .on_click(cx.listener(|v, _, w, cx| v.move_match(false, w, cx))),
                )
                .child(
                    Button::new("close-find")
                        .label("Close")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.find = None;
                            cx.notify()
                        })),
                )
                .into_any_element(),
        )
    }
}
