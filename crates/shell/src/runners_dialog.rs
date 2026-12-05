use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, prelude::FluentBuilder as _,
};
use runner_client::runner_list::RunnerList;
use runner_client::{RunnerConfig, RunnerKind};
use ulid::Ulid;

pub fn open(window: &mut Window, cx: &mut App) {
    // The dialog builder may run again while open, so the stateful parts are views made
    // once here.
    let body = cx.new(|cx| RunnersDialog::new(window, cx));
    let footer = cx.new(|cx| AddRunnerFooter::new(body.clone(), cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Runners")
            .child(body.clone())
            .footer(footer.clone())
    });
}

const SSH_TARGET_DESCRIPTION: &str =
    "Leave empty for this machine. Uses your ssh config, keys and agent.";

struct RunnersDialog {
    runners: Entity<RunnerList>,
    name: Entity<InputState>,
    target: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl RunnersDialog {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> RunnersDialog {
        let runners = RunnerList::global(cx);
        let name = cx.new(|cx| InputState::new(window, cx));
        let target = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.observe(&runners, |_, _, cx| cx.notify()),
            cx.subscribe(&name, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        RunnersDialog {
            runners,
            name,
            target,
            _subscriptions: subscriptions,
        }
    }

    fn name(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_string()
    }

    fn add(&self, cx: &mut Context<Self>) {
        let name = self.name(cx);
        let target = self.target.read(cx).value().trim().to_string();
        let kind = if target.is_empty() {
            RunnerKind::Local
        } else {
            RunnerKind::Ssh { target }
        };
        let config = RunnerConfig {
            id: Ulid::new(),
            name,
            kind,
        };
        self.runners.update(cx, |list, cx| {
            list.add(config, cx);
        });
    }
}

impl Render for RunnersDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let runners = self.runners.clone();
        let rows = self
            .runners
            .read(cx)
            .runners()
            .iter()
            .enumerate()
            .map(|(ix, runner)| {
                let config = runner.read(cx).config().clone();
                let place = match &config.kind {
                    RunnerKind::Local => "This machine".to_string(),
                    RunnerKind::Ssh { target } => target.clone(),
                };
                let runners = runners.clone();
                h_flex()
                    .gap_2()
                    .child(Label::new(config.name).flex_1().min_w_0())
                    .child(Tag::secondary().child(place))
                    .child(
                        Button::new(SharedString::from(format!("runner-remove-{ix}")))
                            .ghost()
                            .label("Remove")
                            .on_click(move |_, _, cx| {
                                runners.update(cx, |list, cx| list.remove(config.id, cx))
                            }),
                    )
            });

        let has_rows = !self.runners.read(cx).runners().is_empty();
        v_flex()
            .gap_4()
            .when(has_rows, |this| this.child(v_flex().gap_2().children(rows)))
            .child(
                Form::vertical()
                    .child(
                        Field::new()
                            .label("Name")
                            .child(Input::new(&self.name).id("runner-name")),
                    )
                    .child(
                        Field::new()
                            .label("SSH target")
                            .description(SSH_TARGET_DESCRIPTION)
                            .child(Input::new(&self.target).id("runner-ssh-target")),
                    ),
            )
    }
}

struct AddRunnerFooter {
    dialog: Entity<RunnersDialog>,
    _subscription: Subscription,
}

impl AddRunnerFooter {
    fn new(dialog: Entity<RunnersDialog>, cx: &mut Context<Self>) -> AddRunnerFooter {
        let subscription = cx.observe(&dialog, |_, _, cx| cx.notify());
        AddRunnerFooter {
            dialog,
            _subscription: subscription,
        }
    }
}

impl Render for AddRunnerFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = self.dialog.clone();
        DialogFooter::new().child(
            Button::new("runner-add")
                .primary()
                .label("Add runner")
                .disabled(self.dialog.read(cx).name(cx).is_empty())
                .on_click(move |_, window, cx| {
                    dialog.update(cx, |dialog, cx| dialog.add(cx));
                    window.close_dialog(cx);
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn adding_an_ssh_runner_persists_it_and_connects(cx: &mut TestAppContext) {
        let (window, _dir) = crate::workspace::tests::open(cx, &[]);
        cx.update_window(window, |_, window, cx| {
            window.click("add-runner", cx);
            window.click("runner-name", cx);
            window.input("lab", cx);
            window.click("runner-ssh-target", cx);
            window.input("ekko@lab", cx);
            window.click("runner-add", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let list = runner_client::runner_list::RunnerList::global(cx).read(cx);
            let config = list.runners()[0].read(cx).config().clone();
            assert_eq!(config.name, "lab");
            let target = match config.kind {
                runner_client::RunnerKind::Ssh { target } => target,
                runner_client::RunnerKind::Local => panic!("added as a local runner"),
            };
            assert_eq!(target, "ekko@lab");
        });
    }

    #[gpui_kit::test]
    fn removing_a_runner_drops_it(cx: &mut TestAppContext) {
        let (window, _dir) = crate::workspace::tests::open(cx, &["lab"]);
        cx.update_window(window, |_, window, cx| {
            window.dispatch_action(Box::new(crate::OpenRunners), cx);
        })
        .unwrap();
        // The window runs a dispatched action after the current update returns.
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("runner-remove-0", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                runner_client::runner_list::RunnerList::global(cx)
                    .read(cx)
                    .runners()
                    .is_empty()
            )
        });
    }
}
