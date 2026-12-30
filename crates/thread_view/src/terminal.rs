use super::*;
use gpui_kit::{
    AnyElement, FocusHandle, KeyDownEvent,
    component::{button::Button, h_flex},
};
use protocol::TerminalAction as Action;
use runner_client::commands::Terminal;

pub(super) struct Drawer {
    focus: FocusHandle,
    screen: vt100::Parser,
    pending: VecDeque<Action>,
    error: Option<String>,
    _poll: gpui_kit::Task<()>,
    tab: u8,
}

impl ThreadView {
    pub fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal.take().is_none() {
            self.open_terminal(0, window, cx);
        }
        cx.notify();
    }
    fn open_terminal(&mut self, tab: u8, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store(cx);
        if store
            .read(cx)
            .thread(self.thread_id)
            .and_then(|t| t.worktree_id)
            .is_none()
        {
            return;
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let thread_id = self.thread_id;
        let runner = self.runner.clone();
        let poll = cx.spawn(async move |this, cx| {
            let mut offset = 0;
            loop {
                let Ok(Some(task)) = this.update(cx, |v, cx| {
                    let drawer = v.terminal.as_mut()?;
                    let action = drawer
                        .pending
                        .pop_front()
                        .unwrap_or(Action::Read { offset });
                    Some(runner.update(cx, |r, cx| {
                        r.send(
                            Terminal {
                                thread_id,
                                tab,
                                action,
                            },
                            cx,
                        )
                    }))
                }) else {
                    break;
                };
                let result = task.await;
                let Ok(true) = this.update(cx, |v, cx| {
                    let Some(drawer) = v.terminal.as_mut() else {
                        return false;
                    };
                    match result {
                        Ok(out) => {
                            if !out.bytes.is_empty() {
                                offset = out.offset;
                                drawer.screen.process(&out.bytes);
                                cx.notify();
                            }
                            if !out.exited {
                                return true;
                            }
                            drawer.error = Some("Shell exited".into());
                        }
                        Err(e) => drawer.error = Some(e.user_message()),
                    }
                    cx.notify();
                    false
                }) else {
                    break;
                };
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(75))
                    .await;
            }
        });
        self.terminal = Some(Drawer {
            tab,
            focus,
            screen: vt100::Parser::new(16, 92, 5000),
            pending: VecDeque::from([Action::Open]),
            error: None,
            _poll: poll,
        });
        cx.notify();
    }

    pub(super) fn drawer(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let d = self.terminal.as_ref()?;
        let tab = d.tab;
        let mut bar = h_flex().gap_1();
        for n in 0..4u8 {
            bar = bar.child(
                Button::new(gpui_kit::SharedString::from(format!("terminal-{n}")))
                    .label(format!("Shell {}", n + 1))
                    .on_click(cx.listener(move |v, _, w, cx| v.open_terminal(n, w, cx))),
            );
        }
        let text = d.screen.screen().contents();
        let copy = text.clone();
        bar = bar
            .child(
                Button::new("copy-shell")
                    .label("Copy")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy.clone()))
                    }),
            )
            .child(
                Button::new("hide-shell")
                    .label("Hide")
                    .on_click(cx.listener(|v, _, w, cx| v.toggle_terminal(w, cx))),
            )
            .child(
                Button::new("close-shell")
                    .label("Close")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.terminal = None;
                        let thread_id = v.thread_id;
                        v.runner
                            .update(cx, |r, cx| {
                                r.send(
                                    Terminal {
                                        thread_id,
                                        tab,
                                        action: Action::Close,
                                    },
                                    cx,
                                )
                            })
                            .detach();
                        cx.notify();
                    })),
            );
        let focus = d.focus.clone();
        Some(
            v_flex()
                .gap_1()
                .child(bar)
                .children(d.error.clone().map(Label::new))
                .child(
                    div()
                        .id("shell-screen")
                        .track_focus(&d.focus)
                        .h(px(248.))
                        .overflow_scroll()
                        .font_family("monospace")
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .child(text)
                        .on_click(move |_, w, cx| focus.focus(w, cx))
                        .on_key_down(cx.listener(|v, event: &KeyDownEvent, _, cx| {
                            let Some(d) = v.terminal.as_mut() else { return };
                            if d.error.is_some() {
                                return;
                            }
                            let key = &event.keystroke;
                            let bytes = match key.key.as_str() {
                                "enter" => "\r",
                                "backspace" => "\x7f",
                                "tab" => "\t",
                                "escape" => "\x1b",
                                "up" => "\x1b[A",
                                "down" => "\x1b[B",
                                "right" => "\x1b[C",
                                "left" => "\x1b[D",
                                "space" => " ",
                                s if key.modifiers.control && s.len() == 1 => {
                                    d.pending
                                        .push_back(Action::Input(vec![s.as_bytes()[0] & 31]));
                                    cx.stop_propagation();
                                    return;
                                }
                                _ => key.key_char.as_deref().unwrap_or_default(),
                            };
                            if !bytes.is_empty() && d.pending.len() < 128 {
                                if let Some(Action::Input(previous)) = d.pending.back_mut()
                                    && previous.len() < 4096
                                {
                                    previous.extend(bytes.as_bytes())
                                } else {
                                    d.pending
                                        .push_back(Action::Input(bytes.as_bytes().to_vec()))
                                }
                                cx.stop_propagation();
                            }
                        })),
                )
                .into_any_element(),
        )
    }
}
