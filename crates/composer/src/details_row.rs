use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::{AnyElement, App, Div, IntoElement as _, ParentElement as _, Styled as _, div};

/// The row of thread details under the composer: `start` on the left, `end` on the right.
pub fn details_row(start: Option<AnyElement>, end: Option<AnyElement>, cx: &App) -> Div {
    h_flex()
        .w_full()
        .flex_wrap()
        .justify_between()
        .gap_3()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(start.unwrap_or_else(|| div().into_any_element()))
        .child(end.unwrap_or_else(|| div().into_any_element()))
}
