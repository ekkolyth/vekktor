use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::v_flex;
use gpui_kit::{AnyElement, Entity, IntoElement as _, ParentElement as _, Styled as _};
use runner_client::{ConnectionState, Runner};

// Alert paints its title and message as plain strings, which UI tests can't read, so
// each string is also recorded for them; outside tests `test_text` changes nothing.
pub fn render(state: &ConnectionState, runner: Entity<Runner>) -> Option<AnyElement> {
    match state {
        ConnectionState::Connecting | ConnectionState::Connected => None,
        ConnectionState::Reconnecting { .. } => {
            let message = "Reconnecting…";
            Some(
                Alert::warning("connection", message)
                    .test_text(message)
                    .into_any_element(),
            )
        }
        ConnectionState::Offline(reason) => {
            let title = "Runner offline";
            Some(
                Alert::error("connection", reason.clone())
                    .title(title)
                    .test_text(title)
                    .test_text(reason.clone())
                    .into_any_element(),
            )
        }
        // Kit's Alert has no action slot, so the retry button sits under it.
        ConnectionState::Incompatible { daemon } => {
            let message = runner_client::incompatible_message(*daemon);
            Some(
                v_flex()
                    .gap_2()
                    .items_start()
                    .child(Alert::error("connection", message.clone()).test_text(message))
                    .child(Button::new("connection-retry").label("Try again").on_click(
                        move |_, _, cx| runner.update(cx, |runner, cx| runner.connect(cx)),
                    ))
                    .into_any_element(),
            )
        }
    }
}
