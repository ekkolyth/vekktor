use std::collections::BTreeMap;

use gpui_kit::base::{TestSupportExt as _, TestTextExt as _};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::form::Field;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use protocol::{Secret, SecretId};
use runner_client::ConnectionState;
use runner_client::commands::{AnswerSecretCmd, DeclineSecret};

use crate::{ThreadView, send};

pub(crate) fn render(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    secret: &Secret,
    cx: &App,
) -> AnyElement {
    let id = secret.id;
    let revealed = view.revealed.contains(&id);
    let inputs = view
        .secret_inputs
        .get(&id)
        .map_or(&[][..], |inputs| inputs.fields.as_slice());
    let any_empty = inputs.is_empty()
        || inputs
            .iter()
            .any(|(_, input)| input.read(cx).value().is_empty());
    // Field and Button paint their text as plain strings, which UI tests can't read, so
    // the text is also recorded for them; outside tests `test_text` changes nothing.
    let fields = secret.fields.iter().filter_map(|field| {
        let (_, input) = inputs.iter().find(|(name, _)| *name == field.name)?;
        Some(
            Field::new()
                .label(field.label.clone())
                .child(Input::new(input).id(SharedString::from(format!(
                    "secret-field-{}-{}",
                    id.0, field.name
                ))))
                .test_text(field.label.clone()),
        )
    });
    let host = web_host(secret.url.as_deref());
    let saving = view.saving.contains(&id);
    let offline = view.runner.read(cx).state() != ConnectionState::Connected;

    let reveal_view = entity.clone();
    let save_view = entity.clone();
    let decline_runner = view.runner.clone();
    let footer = h_flex()
        .gap_2()
        .flex_wrap()
        .child(
            Button::new(SharedString::from(format!("secret-save-{}", id.0)))
                .primary()
                .label("Save")
                .disabled(any_empty || saving || offline)
                .on_click(move |_, window, cx| {
                    save_view.update(cx, |view, cx| view.save_secret(id, window, cx))
                }),
        )
        .child(
            Button::new(SharedString::from(format!("secret-decline-{}", id.0)))
                .label("Decline")
                .disabled(saving)
                .on_click(move |_, window, cx| {
                    send(&decline_runner, DeclineSecret::new(id), window, cx)
                }),
        )
        .when(saving, |footer| {
            footer.child(
                div()
                    .id(SharedString::from(format!("secret-waiting-{}", id.0)))
                    .aria_label("Waiting for the runner")
                    .test_support()
                    .child(Spinner::new()),
            )
        })
        .when_some(host.zip(secret.url.clone()), |footer, (host, url)| {
            let label = format!("Open {host}");
            footer.child(
                Button::new(SharedString::from(format!("secret-open-{}", id.0)))
                    .link()
                    .label(label.clone())
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .test_text(label),
            )
        });

    GroupBox::new()
        .id(SharedString::from(format!("secret-{}", id.0)))
        .outline()
        .title(Label::new(secret.label.clone()))
        .child(
            v_flex()
                .gap_3()
                .child(Label::new(secret.reason.clone()))
                .children(fields)
                .child(
                    Button::new(SharedString::from(format!("secret-reveal-{}", id.0)))
                        .ghost()
                        .label(if revealed { "Hide" } else { "Show" })
                        .on_click(move |_, window, cx| {
                            reveal_view.update(cx, |view, cx| view.toggle_reveal(id, window, cx))
                        }),
                )
                .child(Label::new(
                    "The agent's commands can read this from a file on the runner. It never appears in chat.",
                ))
                .when(offline, |card| card.child(Label::new("Runner offline")))
                .when_some(secret.error.clone(), |card, error| {
                    card.child(
                        Alert::error(SharedString::from(format!("secret-error-{}", id.0)), error.clone())
                            .test_text(error),
                    )
                })
                .child(footer),
        )
        .into_any_element()
}

/// The host of an http(s) URL, for the "Open" button.
fn web_host(url: Option<&str>) -> Option<String> {
    let url = url?;
    let rest = ["https://", "http://"].iter().find_map(|scheme| {
        url.get(..scheme.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(scheme))
            .map(|_| &url[scheme.len()..])
    })?;
    let authority = rest.split(['/', '?', '#']).next()?;
    // browsers read `\` as `/`, so the host they open would differ from the label
    if authority
        .chars()
        .any(|c| c == '\\' || c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

impl ThreadView {
    fn save_secret(&mut self, id: SecretId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inputs) = self.secret_inputs.get(&id) else {
            return;
        };
        let values: BTreeMap<String, String> = inputs
            .fields
            .iter()
            .map(|(name, input)| (name.clone(), input.read(cx).value().to_string()))
            .collect();
        let inputs: Vec<_> = inputs
            .fields
            .iter()
            .map(|(_, input)| input.clone())
            .collect();
        let request = self.runner.update(cx, |runner, cx| {
            runner.send(AnswerSecretCmd::new(id, values), cx)
        });
        self.saving.insert(id);
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = request.await {
                // the window may have closed while the command ran
                cx.update(|window, cx| {
                    this.update(cx, |view, cx| {
                        view.saving.remove(&id);
                        cx.notify();
                    })
                    .ok();
                    window.push_notification(Notification::error(error.user_message()), cx);
                })
                .ok();
            }
        })
        .detach();
        for input in inputs {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    fn toggle_reveal(&mut self, id: SecretId, window: &mut Window, cx: &mut Context<Self>) {
        let revealed = if self.revealed.remove(&id) {
            false
        } else {
            self.revealed.insert(id);
            true
        };
        if let Some(inputs) = self.secret_inputs.get(&id) {
            for (_, input) in &inputs.fields {
                input.update(cx, |input, cx| input.set_masked(!revealed, window, cx));
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::web_host;

    #[test]
    fn only_web_urls_with_a_host_get_an_open_button() {
        assert_eq!(
            web_host(Some("https://dashboard.stripe.com/test/apikeys")),
            Some("dashboard.stripe.com".into())
        );
        assert_eq!(
            web_host(Some("http://user@localhost:8080/x")),
            Some("localhost".into())
        );
        assert_eq!(
            web_host(Some("HTTPS://dashboard.stripe.com/apikeys")),
            Some("dashboard.stripe.com".into())
        );
        // a browser opens evil.example here, so no label may name the other host
        assert_eq!(
            web_host(Some("https://evil.example\\@dashboard.stripe.com/apikeys")),
            None
        );
        assert_eq!(
            web_host(Some("https://evil.example @dashboard.stripe.com")),
            None
        );
        assert_eq!(web_host(Some("file:///etc/passwd")), None);
        assert_eq!(web_host(Some("https:///nohost")), None);
        assert_eq!(web_host(None), None);
    }
}
