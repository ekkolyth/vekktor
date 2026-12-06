use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

#[model]
pub struct QueuedMessage {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub content: String,
    pub model: String,
    #[default]
    pub send_now_requested: bool,
    pub created_at: Timestamp,
}

impl From<&QueuedMessage> for protocol::QueuedMessage {
    fn from(queued: &QueuedMessage) -> Self {
        Self {
            id: protocol::QueuedMessageId(queued.id),
            thread_id: protocol::ThreadId(queued.thread_id),
            content: queued.content.clone(),
            model: queued.model.clone(),
            send_now_requested: queued.send_now_requested,
            created_at: queued.created_at,
        }
    }
}
