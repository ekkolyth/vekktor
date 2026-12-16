use protocol::{AskedQuestion, QuestionAnswer};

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
