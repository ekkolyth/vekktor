use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::QuestionStatus;

#[model]
pub struct Question {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub turn_id: Ulid,
    pub tool_use_id: String,
    pub questions: Json<Vec<protocol::AskedQuestion>>,
    #[default]
    pub status: QuestionStatus,
    pub answers: Json<Vec<protocol::QuestionAnswer>>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
    /// When the answer, or a Resume, reached a provider. An Answered row with none is still
    /// owed to the agent.
    pub delivered_at: Option<Timestamp>,
}

impl From<&Question> for protocol::Question {
    fn from(question: &Question) -> Self {
        Self {
            id: protocol::QuestionId(question.id),
            thread_id: protocol::ThreadId(question.thread_id),
            turn_id: protocol::TurnId(question.turn_id),
            tool_use_id: question.tool_use_id.clone(),
            questions: question.questions.0.clone(),
            status: question.status.into(),
            answers: question.answers.0.clone(),
            created_at: question.created_at,
            answered_at: question.answered_at,
        }
    }
}
