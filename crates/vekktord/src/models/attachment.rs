use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

#[model]
pub struct Attachment {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub message_id: Option<Ulid>,
    pub queued_message_id: Option<Ulid>,
    pub name: String,
    pub mime: String,
    pub size_bytes: i64,
    pub storage_path: String,
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
}

impl From<&Attachment> for protocol::Attachment {
    fn from(attachment: &Attachment) -> Self {
        Self {
            id: protocol::AttachmentId(attachment.id),
            thread_id: protocol::ThreadId(attachment.thread_id),
            message_id: attachment.message_id.map(protocol::MessageId),
            queued_message_id: attachment.queued_message_id.map(protocol::QueuedMessageId),
            name: attachment.name.clone(),
            mime: attachment.mime.clone(),
            size_bytes: attachment.size_bytes,
            storage_path: attachment.storage_path.clone(),
            created_at: attachment.created_at,
            expires_at: attachment.expires_at,
        }
    }
}
