use gpui_kit::{AnyElement, App, IntoElement, RenderOnce, Styled as _, Svg, Window, img, svg};
use protocol::Provider;

/// The harness mark for `provider`. Claude's keeps its own colour; Codex's takes the
/// surrounding text colour.
pub fn provider_logo(provider: Provider) -> AnyElement {
    match provider {
        Provider::Claude => img("icons/claude.svg")
            .size_4()
            .flex_shrink_0()
            .into_any_element(),
        Provider::Codex => CodexLogo.into_any_element(),
    }
}

/// gpui paints an `svg()` only when the element sets its own text colour, so this reads
/// the inherited one at render time, the way gpui-kit's `Icon` does.
#[derive(IntoElement)]
struct CodexLogo;

impl CodexLogo {
    fn svg(&self, window: &Window) -> Svg {
        svg()
            .path("icons/codex.svg")
            .size_4()
            .flex_shrink_0()
            .text_color(window.text_style().color)
    }
}

impl RenderOnce for CodexLogo {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        self.svg(window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::open_view;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Context, Hsla, Render, TestAppContext, TextStyleRefinement, div, red,
    };
    use runner_client::test_support::sample_value;
    use std::{cell::Cell, rc::Rc};

    /// Builds the logo while the window's text colour is red, as a parent's
    /// `text_color` would, and records the colour the svg itself carries.
    struct Probe(Rc<Cell<Option<Hsla>>>);

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let refinement = TextStyleRefinement {
                color: Some(red()),
                ..Default::default()
            };
            let color = window.with_text_style(Some(refinement), |window| {
                CodexLogo.svg(window).style().text.color
            });
            self.0.set(color);
            div()
        }
    }

    /// gpui skips painting an svg whose own style has no text colour, and the test
    /// platform has no asset source to rasterise one, so this checks the colour the
    /// painter reads.
    #[gpui_kit::test]
    fn the_codex_logo_has_the_inherited_text_colour_to_paint_with(cx: &mut TestAppContext) {
        let seen = Rc::new(Cell::new(None));
        let harness = open_view(cx, sample_value("snapshot.json"), |_| {}, {
            let seen = seen.clone();
            move |_, _, _| Probe(seen)
        });
        cx.update_window(harness.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(seen.get(), Some(red()));
    }
}
