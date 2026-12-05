use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::h_flex;
use gpui_kit::component::label::Label;
use gpui_kit::{AnyElement, Entity, IntoElement as _, ParentElement as _, Styled as _};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use protocol::{Thread, ThreadAction, Turn};
use runner_client::Runner;
use runner_client::commands::UpdateThreadCmd;

use crate::send;

/// Shown for whichever provider hit its usage limit.
pub(crate) fn render(runner: &Entity<Runner>, thread: &Thread, turn: &Turn) -> AnyElement {
    let thread_id = thread.id;
    let runner = runner.clone();
    let content =
        if let Some(at) = thread.continue_at {
            h_flex()
                .gap_2()
                .flex_wrap()
                .items_center()
                .child(Label::new(format!(
                    "Continues automatically at {}",
                    format_continue_at(at, Timestamp::now(), &TimeZone::system())
                )))
                .child(Button::new("cancel-continue").label("Cancel").on_click(
                    move |_, window, cx| {
                        send(
                            &runner,
                            UpdateThreadCmd::new(thread_id, ThreadAction::CancelContinue),
                            window,
                            cx,
                        )
                    },
                ))
                .into_any_element()
        } else if turn.usage_resets_at.is_some() {
            // Button paints its label as a plain string, which UI tests can't read, so it is
            // also recorded for them; outside tests `test_text` changes nothing.
            Button::new("continue-on-reset")
                .primary()
                .label("Continue on reset")
                .on_click(move |_, window, cx| {
                    send(
                        &runner,
                        UpdateThreadCmd::new(thread_id, ThreadAction::ContinueOnReset),
                        window,
                        cx,
                    )
                })
                .test_text("Continue on reset")
                .into_any_element()
        } else {
            Label::new("Waiting for the usage limit to reset.").into_any_element()
        };
    GroupBox::new()
        .id("usage-limit")
        .outline()
        .child(content)
        .into_any_element()
}

/// A weekly limit can reset on another day, where a bare time would mislead.
fn format_continue_at(at: Timestamp, now: Timestamp, zone: &TimeZone) -> String {
    let at = at.to_zoned_datetime(zone.clone());
    if at.date() == now.to_zoned_datetime(zone.clone()).date() {
        at.strftime("%-I:%M %p").to_string()
    } else {
        at.strftime("%a %-I:%M %p").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_continue_at_same_day_and_other_day() {
        let now: Timestamp = "2026-12-05T08:00:00Z".parse().unwrap();
        let later_today: Timestamp = "2026-12-05T15:05:00Z".parse().unwrap();
        let next_week: Timestamp = "2026-12-12T09:30:00Z".parse().unwrap();
        assert_eq!(
            format_continue_at(later_today, now, &TimeZone::UTC),
            "3:05 PM"
        );
        assert_eq!(
            format_continue_at(next_week, now, &TimeZone::UTC),
            "Sat 9:30 AM"
        );
    }
}
