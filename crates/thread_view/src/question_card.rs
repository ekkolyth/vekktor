use composer::Answering;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::radio::Radio;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};
use protocol::{AskedQuestion, Question, QuestionAnswer, QuestionId, QuestionOption, TurnStatus};
use runner_client::commands::{AnswerQuestionCmd, ResumeQuestion};
use runner_client::send;

use crate::ThreadView;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct QuestionDraft {
    pub step: usize,
    /// In answer order. Secret values are included: they are sent, never stored.
    pub answers: Vec<QuestionAnswer>,
    /// Multi-select labels picked on the current step.
    pub selected: Vec<String>,
}

/// A multi-select question toggles the label; any other picked option is the answer.
pub(crate) fn choose_option(
    draft: &QuestionDraft,
    questions: &[AskedQuestion],
    label: &str,
) -> QuestionDraft {
    let Some(question) = questions.get(draft.step) else {
        return draft.clone();
    };
    if question.multi_select && !question.is_secret {
        let mut next = draft.clone();
        match next.selected.iter().position(|selected| selected == label) {
            Some(index) => {
                next.selected.remove(index);
            }
            None => next.selected.push(label.to_string()),
        }
        return next;
    }
    answer_step(draft, question, vec![label.to_string()])
}

pub(crate) fn continue_step(draft: &QuestionDraft, questions: &[AskedQuestion]) -> QuestionDraft {
    let Some(question) = questions.get(draft.step) else {
        return draft.clone();
    };
    if draft.selected.is_empty() {
        return draft.clone();
    }
    answer_step(draft, question, draft.selected.clone())
}

pub(crate) fn answer_other(
    draft: &QuestionDraft,
    questions: &[AskedQuestion],
    text: &str,
) -> QuestionDraft {
    let Some(question) = questions.get(draft.step) else {
        return draft.clone();
    };
    answer_step(draft, question, vec![text.to_string()])
}

pub(crate) fn draft_done(draft: &QuestionDraft, questions: &[AskedQuestion]) -> bool {
    draft.step >= questions.len()
}

/// Back to the last step after a failed send; a multi-select keeps its labels picked.
pub(crate) fn restore_failed(sent: &QuestionDraft, questions: &[AskedQuestion]) -> QuestionDraft {
    let last = questions.len().saturating_sub(1);
    let selected = match (questions.get(last), sent.answers.last()) {
        (Some(question), Some(answer)) if question.multi_select => answer.values.clone(),
        _ => Vec::new(),
    };
    QuestionDraft {
        step: last,
        answers: sent.answers.clone(),
        selected,
    }
}

/// Recording a question that already has an answer replaces it, so a restored draft can
/// answer its last step again.
fn answer_step(
    draft: &QuestionDraft,
    question: &AskedQuestion,
    values: Vec<String>,
) -> QuestionDraft {
    let mut answers = draft.answers.clone();
    let answer = QuestionAnswer {
        question_id: question.id.clone(),
        values,
    };
    match answers
        .iter_mut()
        .find(|existing| existing.question_id == question.id)
    {
        Some(existing) => *existing = answer,
        None => answers.push(answer),
    }
    QuestionDraft {
        step: draft.step + 1,
        answers,
        selected: Vec::new(),
    }
}

/// The step on show: the draft sits one past the end while the answers are sent.
fn shown_step(draft: &QuestionDraft, questions: &[AskedQuestion]) -> usize {
    draft.step.min(questions.len().saturating_sub(1))
}

/// An option's label, description and preview. Labels and Tags paint plain strings, which
/// UI tests can't read, so the label is also recorded for them.
fn option_content(
    view: &ThreadView,
    question_id: QuestionId,
    step: usize,
    option: &QuestionOption,
    cx: &App,
) -> Vec<AnyElement> {
    let mut content = Vec::new();
    if !option.description.is_empty() {
        content.push(
            Label::new(option.description.clone())
                .text_color(cx.theme().muted_foreground)
                .into_any_element(),
        );
    }
    if let Some(preview) = &option.preview {
        content.push(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .border_l_1()
                .border_color(cx.theme().border)
                .pl_3()
                .child(
                    TextView::markdown(
                        SharedString::from(format!(
                            "question-preview-{}-{step}-{}",
                            question_id.0, option.label
                        )),
                        preview.clone(),
                    )
                    .image_source(view.image_source()),
                )
                .into_any_element(),
        );
    }
    content
}

pub(crate) fn render(
    view: &ThreadView,
    entity: &Entity<ThreadView>,
    question: &Question,
    cx: &App,
) -> AnyElement {
    let id = question.id;
    let dismiss_runner = view.runner.clone();
    let draft = view
        .question_draft
        .as_ref()
        .filter(|(draft_id, _)| *draft_id == id)
        .map(|(_, draft)| draft.clone())
        .unwrap_or_default();
    let total = question.questions.len();
    let step = shown_step(&draft, &question.questions);
    let Some(current) = question.questions.get(step) else {
        return div().into_any_element();
    };
    let multi = current.multi_select && !current.is_secret;
    let stopped = view
        .store(cx)
        .read(cx)
        .turn(question.turn_id)
        .is_some_and(|turn| !matches!(turn.status, TurnStatus::Pending | TurnStatus::Running));

    let counter = format!("{} / {total}", step + 1);
    let header = h_flex()
        .gap_2()
        .items_center()
        .child(
            Tag::secondary()
                .small()
                .child(current.header.clone())
                .test_text(current.header.clone()),
        )
        .child(Label::new(counter).text_color(cx.theme().muted_foreground))
        .child(
            Button::new("dismiss-question")
                .ghost()
                .small()
                .label("Dismiss")
                .on_click(move |_, w, cx| {
                    runner_client::send(
                        &dismiss_runner,
                        runner_client::commands::DismissQuestion::new(id),
                        w,
                        cx,
                    )
                }),
        )
        .when(stopped, |header| {
            let resume_view = entity.clone();
            header.child(
                Button::new("question-resume")
                    .ghost()
                    .small()
                    .label("Resume")
                    .on_click(move |_, window, cx| {
                        resume_view.update(cx, |view, cx| view.resume_question(id, window, cx))
                    })
                    .test_text("Resume"),
            )
        });

    let options = current.options.iter().enumerate().map(|(index, option)| {
        let option_id =
            SharedString::from(format!("question-option-{}-{}-{index}", id.0, current.id));
        let label = option.label.clone();
        let pick_view = entity.clone();
        let pick = move |window: &mut Window, cx: &mut App| {
            let label = label.clone();
            pick_view.update(cx, |view, cx| view.pick_option(&label, window, cx))
        };
        let content = option_content(view, id, step, option, cx);
        if multi {
            Checkbox::new(option_id)
                .label(option.label.clone())
                .checked(draft.selected.contains(&option.label))
                .on_click(move |_, window, cx| pick(window, cx))
                .children(content)
                .test_text(option.label.clone())
                .into_any_element()
        } else {
            Radio::new(option_id)
                .label(option.label.clone())
                .on_click(move |_, window, cx| pick(window, cx))
                .children(content)
                .test_text(option.label.clone())
                .into_any_element()
        }
    });

    let continue_view = entity.clone();
    GroupBox::new()
        .id(SharedString::from(format!("question-card-{}", id.0)))
        .outline()
        .child(
            v_flex()
                .gap_3()
                .child(header)
                .child(
                    TextView::markdown(
                        SharedString::from(format!("question-text-{}-{step}", id.0)),
                        current.question.clone(),
                    )
                    .selectable(true)
                    .image_source(view.image_source()),
                )
                .child(v_flex().gap_3().children(options))
                .when(multi, |card| {
                    card.child(
                        Button::new("question-continue")
                            .primary()
                            .small()
                            .label("Continue")
                            .disabled(draft.selected.is_empty())
                            .on_click(move |_, window, cx| {
                                continue_view
                                    .update(cx, |view, cx| view.continue_question(window, cx))
                            })
                            .test_text("Continue"),
                    )
                }),
        )
        .into_any_element()
}

impl ThreadView {
    fn open_question(&self, cx: &App) -> Option<Question> {
        self.store(cx)
            .read(cx)
            .open_question(self.thread_id)
            .cloned()
    }

    /// Starts a fresh draft for each open question, and tells the composer whether the
    /// step on show takes a secret.
    pub(crate) fn sync_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let question = self.open_question(cx);
        let open_id = question.as_ref().map(|question| question.id);
        if self.question_draft.as_ref().map(|(id, _)| *id) != open_id {
            self.question_draft = open_id.map(|id| (id, QuestionDraft::default()));
        }
        let answering = question.as_ref().and_then(|question| {
            let (_, draft) = self.question_draft.as_ref()?;
            let step = shown_step(draft, &question.questions);
            Some(Answering {
                secret: question.questions.get(step)?.is_secret,
            })
        });
        if let Some((composer, _)) = &self.composer {
            composer.update(cx, |composer, cx| {
                composer.set_answering(answering, window, cx)
            });
        }
    }

    pub(crate) fn pick_option(&mut self, label: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.advance_question(window, cx, |draft, questions| {
            choose_option(draft, questions, label)
        });
    }

    pub(crate) fn continue_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.advance_question(window, cx, continue_step);
    }

    /// Answers the current step with text typed in the composer.
    pub(crate) fn answer_question_text(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.advance_question(window, cx, |draft, questions| {
            answer_other(draft, questions, text)
        });
    }

    pub(crate) fn resume_question(
        &mut self,
        id: QuestionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        send(&self.runner, ResumeQuestion::new(id), window, cx);
    }

    /// Applies `step` to the draft, and sends the answers once the last question is answered.
    fn advance_question(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        step: impl FnOnce(&QuestionDraft, &[AskedQuestion]) -> QuestionDraft,
    ) {
        let Some(question) = self.open_question(cx) else {
            return;
        };
        let Some((id, draft)) = self
            .question_draft
            .as_mut()
            .filter(|(id, _)| *id == question.id)
        else {
            return;
        };
        let id = *id;
        let was_done = draft_done(draft, &question.questions);
        let next = step(draft, &question.questions);
        *draft = next.clone();
        if !was_done && draft_done(&next, &question.questions) {
            self.send_answers(id, next, question.questions, window, cx);
        }
        self.sync_question(window, cx);
        cx.notify();
    }

    fn send_answers(
        &mut self,
        id: QuestionId,
        sent: QuestionDraft,
        questions: Vec<AskedQuestion>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = self.runner.update(cx, |runner, cx| {
            runner.send(AnswerQuestionCmd::new(id, sent.answers.clone()), cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = request.await {
                // the window may have closed while the answers were sent
                cx.update(|window, cx| {
                    this.update(cx, |view, cx| {
                        if let Some((draft_id, draft)) = view.question_draft.as_mut()
                            && *draft_id == id
                        {
                            *draft = restore_failed(&sent, &questions);
                        }
                        view.sync_question(window, cx);
                        cx.notify();
                    })
                    .ok();
                    window.push_notification(Notification::error(error.user_message()), cx);
                })
                .ok();
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod draft_tests {
    use protocol::QuestionOption;

    use super::*;

    fn opt(label: &str, description: &str) -> QuestionOption {
        QuestionOption {
            label: label.into(),
            description: description.into(),
            preview: None,
        }
    }

    fn answer(question_id: &str, values: &[&str]) -> QuestionAnswer {
        QuestionAnswer {
            question_id: question_id.into(),
            values: values.iter().map(|value| value.to_string()).collect(),
        }
    }

    fn framework() -> AskedQuestion {
        AskedQuestion {
            id: "framework".into(),
            question: "Which framework?".into(),
            header: "Framework".into(),
            multi_select: false,
            is_secret: false,
            options: vec![
                opt("React", "UI library"),
                opt("Vue", "Progressive framework"),
            ],
        }
    }

    fn features() -> AskedQuestion {
        AskedQuestion {
            id: "features".into(),
            question: "Which features?".into(),
            header: "Features".into(),
            multi_select: true,
            is_secret: false,
            options: vec![opt("Auth", "Sign in"), opt("Billing", "Payments")],
        }
    }

    fn token() -> AskedQuestion {
        AskedQuestion {
            id: "token".into(),
            question: "Paste the API token".into(),
            header: "Token".into(),
            multi_select: false,
            is_secret: true,
            options: vec![],
        }
    }

    #[test]
    fn records_a_single_select_choice_and_advances() {
        let draft = choose_option(&QuestionDraft::default(), &[framework(), features()], "Vue");
        assert_eq!(draft.answers, vec![answer("framework", &["Vue"])]);
        assert_eq!(draft.step, 1);
    }

    #[test]
    fn toggles_a_multi_select_label_without_advancing() {
        let questions = [features()];
        let draft = choose_option(&QuestionDraft::default(), &questions, "Auth");
        let draft = choose_option(&draft, &questions, "Billing");
        assert_eq!(draft.selected, vec!["Auth", "Billing"]);
        let draft = choose_option(&draft, &questions, "Auth");
        assert_eq!(draft.selected, vec!["Billing"]);
        assert_eq!(draft.step, 0);
    }

    #[test]
    fn a_picked_option_on_a_secret_question_is_an_answer_and_advances() {
        let region = AskedQuestion {
            id: "region".into(),
            options: vec![opt("us-east-1", ""), opt("eu-west-1", "")],
            ..token()
        };
        let draft = choose_option(&QuestionDraft::default(), &[region], "eu-west-1");
        assert_eq!(draft.answers, vec![answer("region", &["eu-west-1"])]);
        assert_eq!(draft.step, 1);
    }

    #[test]
    fn does_nothing_once_every_question_is_answered() {
        let done = choose_option(&QuestionDraft::default(), &[framework()], "React");
        assert_eq!(choose_option(&done, &[framework()], "Vue"), done);
    }

    #[test]
    fn continue_records_the_selection_advances_and_clears_it() {
        let questions = [features(), framework()];
        let draft = choose_option(&QuestionDraft::default(), &questions, "Auth");
        let draft = continue_step(&choose_option(&draft, &questions, "Billing"), &questions);
        assert_eq!(
            draft.answers,
            vec![answer("features", &["Auth", "Billing"])]
        );
        assert_eq!((draft.step, draft.selected.len()), (1, 0));
    }

    #[test]
    fn continue_does_nothing_while_nothing_is_selected() {
        assert_eq!(
            continue_step(&QuestionDraft::default(), &[features()]),
            QuestionDraft::default()
        );
    }

    #[test]
    fn answer_other_records_free_text_and_advances() {
        let draft = answer_other(&QuestionDraft::default(), &[framework()], "Svelte");
        assert_eq!(
            (draft.answers.clone(), draft.step),
            (vec![answer("framework", &["Svelte"])], 1)
        );
    }

    #[test]
    fn draft_done_once_the_step_passes_the_last_question() {
        assert!(!draft_done(&QuestionDraft::default(), &[framework()]));
        assert!(draft_done(
            &choose_option(&QuestionDraft::default(), &[framework()], "React"),
            &[framework()]
        ));
    }

    #[test]
    fn answers_keep_answer_order() {
        let questions = [framework(), token(), features()];
        let draft = choose_option(&QuestionDraft::default(), &questions, "React");
        let draft = answer_other(&draft, &questions, "sk-live-123");
        let draft = continue_step(&choose_option(&draft, &questions, "Auth"), &questions);
        assert_eq!(
            draft.answers,
            vec![
                answer("framework", &["React"]),
                answer("token", &["sk-live-123"]),
                answer("features", &["Auth"])
            ]
        );
    }

    #[test]
    fn a_failed_send_returns_to_the_last_step_with_its_selection() {
        let questions = [framework(), features()];
        let draft = choose_option(&QuestionDraft::default(), &questions, "React");
        let sent = continue_step(&choose_option(&draft, &questions, "Billing"), &questions);
        let back = restore_failed(&sent, &questions);
        assert_eq!(
            (back.step, back.selected.clone()),
            (1, vec!["Billing".to_string()])
        );
        assert_eq!(back.answers, sent.answers);
    }
}
