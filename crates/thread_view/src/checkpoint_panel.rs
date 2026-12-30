use crate::ThreadView;
use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    notification::Notification,
};
use gpui_kit::{
    AnyElement, InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use protocol::{CommandId, Message, Rewind, TurnId};
use runner_client::commands::{ReadDiff, RewindCmd};

pub fn controls(
    view: &ThreadView,
    message: &Message,
    turn: Option<TurnId>,
    checkout: bool,
) -> AnyElement {
    let thread_id = view.thread_id;
    let id = message.id;
    let mut bar = h_flex().gap_1().flex_wrap();
    if checkout {
        for (scope, label) in [
            ("turn", "Turn diff"),
            ("working", "Uncommitted"),
            ("branch", "Branch"),
        ] {
            if scope == "turn" && turn.is_none() {
                continue;
            }
            let runner = view.runner.clone();
            bar = bar.child(
                Button::new(SharedString::from(format!("{scope}-{}", id.0)))
                    .ghost()
                    .label(label)
                    .on_click(move |_, window, cx| {
                        let task = runner.update(cx, |r, cx| {
                            r.send(
                                ReadDiff {
                                    thread_id,
                                    scope,
                                    turn_id: if scope == "turn" { turn } else { None },
                                },
                                cx,
                            )
                        });
                        window
                            .spawn(cx, async move |cx| {
                                let result = task.await;
                                cx.update(|window, cx| match result {
                                    Ok(diff) => {
                                        let title = if diff.truncated {
                                            format!("{label} (truncated)")
                                        } else {
                                            label.to_string()
                                        };
                                        let text = SharedString::from(if diff.patch.is_empty() {
                                            "No changes".to_owned()
                                        } else {
                                            diff.patch
                                        });
                                        window.open_dialog(cx, move |d, _, _| {
                                            d.title(title.clone()).width(px(860.)).child(
                                                div()
                                                    .id("checkout-patch")
                                                    .max_h(px(510.))
                                                    .overflow_scroll()
                                                    .font_family("monospace")
                                                    .child(text.clone()),
                                            )
                                        });
                                    }
                                    Err(error) => window.push_notification(
                                        Notification::error(error.user_message()),
                                        cx,
                                    ),
                                })
                                .ok();
                            })
                            .detach();
                    }),
            );
        }
    }
    if let Some((composer, _)) = &view.composer {
        let composer = composer.clone();
        let runner = view.runner.clone();
        let prompt = message.content.clone();
        bar=bar.child(Button::new(SharedString::from(format!("edit-{}",id.0))).ghost().label("Edit from here").on_click(move|_,window,cx|{
            let runner=runner.clone();
            let composer=composer.clone();
            let prompt=prompt.clone();
            window.open_dialog(cx,move|dialog,_,_|{
                let mut buttons=h_flex().gap_2();
                for (restore_files,label) in [(false,"Conversation only"),(true,"Conversation and files")]{
                    if restore_files&&!checkout{continue;}
                    let runner=runner.clone();
                    let composer=composer.clone();
                    let prompt=prompt.clone();
                    buttons=buttons.child(Button::new(label).label(label).on_click(move|_,window,cx|{
                        if !composer.read(cx).can_restore_prompt(cx){
                            window.push_notification(Notification::error("Clear your draft before rewinding."),cx);
                            return;
                        }
                        window.close_dialog(cx);
                        let task=runner.update(cx,|r,cx|r.send(RewindCmd{thread_id,body:Rewind{command_id:CommandId::new(),message_id:id,restore_files}},cx));
                        let composer=composer.clone();
                        let prompt=prompt.clone();
                        window.spawn(cx,async move|cx|{
                            let result=task.await;
                            cx.update(|window,cx|match result{
                                Ok(_)=>composer.update(cx,|c,cx|c.restore_prompt(prompt,window,cx)),
                                Err(error)=>window.push_notification(Notification::error(error.user_message()),cx)
                            }).ok();
                        }).detach();
                    }));
                }
                dialog.title("Rewind this thread?").child("This removes this message and all later replies. Only the prompt text returns to the composer. Restoring files also undoes changes since this turn began.").child(buttons)
            });
        }));
    }
    bar.into_any_element()
}
