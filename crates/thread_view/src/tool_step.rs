use gpui_kit::assets::IconName;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, IntoElement as _, ParentElement as _, SharedString, Styled as _,
    prelude::FluentBuilder as _,
};
use protocol::{ToolEvent, ToolStatus};

use crate::activity::{StepKind, StepLabel, step_label};
use crate::file_link::FileLink;
use crate::{ThreadView, toggle_listener};

/// The label of a step with a notice when a running step belongs to a subagent that finished,
/// so will never complete.
fn label_of(event: &ToolEvent, tracking_ended: bool) -> StepLabel {
    let mut label = step_label(&event.name, event.preview.as_deref());
    if let Some((server, tool)) = event
        .name
        .strip_prefix("mcp__")
        .and_then(|s| s.split_once("__"))
    {
        label.text = format!("{server} · {tool}");
    }
    if event.status == ToolStatus::Running && tracking_ended {
        label.text = format!("Tracking ended · {}", label.text);
    }
    label
}

/// A step's title by tool kind: commands in the monospace font, files as name and muted
/// directory.
fn title(label: &StepLabel, cx: &App) -> AnyElement {
    let theme = cx.theme();
    match label.kind {
        StepKind::Command => Label::new(label.text.clone())
            .font_family(theme.mono_font_family.clone())
            .into_any_element(),
        StepKind::File => h_flex()
            .gap_1()
            .child(Label::new(label.text.clone()))
            .children(
                label
                    .directory
                    .clone()
                    .map(|directory| Label::new(directory).text_color(theme.muted_foreground)),
            )
            .into_any_element(),
        StepKind::Search | StepKind::Tool => Label::new(label.text.clone()).into_any_element(),
    }
}

/// The line a running reply shows for its latest step.
pub(crate) fn live_line(event: &ToolEvent, cx: &App) -> AnyElement {
    h_flex()
        .gap_2()
        .items_center()
        .child(Spinner::new())
        .child(title(&label_of(event, false), cx))
        .into_any_element()
}

/// `tracking_ended`: the step belongs to a subagent that finished, so a step still marked
/// running will never complete.
pub(crate) fn render(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    event: &ToolEvent,
    tracking_ended: bool,
    ix: usize,
    cx: &App,
) -> AnyElement {
    let key = format!("tool-{}", event.id.0);
    let label = label_of(event, tracking_ended);
    let status_icon = if event.status == ToolStatus::Running {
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
        .when(event.name.starts_with("mcp__"), |row| {
            row.child(Icon::new(IconName::Server).small())
        })
        .child(
            Button::new(SharedString::from(key.clone()))
                .ghost()
                .xsmall()
                .child(title(&label, cx))
                .on_click(toggle_listener(entity, key.clone(), ix))
                .test_text(label.text.clone()),
        );
    let detail = [event.preview.as_deref(), event.progress.as_deref()]
        .into_iter()
        .flatten()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let path_link = label.path.clone().map(|path| {
        let view = entity.clone();
        let line = label.line;
        let path_text = path.clone();
        Button::new(SharedString::from(format!("step-path-{}", event.id.0)))
            .link()
            .label(path.clone())
            .on_click(move |_, window, cx| {
                let link = FileLink {
                    path: path.clone(),
                    line,
                };
                view.update(cx, |view, cx| view.open_file(link, window, cx))
            })
            .test_text(path_text)
    });
    let content = v_flex()
        .gap_1()
        .children(path_link)
        .when(event.risk_flagged, |content| {
            content.child(
                Tag::danger()
                    .small()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(Icon::new(IconName::TriangleAlert).xsmall())
                            .child("Flagged"),
                    )
                    .test_text("Flagged"),
            )
        })
        .when(!detail.is_empty(), |content| {
            content.child(
                Label::new(detail.clone())
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground),
            )
        })
        .when_some(event.exit_code, |content, code| {
            content.child(Label::new(format!("Exit code {code}")))
        })
        .when_some(event.diff.as_ref(), |content, diff| {
            content.child(v_flex().children(diff.lines().map(|line| {
                let color = if line.starts_with('+') {
                    cx.theme().success
                } else if line.starts_with('-') {
                    cx.theme().danger
                } else {
                    cx.theme().muted_foreground
                };
                Label::new(line.to_owned())
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(color)
            })))
        })
        .when_some(
            event
                .output
                .as_deref()
                .filter(|_| event.name != "fileChange" || event.diff.is_none()),
            |content, output| {
                content.child(
                    TextView::markdown(
                        SharedString::from(format!("tool-output-{}", event.id.0)),
                        fenced(output),
                    )
                    .selectable(true),
                )
            },
        )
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
