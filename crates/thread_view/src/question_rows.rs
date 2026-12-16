use composer::provider_logo::provider_logo;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::bubble::{Bubble, BubbleVariant};
use gpui_kit::component::message::{Message as MessageRow, MessageAlignment, MessageContent};
use gpui_kit::component::text::TextView;
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, div,
};
use jiff::Timestamp;
use protocol::{AskedQuestion, Message, MessageId, Question, QuestionId, QuestionStatus};

use crate::ThreadView;
use crate::message_row::user_text;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKey {
    Message(MessageId),
    Asked(QuestionId),
    Answer(QuestionId),
}

pub(crate) const SECRET_MASK: &str = "••••••";
pub(crate) const NO_ANSWER: &str = "No answer";

pub(crate) fn render(entity: &Entity<ThreadView>, key: RowKey, cx: &App) -> AnyElement {
    let view = entity.read(cx);
    let store = view.store(cx);
    let store = store.read(cx);
    let (RowKey::Asked(id) | RowKey::Answer(id)) = key else {
        return div().into_any_element();
    };
    let Some(question) = store
        .settled_questions(view.thread_id)
        .into_iter()
        .find(|question| question.id == id)
    else {
        return div().into_any_element();
    };
    match key {
        RowKey::Asked(_) => {
            let mut row = MessageRow::new()
                .id(SharedString::from(format!("question-{}-asked", id.0)))
                .alignment(MessageAlignment::Start)
                .content(
                    MessageContent::new().child(
                        TextView::markdown(
                            SharedString::from(format!("question-asked-{}", id.0)),
                            asked_content(question),
                        )
                        .selectable(true)
                        .image_source(view.image_source()),
                    ),
                );
            if let Some(thread) = store.thread(view.thread_id) {
                row = row.avatar(
                    div()
                        .id(SharedString::from(format!(
                            "provider-logo-question-{}",
                            id.0
                        )))
                        .test_support()
                        .child(provider_logo(thread.provider)),
                );
            }
            row.into_any_element()
        }
        _ => MessageRow::new()
            .id(SharedString::from(format!("question-{}-answer", id.0)))
            .alignment(MessageAlignment::End)
            .content(
                MessageContent::new().bubble(
                    Bubble::new()
                        .alignment(MessageAlignment::End)
                        .with_variant(BubbleVariant::Muted)
                        .child(user_text(
                            format!("question-{}", id.0),
                            &answer_content(question),
                            &[],
                        )),
                ),
            )
            .into_any_element(),
    }
}

/// The agent's side of the transcript row: each question with its options and previews.
pub(crate) fn asked_content(question: &Question) -> String {
    question
        .questions
        .iter()
        .map(|asked| {
            let mut text = format!("**{}**\n{}", asked.header, asked.question);
            let mut previous_had_preview = false;
            for (index, option) in asked.options.iter().enumerate() {
                text.push_str(if index > 0 && previous_had_preview {
                    "\n\n"
                } else {
                    "\n"
                });
                if option.description.is_empty() {
                    text.push_str(&format!("- {}", option.label));
                } else {
                    text.push_str(&format!("- **{}** — {}", option.label, option.description));
                }
                previous_had_preview = option.preview.is_some();
                if let Some(preview) = &option.preview {
                    text.push_str(&format!("\n\n{preview}"));
                }
            }
            text
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The user's side of the transcript row. Secret values are never shown.
pub(crate) fn answer_content(question: &Question) -> String {
    if question.status != QuestionStatus::Answered {
        return NO_ANSWER.to_string();
    }
    let answer_text = |asked: &AskedQuestion| {
        if asked.is_secret {
            return SECRET_MASK.to_string();
        }
        question
            .answers
            .iter()
            .find(|answer| answer.question_id == asked.id)
            .filter(|answer| !answer.values.is_empty())
            .map_or_else(|| NO_ANSWER.to_string(), |answer| answer.values.join(", "))
    };
    match question.questions.as_slice() {
        [only] => answer_text(only),
        several => several
            .iter()
            .map(|asked| format!("{}: {}", asked.header, answer_text(asked)))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Oldest first. While older pages remain, a question older than the oldest loaded message
/// stays out, so its two rows never appear without the messages around them.
pub(crate) fn merge_rows(
    messages: &[Message],
    has_more: bool,
    settled: &[&Question],
) -> Vec<RowKey> {
    let oldest_loaded = messages.first().map(|message| message.created_at);
    // Equal times sort asked, then answer, then message.
    let mut rows: Vec<(Timestamp, u8, RowKey)> = messages
        .iter()
        .map(|message| (message.created_at, 2, RowKey::Message(message.id)))
        .collect();
    for question in settled {
        if has_more && oldest_loaded.is_some_and(|oldest| question.created_at < oldest) {
            continue;
        }
        let answered_at = question
            .answered_at
            .map_or(question.created_at, |at| at.max(question.created_at));
        rows.push((question.created_at, 0, RowKey::Asked(question.id)));
        rows.push((answered_at, 1, RowKey::Answer(question.id)));
    }
    rows.sort_by_key(|(time, rank, _)| (*time, *rank));
    rows.into_iter().map(|(_, _, key)| key).collect()
}

#[cfg(test)]
mod tests {
    use protocol::{AskedQuestion, QuestionAnswer, QuestionOption, Role, ThreadId, TurnId};

    use super::*;

    fn at(seconds: f64) -> Timestamp {
        Timestamp::from_millisecond((seconds * 1000.0) as i64).unwrap()
    }

    fn option(label: &str, description: &str, preview: Option<&str>) -> QuestionOption {
        QuestionOption {
            label: label.into(),
            description: description.into(),
            preview: preview.map(str::to_string),
        }
    }

    fn mode(fast_preview: Option<&str>, slow_preview: Option<&str>) -> AskedQuestion {
        AskedQuestion {
            id: "Which mode?".into(),
            question: "Which mode?".into(),
            header: "Mode".into(),
            multi_select: false,
            is_secret: false,
            options: vec![
                option("fast", "Quick", fast_preview),
                option("slow", "", slow_preview),
            ],
        }
    }

    fn token() -> AskedQuestion {
        AskedQuestion {
            id: "Paste the token".into(),
            question: "Paste the token".into(),
            header: "Token".into(),
            multi_select: false,
            is_secret: true,
            options: vec![],
        }
    }

    fn answer(question_id: &str, values: &[&str]) -> QuestionAnswer {
        QuestionAnswer {
            question_id: question_id.into(),
            values: values.iter().map(|value| value.to_string()).collect(),
        }
    }

    fn question(
        status: QuestionStatus,
        created: f64,
        answered: Option<f64>,
        questions: Vec<AskedQuestion>,
        answers: Vec<QuestionAnswer>,
    ) -> Question {
        Question {
            id: QuestionId::new(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            tool_use_id: "toolu_1".into(),
            questions,
            status,
            answers,
            created_at: at(created),
            answered_at: answered.map(at),
        }
    }

    fn message(seconds: f64) -> Message {
        Message {
            id: MessageId::new(),
            thread_id: ThreadId::new(),
            turn_id: None,
            role: Role::User,
            content: String::new(),
            thinking: None,
            streaming: false,
            events_truncated: false,
            error: None,
            hidden: false,
            created_at: at(seconds),
        }
    }

    /// Names rows by position in the fixtures so assertions read as the expected order.
    fn keys(
        rows: Vec<RowKey>,
        messages: &[(&str, &Message)],
        questions: &[(&str, &Question)],
    ) -> Vec<String> {
        rows.into_iter()
            .map(|row| match row {
                RowKey::Message(id) => messages
                    .iter()
                    .find(|(_, message)| message.id == id)
                    .map(|(name, _)| name.to_string())
                    .unwrap(),
                RowKey::Asked(id) => questions
                    .iter()
                    .find(|(_, question)| question.id == id)
                    .map(|(name, _)| format!("question:{name}:asked"))
                    .unwrap(),
                RowKey::Answer(id) => questions
                    .iter()
                    .find(|(_, question)| question.id == id)
                    .map(|(name, _)| format!("question:{name}:answer"))
                    .unwrap(),
            })
            .collect()
    }

    #[test]
    fn reads_as_the_agent_asking_then_the_user_answering() {
        let settled = question(
            QuestionStatus::Answered,
            10.0,
            Some(15.0),
            vec![mode(None, None)],
            vec![answer("Which mode?", &["fast"])],
        );
        assert_eq!(
            asked_content(&settled),
            "**Mode**\nWhich mode?\n- **fast** — Quick\n- slow"
        );
        assert_eq!(answer_content(&settled), "fast");
    }

    #[test]
    fn keeps_each_option_preview_under_its_option() {
        let settled = question(
            QuestionStatus::Answered,
            10.0,
            Some(15.0),
            vec![mode(Some("```sql\nCREATE TABLE t ()\n```"), Some("Later"))],
            vec![answer("Which mode?", &["fast"])],
        );
        assert_eq!(
            asked_content(&settled),
            "**Mode**\nWhich mode?\n- **fast** — Quick\n\n```sql\nCREATE TABLE t ()\n```\n\n- slow\n\nLater"
        );
    }

    #[test]
    fn labels_each_answer_when_several_were_asked_masking_secrets() {
        let settled = question(
            QuestionStatus::Answered,
            10.0,
            Some(15.0),
            vec![mode(None, None), token()],
            vec![
                answer("Which mode?", &["fast", "slow"]),
                answer("Paste the token", &[]),
            ],
        );
        assert_eq!(answer_content(&settled), "Mode: fast, slow\nToken: ••••••");
    }

    #[test]
    fn dismissed_reads_no_answer_at_the_question_time() {
        let dismissed = question(
            QuestionStatus::Dismissed,
            10.0,
            None,
            vec![mode(None, None)],
            vec![],
        );
        assert_eq!(answer_content(&dismissed), "No answer");
        let first = message(1.0);
        let last = message(20.0);
        let rows = merge_rows(&[first.clone(), last.clone()], false, &[&dismissed]);
        assert_eq!(
            rows,
            vec![
                RowKey::Message(first.id),
                RowKey::Asked(dismissed.id),
                RowKey::Answer(dismissed.id),
                RowKey::Message(last.id),
            ]
        );
    }

    #[test]
    fn keeps_or_drops_asked_and_answer_rows_together_by_created_at() {
        let (first, second) = (message(1.0), message(2.0));
        let old = question(
            QuestionStatus::Answered,
            0.5,
            Some(1.5),
            vec![mode(None, None)],
            vec![answer("Which mode?", &["fast"])],
        );
        let new = question(
            QuestionStatus::Answered,
            1.2,
            Some(1.5),
            vec![mode(None, None)],
            vec![answer("Which mode?", &["fast"])],
        );
        let rows = merge_rows(&[first.clone(), second.clone()], true, &[&old, &new]);
        assert_eq!(
            keys(
                rows,
                &[("m1", &first), ("m2", &second)],
                &[("old", &old), ("new", &new)]
            ),
            ["m1", "question:new:asked", "question:new:answer", "m2"]
        );
    }

    #[test]
    fn keeps_every_question_once_all_pages_are_loaded() {
        let (first, second) = (message(1.0), message(2.0));
        let old = question(
            QuestionStatus::Answered,
            0.5,
            Some(1.5),
            vec![mode(None, None)],
            vec![answer("Which mode?", &["fast"])],
        );
        let rows = merge_rows(&[first.clone(), second.clone()], false, &[&old]);
        assert_eq!(
            keys(rows, &[("m1", &first), ("m2", &second)], &[("old", &old)]),
            ["question:old:asked", "m1", "question:old:answer", "m2"]
        );
    }

    #[test]
    fn a_dismissed_answer_row_sorts_after_its_asked_row() {
        let (first, second) = (message(1.0), message(2.0));
        let dismissed = question(
            QuestionStatus::Dismissed,
            1.5,
            None,
            vec![mode(None, None)],
            vec![],
        );
        let rows = merge_rows(&[first.clone(), second.clone()], false, &[&dismissed]);
        assert_eq!(
            keys(
                rows,
                &[("m1", &first), ("m2", &second)],
                &[("q", &dismissed)]
            ),
            ["m1", "question:q:asked", "question:q:answer", "m2"]
        );
    }
}
