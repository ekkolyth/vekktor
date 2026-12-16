use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

/// A delivered secret value. Never converted to a protocol type and never in a change row.
#[model]
pub struct SecretValue {
    pub id: Ulid,
    pub thread_id: Ulid,
    /// A `Secret` id or a `Question` id.
    pub owner_id: Ulid,
    /// A secret field name, or a question index.
    pub field: String,
    pub value: String,
    /// The receiving turn; `None` until it starts.
    pub turn_id: Option<Ulid>,
    /// The queued follow-up that will start or steer into the receiving turn.
    pub queued_message_id: Option<Ulid>,
    pub created_at: Timestamp,
}
