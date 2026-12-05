use gpui_kit::assets::IconName;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Entity, IntoElement as _, ParentElement as _, SharedString, Styled as _,
    prelude::FluentBuilder as _,
};
use protocol::{ToolEvent, ToolStatus};

use crate::{ThreadView, toggle_listener};

/// `tracking_ended`: the step belongs to a subagent that finished, so a step still marked
/// running will never complete.
pub(crate) fn render(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    event: &ToolEvent,
    tracking_ended: bool,
    ix: usize,
) -> AnyElement {
    let key = format!("tool-{}", event.id.0);
    let running = event.status == ToolStatus::Running;
    let title = match event.preview.as_deref() {
        Some(preview) if event.name == "commandExecution" && !preview.trim().is_empty() => {
            preview.to_string()
        }
        _ => event.name.clone(),
    };
    let title = if running && tracking_ended {
        format!("Tracking ended · {title}")
    } else {
        title
    };
    let status_icon = if running {
        Spinner::new().into_any_element()
    } else {
        Icon::new(IconName::Check).into_any_element()
    };
    // Button and Tag paint their text as plain strings, which UI tests can't read, so
    // the text is also recorded for them; outside tests `test_text` changes nothing.
    let header = h_flex()
        .gap_2()
        .items_center()
        .child(status_icon)
        .child(
            Button::new(SharedString::from(key.clone()))
                .ghost()
                .xsmall()
                .label(title.clone())
                .on_click(toggle_listener(entity, key.clone(), ix))
                .test_text(title),
        )
        .when(event.risk_flagged, |row| {
            row.child(Tag::danger().small().child("Flagged").test_text("Flagged"))
        });
    let content = v_flex()
        .gap_1()
        .when_some(event.output.as_deref(), |content, output| {
            content.child(
                TextView::markdown(
                    SharedString::from(format!("tool-output-{}", event.id.0)),
                    fenced(output),
                )
                .selectable(true),
            )
        })
        .when(event.output_truncated, |content| {
            content.child(Label::new("Output shortened to fit."))
        });
    Collapsible::new()
        .open(view.expanded.contains(&key))
        .child(header)
        .content(content)
        .into_any_element()
}

/// A code fence one backtick longer than the longest backtick run inside, so the output
/// cannot close it.
fn fenced(output: &str) -> String {
    let longest = output.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}\n{output}\n{fence}")
}

#[cfg(test)]
mod tests {
    use super::fenced;

    #[test]
    fn the_fence_outlasts_backticks_in_the_output() {
        assert_eq!(fenced("ok"), "```\nok\n```");
        assert_eq!(fenced("a ```` b"), "`````\na ```` b\n`````");
    }
}
