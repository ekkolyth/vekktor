use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

#[model]
pub struct QueuedMessage {
    #[default]
    pub hidden: bool,
    pub id: Ulid,
    pub thread_id: Ulid,
    pub content: String,
    #[default]
    pub model_options: laravel::db::Json<protocol::ModelOptions>,
    pub model: String,
    #[default]
    pub send_now_requested: bool,
    pub turn_id: Option<Ulid>,
    pub editing_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl From<&QueuedMessage> for protocol::QueuedMessage {
    fn from(queued: &QueuedMessage) -> Self {
        Self {
            id: protocol::QueuedMessageId(queued.id),
            thread_id: protocol::ThreadId(queued.thread_id),
            content: queued.content.clone(),
            model_options: queued.model_options.0.clone(),
            model: queued.model.clone(),
            send_now_requested: queued.send_now_requested,
            turn_id: queued.turn_id.map(protocol::TurnId),
            editing_at: queued.editing_at,
            created_at: queued.created_at,
        }
    }
}
