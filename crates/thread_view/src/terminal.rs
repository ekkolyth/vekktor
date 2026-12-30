use super::*;
use gpui_kit::{
    AnyElement, FocusHandle, KeyDownEvent, SharedString,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
    },
};
use protocol::TerminalAction as Action;
use runner_client::{
    commands::Terminal,
    runner_list::{RunnerList, TerminalPreferences},
};

const HISTORY: usize = 5000;

struct Pane {
    id: u8,
    screen: vt100::Parser,
    pending: VecDeque<Action>,
    error: Option<String>,
    _poll: gpui_kit::Task<()>,
    selection: Option<(usize, usize, String)>,
    links: Vec<String>,
}

impl Pane {
    fn input(&mut self, bytes: &[u8]) {
        if self.error.is_some() || bytes.is_empty() || self.pending.len() >= 128 {
            return;
        }
        self.screen.screen_mut().set_scrollback(0);
        self.selection = None;
        if let Some(Action::Input(previous)) = self.pending.back_mut()
            && previous.len() + bytes.len() <= 4096
        {
            previous.extend(bytes);
        } else {
            self.pending.push_back(Action::Input(bytes.to_vec()));
        }
    }
    fn resize(&mut self, rows: u16, cols: u16) {
        self.selection = None;
        self.screen.screen_mut().set_size(rows, cols);
        if matches!(self.pending.back(), Some(Action::Resize { .. })) {
            self.pending.pop_back();
        }
        self.pending.push_back(Action::Resize { cols, rows });
    }
    fn output(&self) -> String {
        self.selection
            .as_ref()
            .map(|s| s.2.clone())
            .unwrap_or_else(|| self.screen.screen().contents())
    }
    fn select(&mut self, index: usize, extend: bool) {
        let start = if extend {
            self.selection.as_ref().map_or(index, |s| s.0)
        } else {
            index
        };
        let first = index.min(start);
        let last = index.max(start);
        let screen = self.screen.screen();
        let selected = screen
            .rows(0, screen.size().1)
            .skip(first)
            .take(last - first + 1)
            .collect::<Vec<_>>()
            .join("\n");
        self.selection = Some((start, index, selected));
    }
}

fn history(screen: &vt100::Screen) -> Vec<String> {
    let mut view = screen.clone();
    let (rows, cols) = view.size();
    view.set_scrollback(HISTORY);
    let mut lines = Vec::with_capacity(view.scrollback() + rows as usize);
    loop {
        let remaining = view.scrollback();
        let take = if remaining == 0 {
            rows as usize
        } else {
            remaining.min(rows as usize)
        };
        lines.extend(view.rows(0, cols).take(take));
        if remaining == 0 {
            break;
        }
        view.set_scrollback(remaining - take);
    }
    lines
}

#[derive(Default)]
pub(super) struct Layout {
    tab: u8,
    groups: [Group; 4],
    size: Option<(u16, u16)>,
    copy_on_select: bool,
}
#[derive(Default)]
struct Group {
    ids: Vec<u8>,
    vertical: bool,
    active: usize,
}
pub(super) struct Drawer {
    focus: FocusHandle,
    panes: Vec<Pane>,
    active: usize,
    tab: u8,
    vertical: bool,
    height: u16,
    font: u16,
    query: Entity<InputState>,
    paste: Option<(u8, String)>,
    options: bool,
    copy_on_select: bool,
}

impl Drawer {
    fn save_preferences(&self, cx: &mut App) {
        if let Some(list) = RunnerList::available(cx) {
            let prefs = TerminalPreferences {
                height: self.height,
                font: self.font,
                copy_on_select: self.copy_on_select,
            };
            list.update(cx, |list, cx| list.save_terminal_preferences(prefs, cx));
        }
    }

    fn resize(&mut self) {
        let count = self.panes.len().max(1) as u16;
        let rows =
            (self.height / (self.font + 3) / if self.vertical { count } else { 1 }).clamp(4, 120);
        let cols = (92 * 12 / self.font / if self.vertical { 1 } else { count }).clamp(20, 300);
        for pane in &mut self.panes {
            pane.resize(rows, cols);
        }
    }

    fn find(&mut self, cx: &App) {
        let needle = self.query.read(cx).value().to_lowercase();
        if needle.is_empty() {
            return;
        }
        let pane = &mut self.panes[self.active];
        let screen = pane.screen.screen_mut();
        let lines = history(screen);
        let rows = screen.size().0 as usize;
        let end = lines.len() - screen.scrollback() - rows
            + pane.selection.as_ref().map_or(rows, |s| s.0.min(rows));
        let Some(i) = (0..end)
            .rev()
            .chain((end..lines.len()).rev())
            .find(|&i| lines[i].to_lowercase().contains(&needle))
        else {
            pane.selection = None;
            return;
        };
        screen.set_scrollback(lines.len() - i - 1);
        let index = i + rows + screen.scrollback() - lines.len();
        pane.select(index, false);
    }
}

impl ThreadView {
    pub fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal.is_none() {
            self.open_terminal(self.terminal_layout.tab, window, cx);
        } else {
            self.detach_terminal();
        }
        cx.notify();
    }

    fn detach_terminal(&mut self) {
        if let Some(drawer) = self.terminal.take() {
            let layout = &mut self.terminal_layout;
            layout.tab = drawer.tab;
            layout.size = Some((drawer.height, drawer.font));
            layout.copy_on_select = drawer.copy_on_select;
            layout.groups[drawer.tab as usize] = Group {
                ids: drawer.panes.iter().map(|p| p.id).collect(),
                vertical: drawer.vertical,
                active: drawer.active,
            };
        }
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
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find in terminal"));
        self.detach_terminal();
        let group = &self.terminal_layout.groups[tab as usize];
        let panes = if group.ids.is_empty() {
            vec![self.pane(tab, cx)]
        } else {
            group.ids.iter().map(|id| self.pane(*id, cx)).collect()
        };
        let (height, font) = self.terminal_layout.size.unwrap_or((248, 12));
        let prefs = RunnerList::available(cx)
            .and_then(|list| list.read(cx).terminal_preferences())
            .unwrap_or(TerminalPreferences {
                height,
                font,
                copy_on_select: self.terminal_layout.copy_on_select,
            });
        let mut drawer = Drawer {
            tab,
            focus,
            query,
            panes,
            active: group.active,
            vertical: group.vertical,
            height: prefs.height.clamp(144, 576),
            font: prefs.font.clamp(10, 22),
            paste: None,
            options: false,
            copy_on_select: prefs.copy_on_select,
        };
        drawer.resize();
        self.terminal = Some(drawer);
        cx.notify();
    }

    fn pane(&self, tab: u8, cx: &mut Context<Self>) -> Pane {
        let thread_id = self.thread_id;
        let runner = self.runner.clone();
        let poll = cx.spawn(async move |this, cx| {
            let mut offset = 0;
            loop {
                let Ok(Some(task)) = this.update(cx, |v, cx| {
                    let pane = v
                        .terminal
                        .as_mut()?
                        .panes
                        .iter_mut()
                        .find(|p| p.id == tab)?;
                    let action = pane.pending.pop_front().unwrap_or(Action::Read { offset });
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
                    let Some(pane) = v
                        .terminal
                        .as_mut()
                        .and_then(|d| d.panes.iter_mut().find(|p| p.id == tab))
                    else {
                        return false;
                    };
                    match result {
                        Ok(out) => {
                            if !out.bytes.is_empty() {
                                offset = out.offset;
                                pane.screen.process(&out.bytes);
                                let links = crate::link_preview::collect_links(
                                    &pane.screen.screen().contents(),
                                );
                                for link in links.into_iter().filter(|l| l.len() <= 2048) {
                                    if !pane.links.contains(&link) {
                                        if pane.links.len() >= 4 {
                                            pane.links.remove(0);
                                        }
                                        pane.links.push(link);
                                    }
                                }
                                cx.notify();
                            }
                            if !out.exited {
                                return true;
                            }
                            pane.error = Some("Shell exited".into());
                        }
                        Err(e) => pane.error = Some(e.user_message()),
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
        Pane {
            id: tab,
            screen: vt100::Parser::new(16, 92, HISTORY),
            pending: VecDeque::from([Action::Open]),
            error: None,
            _poll: poll,
            selection: None,
            links: vec![],
        }
    }

    fn split(&mut self, vertical: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.terminal else { return };
        let Some(id) = (0..4)
            .map(|n| d.tab + n * 4)
            .find(|id| !d.panes.iter().any(|p| p.id == *id))
        else {
            return;
        };
        let pane = self.pane(id, cx);
        let d = self.terminal.as_mut().unwrap();
        d.vertical = vertical;
        d.active = d.panes.len();
        d.panes.push(pane);
        d.resize();
        d.focus.focus(window, cx);
        cx.notify();
    }

    fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.terminal else { return };
        let tab = d.panes.remove(d.active).id;
        d.active = d.active.saturating_sub(1);
        d.paste = None;
        if d.panes.is_empty() {
            self.detach_terminal();
        } else {
            d.resize();
        }
        runner_client::send(
            &self.runner,
            Terminal {
                thread_id: self.thread_id,
                tab,
                action: Action::Close,
            },
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn drawer(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let d = self.terminal.as_ref()?;
        let mut bar = h_flex().gap_1().flex_wrap();
        for tab in 0..4 {
            let button = Button::new(SharedString::from(format!("terminal-{tab}")))
                .xsmall()
                .label(format!("Shell {}", tab + 1));
            bar = bar.child(
                if d.tab == tab { button } else { button.ghost() }
                    .on_click(cx.listener(move |v, _, w, cx| v.open_terminal(tab, w, cx))),
            );
        }
        for (vertical, label) in [(false, "Split right"), (true, "Split down")] {
            if d.panes.len() < 4 {
                bar = bar.child(
                    Button::new(label)
                        .ghost()
                        .xsmall()
                        .label(label)
                        .on_click(cx.listener(move |v, _, w, cx| v.split(vertical, w, cx))),
                );
            }
        }
        let active = &d.panes[d.active];
        let controls = |id: &'static str| Button::new(id).ghost().xsmall().label(id);
        bar = bar
            .child(controls("Copy").on_click(cx.listener(|v, _, _, cx| {
                if let Some(d) = &v.terminal {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                        d.panes[d.active].output(),
                    ));
                }
            })))
            .child(controls("Paste").on_click(cx.listener(|v, _, _, cx| {
                let Some(d) = &mut v.terminal else { return };
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    if text.len() > 65536 || text.is_empty() {
                        return;
                    }
                    d.paste = Some((d.panes[d.active].id, text));
                    cx.notify();
                }
            })))
            .child(controls("Tools").on_click(cx.listener(|v, _, _, cx| {
                if let Some(d) = &mut v.terminal {
                    d.options = !d.options;
                    cx.notify();
                }
            })))
            .child(controls("Hide").on_click(cx.listener(|v, _, w, cx| v.toggle_terminal(w, cx))))
            .child(controls("Close").on_click(cx.listener(|v, _, w, cx| v.close_pane(w, cx))));
        let mut root = v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_1()
            .child(bar.flex_shrink_0());
        if d.options {
            let mut tools = h_flex()
                .flex_wrap()
                .gap_1()
                .child(div().w(px(150.)).child(Input::new(&d.query).small()))
                .child(controls("Find").on_click(cx.listener(|v, _, _, cx| {
                    if let Some(d) = &mut v.terminal {
                        d.find(cx);
                        cx.notify();
                    }
                })))
                .child(controls("Select all").on_click(cx.listener(|v, _, _, cx| {
                    let Some(d) = &mut v.terminal else { return };
                    let pane = &mut d.panes[d.active];
                    pane.selection =
                        Some((0, usize::MAX, history(pane.screen.screen()).join("\n")));
                    cx.notify();
                })))
                .child(
                    controls("Add selection to chat").on_click(cx.listener(|v, _, w, cx| {
                        let Some(d) = &v.terminal else { return };
                        if let Some((composer, _)) = &v.composer
                            && let Some((_, _, text)) = &d.panes[d.active].selection
                        {
                            composer.update(cx, |c, cx| c.append_terminal_selection(text, w, cx));
                        }
                    })),
                );
            for (label, amount) in [("Page up", 1), ("Page down", -1), ("Latest", 0)] {
                tools = tools.child(controls(label).on_click(cx.listener(move |v, _, _, cx| {
                    let Some(d) = &mut v.terminal else { return };
                    let screen = d.panes[d.active].screen.screen_mut();
                    let target = if amount == 0 {
                        0
                    } else {
                        screen
                            .scrollback()
                            .saturating_add_signed(amount * screen.size().0 as isize)
                    };
                    screen.set_scrollback(target);
                    d.panes[d.active].selection = None;
                    cx.notify();
                })));
            }
            for (label, font_delta, height_delta) in [
                ("A−", -1, 0),
                ("A+", 1, 0),
                ("Shorter", 0, -48),
                ("Taller", 0, 48),
            ] {
                tools = tools.child(controls(label).on_click(cx.listener(move |v, _, _, cx| {
                    let Some(d) = &mut v.terminal else { return };
                    d.font = d.font.saturating_add_signed(font_delta).clamp(10, 22);
                    d.height = d.height.saturating_add_signed(height_delta).clamp(144, 576);
                    d.resize();
                    d.save_preferences(cx);
                    cx.notify();
                })));
            }
            tools = tools.child(
                controls(if d.copy_on_select {
                    "Copy on select · On"
                } else {
                    "Copy on select · Off"
                })
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(d) = &mut v.terminal {
                        d.copy_on_select = !d.copy_on_select;
                        d.save_preferences(cx);
                        cx.notify();
                    }
                })),
            );
            root = root.child(tools);
        }
        if let Some((_, text)) = &d.paste {
            root = root.child(
                h_flex()
                    .gap_1()
                    .child(Label::new(format!(
                        "Paste {} bytes into shell?",
                        text.len()
                    )))
                    .child(
                        controls("Confirm paste").on_click(cx.listener(|v, _, w, cx| {
                            let Some(d) = &mut v.terminal else { return };
                            if let Some((id, text)) = d.paste.take()
                                && d.panes[d.active].id == id
                            {
                                d.panes[d.active].input(text.as_bytes());
                                d.focus.focus(w, cx);
                            }
                            cx.notify();
                        })),
                    )
                    .child(controls("Cancel").on_click(cx.listener(|v, _, _, cx| {
                        if let Some(d) = &mut v.terminal {
                            d.paste = None;
                            cx.notify();
                        }
                    }))),
            );
        }
        if !active.links.is_empty() {
            let mut links = h_flex().gap_1().flex_wrap();
            for (n, link) in active.links.iter().enumerate() {
                let url = link.clone();
                links = links.child(
                    Button::new(SharedString::from(format!("terminal-link-{n}")))
                        .xsmall()
                        .ghost()
                        .label(url.clone())
                        .on_click(move |_, _, cx| crate::file_link::open_external_link(&url, cx)),
                );
            }
            links = links.child(controls("Stop").on_click(cx.listener(|v, _, _, cx| {
                if let Some(d) = &mut v.terminal {
                    let p = &mut d.panes[d.active];
                    p.input(&[3]);
                    p.links.clear();
                    cx.notify();
                }
            })));
            root = root.child(links);
        }
        let mut panes = if d.vertical { v_flex() } else { h_flex() };
        for (index, pane) in d.panes.iter().enumerate() {
            let screen = pane.screen.screen();
            let mut lines = v_flex()
                .id(SharedString::from(format!("shell-screen-{}", pane.id)))
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_scroll()
                .border_1()
                .border_color(if index == d.active {
                    cx.theme().primary
                } else {
                    cx.theme().border
                })
                .font_family("monospace")
                .text_size(px(d.font as f32))
                .line_height(px((d.font + 3) as f32));
            if let Some(error) = &pane.error {
                lines = lines.child(Label::new(error.clone())).child(
                    Button::new(SharedString::from(format!("retry-{}", pane.id)))
                        .label("Reconnect")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let Some(id) = v
                                .terminal
                                .as_ref()
                                .and_then(|d| d.panes.get(index))
                                .map(|p| p.id)
                            else {
                                return;
                            };
                            let pane = v.pane(id, cx);
                            let d = v.terminal.as_mut().unwrap();
                            d.panes[index] = pane;
                            d.resize();
                            d.focus.focus(w, cx);
                            cx.notify();
                        })),
                );
            }
            for (row, line) in screen.rows(0, screen.size().1).enumerate() {
                let selected = pane.selection.as_ref().is_some_and(|(start, end, _)| {
                    (*start.min(end)..=*start.max(end)).contains(&row)
                });
                lines = lines.child(
                    div()
                        .id(SharedString::from(format!("shell-{}-{row}", pane.id)))
                        .flex_shrink_0()
                        .h(px((d.font + 3) as f32))
                        .whitespace_nowrap()
                        .when(selected, |el| el.bg(cx.theme().accent))
                        .child(line)
                        .on_click(cx.listener(move |v, event: &ClickEvent, w, cx| {
                            let Some(d) = &mut v.terminal else { return };
                            let Some(pane) = d.panes.get_mut(index) else {
                                return;
                            };
                            d.active = index;
                            d.paste = None;
                            pane.select(row, event.modifiers().shift);
                            if d.copy_on_select {
                                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                    pane.output(),
                                ));
                            }
                            d.focus.focus(w, cx);
                            cx.notify();
                        })),
                );
            }
            panes = panes.child(lines);
        }
        Some(
            root.child(
                panes
                    .id("terminal-panes")
                    .items_stretch()
                    .w_full()
                    .h(px(d.height as f32))
                    .track_focus(&d.focus)
                    .on_key_down(cx.listener(|v, event: &KeyDownEvent, _, cx| {
                        let Some(d) = v.terminal.as_mut() else { return };
                        let pane = &mut d.panes[d.active];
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
                                pane.input(&[s.as_bytes()[0] & 31]);
                                cx.stop_propagation();
                                return;
                            }
                            _ => key.key_char.as_deref().unwrap_or_default(),
                        };
                        if !bytes.is_empty() {
                            pane.input(bytes.as_bytes());
                            cx.stop_propagation();
                            cx.notify();
                        }
                    })),
            )
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[test]
    fn history_keeps_partial_pages_in_order_and_does_not_move_the_view() {
        let mut parser = vt100::Parser::new(3, 20, 5);
        parser.process(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\nh\r\ni");
        parser.screen_mut().set_scrollback(2);
        assert_eq!(
            history(parser.screen()),
            ["b", "c", "d", "e", "f", "g", "h", "i"]
        );
        assert_eq!(parser.screen().scrollback(), 2);
    }

    #[gpui_kit::test]
    fn terminal_splits_are_bounded_and_reattach_to_the_same_tabs(cx: &mut TestAppContext) {
        let fixture = crate::tests::open_thread(cx);
        cx.update_window(fixture.window, |_, w, cx| {
            fixture.view.update(cx, |v, cx| {
                v.toggle_terminal(w, cx);
                for _ in 0..5 {
                    v.split(false, w, cx);
                }
                let d = v.terminal.as_mut().unwrap();
                assert_eq!(d.panes.len(), 4);
                assert_eq!(d.panes[0].screen.screen().size(), (16, 23));
                d.panes[3].screen.process(b"one\r\ntwo\r\nthree");
                d.panes[3].select(0, false);
                d.panes[3].select(1, true);
                assert_eq!(d.panes[3].output(), "one\ntwo");
                d.query
                    .update(cx, |input, cx| input.set_value("three", w, cx));
                d.find(cx);
                assert_eq!(d.panes[3].output(), "three");
                v.open_terminal(1, w, cx);
                assert_eq!(v.terminal.as_ref().unwrap().panes[0].id, 1);
                v.open_terminal(0, w, cx);
                v.toggle_terminal(w, cx);
                assert!(v.terminal.is_none());
                v.toggle_terminal(w, cx);
                let d = v.terminal.as_ref().unwrap();
                assert_eq!(d.active, 3);
                assert_eq!(
                    d.panes.iter().map(|p| p.id).collect::<Vec<_>>(),
                    [0, 4, 8, 12]
                );
                v.toggle_terminal(w, cx);
            });
        })
        .unwrap();
    }
}
