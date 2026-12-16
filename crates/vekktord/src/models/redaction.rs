use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

/// A value the thread was given, kept so its turns can cut it from what they store after the
/// `SecretValue` row is gone. Never converted to a protocol type and never in a change row.
#[model]
pub struct Redaction {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub value: String,
    pub created_at: Timestamp,
}
