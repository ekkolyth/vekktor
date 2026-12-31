use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::Role;

#[model]
pub struct Message {
    pub fork_point: Option<laravel::db::Json<(String, String)>>,
    pub id: Ulid,
    pub thread_id: Ulid,
    pub turn_id: Option<Ulid>,
    pub role: Role,
    pub content: String,
    pub thinking: Option<String>,
    #[default]
    pub streaming: bool,
    #[default]
    pub events_truncated: bool,
    pub error: Option<String>,
    #[default]
    pub hidden: bool,
    pub created_at: Timestamp,
}

impl From<&Message> for protocol::Message {
    fn from(message: &Message) -> Self {
        Self {
            id: protocol::MessageId(message.id),
            thread_id: protocol::ThreadId(message.thread_id),
            turn_id: message.turn_id.map(protocol::TurnId),
            role: message.role.into(),
            content: message.content.clone(),
            thinking: message.thinking.clone(),
            streaming: message.streaming,
            events_truncated: message.events_truncated,
            error: message.error.clone(),
            hidden: message.hidden,
            created_at: message.created_at,
        }
    }
}
