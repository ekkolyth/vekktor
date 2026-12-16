use gpui_kit::{AnyElement, IntoElement as _, Styled as _, img, svg};
use protocol::Provider;

/// The harness mark for `provider`. Claude's keeps its own colour; Codex's takes the
/// surrounding text colour.
pub fn provider_logo(provider: Provider) -> AnyElement {
    match provider {
        Provider::Claude => img("icons/claude.svg")
            .size_4()
            .flex_shrink_0()
            .into_any_element(),
        Provider::Codex => svg()
            .path("icons/codex.svg")
            .size_4()
            .flex_shrink_0()
            .into_any_element(),
    }
}
