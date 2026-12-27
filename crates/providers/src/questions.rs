use codex_app_server::generated::serverrequest::ToolRequestUserInputParams;
use futures::future::BoxFuture;
use protocol::{AskedQuestion, QuestionAnswer, QuestionOption};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub const DISMISSED_MESSAGE: &str = "The user dismissed the question.";
pub const UNANSWERED_CAPABILITY: &str = "ask_user_question_unanswered_v1";
pub const QUESTIONS_UNAVAILABLE: &str = "Questions are not available.";
pub const QUESTION_INVALID: &str = "The question is not valid.";
pub const CODEX_FREE_TEXT_PREFIX: &str = "user_note: ";
/// JSON-RPC's code for params the receiver can't use.
pub const INVALID_PARAMS: i64 = -32602;

#[derive(Clone, Debug, PartialEq)]
pub struct AskRequest {
    /// Claude's `tool_use_id`, Codex's `itemId`
    pub tool_use_id: String,
    pub questions: Vec<AskedQuestion>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AskReply {
    /// secret answers carry their real values here; only the daemon's stored copy is emptied
    Answered(Vec<QuestionAnswer>),
    Dismissed,
    /// the turn ended or was interrupted before an answer; the question stays open and a later
    /// answer starts a new turn instead
    Expired,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRequest {
    pub tool_use_id: String,
    pub subagent: Option<String>,
    pub kind: protocol::ApprovalKind,
    pub prompt: String,
    pub details: Option<String>,
    pub choices: Vec<protocol::ApprovalDecision>,
}

pub trait AskHandler: Send + Sync + std::fmt::Debug {
    fn approve(
        &self,
        _request: ApprovalRequest,
    ) -> BoxFuture<'static, (protocol::ApprovalDecision, Option<String>)> {
        Box::pin(async { (protocol::ApprovalDecision::Cancel, None) })
    }
    fn ask(&self, request: AskRequest) -> BoxFuture<'static, AskReply>;
}

#[derive(Deserialize)]
struct ClaudeInput {
    questions: Vec<ClaudeQuestion>,
}

#[derive(Deserialize)]
struct ClaudeQuestion {
    question: String,
    #[serde(default)]
    header: String,
    #[serde(default, rename = "multiSelect")]
    multi_select: bool,
    #[serde(default)]
    options: Vec<ClaudeOption>,
}

#[derive(Deserialize)]
struct ClaudeOption {
    label: String,
    #[serde(default)]
    description: String,
    preview: Option<String>,
}

/// The questions of an `AskUserQuestion` input; Claude questions use their index as id, since the
/// text may quote a secret the id would carry into storage, and are never secret.
pub fn claude_questions(input: &Value) -> Option<Vec<AskedQuestion>> {
    let input = ClaudeInput::deserialize(input).ok()?;
    Some(
        input
            .questions
            .into_iter()
            .enumerate()
            .map(|(index, question)| AskedQuestion {
                id: index.to_string(),
                question: question.question,
                header: question.header,
                multi_select: question.multi_select,
                is_secret: false,
                options: question
                    .options
                    .into_iter()
                    .map(|option| QuestionOption {
                        label: option.label,
                        description: option.description,
                        preview: option.preview,
                    })
                    .collect(),
            })
            .collect(),
    )
}

/// Keyed by question text; a question with no answer row is left out.
pub fn claude_answers(
    questions: &[AskedQuestion],
    answers: &[QuestionAnswer],
) -> Map<String, Value> {
    questions
        .iter()
        .filter_map(|question| {
            let answer = answers
                .iter()
                .find(|answer| answer.question_id == question.id)?;
            Some((question.question.clone(), json!(answer.values.join(", "))))
        })
        .collect()
}

pub fn codex_questions(params: &ToolRequestUserInputParams) -> Vec<AskedQuestion> {
    params
        .questions
        .iter()
        .map(|question| AskedQuestion {
            id: question.id.clone(),
            question: question.question.clone(),
            header: question.header.clone(),
            multi_select: false,
            is_secret: question.is_secret,
            options: question
                .options
                .iter()
                .flatten()
                .map(|option| QuestionOption {
                    label: option.label.clone(),
                    description: option.description.clone(),
                    preview: None,
                })
                .collect(),
        })
        .collect()
}

/// Keyed by question id; a value that is not one of the question's option labels is free text and
/// carries the prefix Codex expects.
pub fn codex_result(questions: &[AskedQuestion], answers: &[QuestionAnswer]) -> Value {
    let answers: Map<String, Value> = questions
        .iter()
        .filter_map(|question| {
            let answer = answers
                .iter()
                .find(|answer| answer.question_id == question.id)?;
            let values: Vec<String> = answer
                .values
                .iter()
                .map(|value| {
                    if question.options.iter().any(|option| &option.label == value) {
                        value.clone()
                    } else {
                        format!("{CODEX_FREE_TEXT_PREFIX}{value}")
                    }
                })
                .collect();
            Some((question.id.clone(), json!({ "answers": values })))
        })
        .collect();
    json!({ "answers": answers })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: &str, text: &str, labels: &[&str]) -> AskedQuestion {
        AskedQuestion {
            id: id.into(),
            question: text.into(),
            header: String::new(),
            multi_select: false,
            is_secret: false,
            options: labels
                .iter()
                .map(|label| QuestionOption {
                    label: (*label).into(),
                    description: String::new(),
                    preview: None,
                })
                .collect(),
        }
    }

    fn answer(id: &str, values: &[&str]) -> QuestionAnswer {
        QuestionAnswer {
            question_id: id.into(),
            values: values.iter().map(|value| (*value).into()).collect(),
        }
    }

    fn two_questions() -> Vec<AskedQuestion> {
        vec![
            question("framework", "Which framework?", &["React", "Vue"]),
            question("features", "Which features?", &["Auth", "Billing"]),
        ]
    }

    #[test]
    fn claude_answers_key_by_question_text_and_join_labels() {
        let questions = vec![
            question("0", "Which framework?", &["React"]),
            question("1", "Which features?", &["Auth", "Billing"]),
        ];
        let answers = [answer("0", &["React"]), answer("1", &["Auth", "Billing"])];
        assert_eq!(
            Value::Object(claude_answers(&questions, &answers)),
            json!({"Which framework?": "React", "Which features?": "Auth, Billing"})
        );
    }

    #[test]
    fn claude_answers_keep_dashes_and_curly_quotes() {
        let text = "Use \u{201c}strict\u{201d} mode \u{2014} yes or no?";
        let questions = vec![question("0", text, &["yes", "no"])];
        assert_eq!(
            Value::Object(claude_answers(&questions, &[answer("0", &["yes"])])),
            json!({ text: "yes" })
        );
    }

    #[test]
    fn claude_answers_leave_out_questions_without_a_row() {
        assert!(claude_answers(&two_questions(), &[]).is_empty());
    }

    #[test]
    fn codex_result_keys_by_id_and_keeps_option_labels() {
        let answers = [
            answer("framework", &["React"]),
            answer("features", &["Auth", "Billing"]),
        ];
        assert_eq!(
            codex_result(&two_questions(), &answers),
            json!({"answers": {
                "framework": {"answers": ["React"]},
                "features": {"answers": ["Auth", "Billing"]},
            }})
        );
    }

    #[test]
    fn codex_result_prefixes_free_text() {
        assert_eq!(
            codex_result(&two_questions(), &[answer("framework", &["Svelte"])]),
            json!({"answers": {"framework": {"answers": ["user_note: Svelte"]}}})
        );
    }

    #[test]
    fn claude_questions_map_an_ask_user_question_input() {
        let input = json!({"questions": [{
            "question": "Which framework?",
            "header": "Framework",
            "multiSelect": true,
            "options": [
                {"label": "React", "description": "UI", "preview": "<App/>"},
                {"label": "Vue", "description": "Views"},
            ],
        }]});
        let questions = claude_questions(&input).unwrap();
        assert_eq!(
            questions,
            vec![AskedQuestion {
                id: "0".into(),
                question: "Which framework?".into(),
                header: "Framework".into(),
                multi_select: true,
                is_secret: false,
                options: vec![
                    QuestionOption {
                        label: "React".into(),
                        description: "UI".into(),
                        preview: Some("<App/>".into()),
                    },
                    QuestionOption {
                        label: "Vue".into(),
                        description: "Views".into(),
                        preview: None,
                    },
                ],
            }]
        );
        assert_eq!(claude_questions(&json!({})), None);
    }

    #[test]
    fn claude_question_ids_are_indices_not_text() {
        let input = json!({"questions": [
            {"question": "Keep ghp_secret?", "header": "A", "options": []},
            {"question": "Which?", "header": "B", "options": []},
        ]});
        let ids: Vec<String> = claude_questions(&input)
            .unwrap()
            .into_iter()
            .map(|asked| asked.id)
            .collect();
        assert_eq!(ids, ["0", "1"]);
    }

    #[test]
    fn codex_questions_map_secret_and_missing_options() {
        let params: ToolRequestUserInputParams = serde_json::from_value(json!({
            "threadId": "t", "turnId": "u", "itemId": "i", "isBlocking": true,
            "questions": [{
                "id": "token", "header": "Token", "question": "Paste it",
                "isSecret": true, "options": null,
            }],
        }))
        .unwrap();
        let questions = codex_questions(&params);
        assert_eq!(questions.len(), 1);
        assert!(questions[0].is_secret);
        assert!(questions[0].options.is_empty());
        assert!(!questions[0].multi_select);
    }
}
