use gpui_kit::component::button::Button;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use protocol::{Approval, ApprovalDecision};
use runner_client::{ConnectionState, Runner, commands::AnswerApprovalCmd, send};

pub(crate) fn render(runner: &Entity<Runner>, row: &Approval, cx: &App) -> AnyElement {
    let offline = runner.read(cx).state() != ConnectionState::Connected;
    let id = row.id;
    let login = row
        .tool_use_id
        .strip_prefix("mcp-login/")
        .filter(|name| {
            row.kind == protocol::ApprovalKind::McpElicitation
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .map(str::to_owned);
    let sign_in = login.map(|name| {
        let runner = runner.clone();
        Button::new(SharedString::from(format!("login-{}", id.0)))
            .label("Sign in")
            .disabled(offline)
            .on_click(move |_, window, cx| {
                settings_views::mcp_settings::show(runner.clone(), Some(name.clone()), window, cx);
            })
    });
    let actions = row.choices.iter().copied().map(|decision| {
        let runner = runner.clone();
        let label = match decision {
            ApprovalDecision::Accept => "Allow once",
            ApprovalDecision::AcceptForSession => "Allow for session",
            ApprovalDecision::AcceptAlways => "Always allow in session",
            ApprovalDecision::Decline => "Decline",
            ApprovalDecision::Cancel => "Cancel",
        };
        Button::new(SharedString::from(format!(
            "approval-{}-{decision:?}",
            id.0
        )))
        .label(label)
        .disabled(offline)
        .on_click(move |_, window, cx| {
            send(
                &runner,
                AnswerApprovalCmd::new(id, decision, None),
                window,
                cx,
            );
        })
    });
    GroupBox::new()
        .id(SharedString::from(format!("approval-{}", id.0)))
        .outline()
        .title(Label::new(row.prompt.clone()))
        .child(
            v_flex()
                .gap_2()
                .children(
                    row.subagent
                        .as_ref()
                        .map(|agent| Label::new(format!("Subagent {agent}"))),
                )
                .child(
                    div()
                        .id("approval-details")
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .children(row.details.clone()),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .children(sign_in)
                        .children(actions),
                ),
        )
        .into_any_element()
}
