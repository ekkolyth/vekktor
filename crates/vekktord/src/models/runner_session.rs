use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

#[model(table = "sessions")]
pub struct RunnerSession {
    pub id: Ulid,
    pub token_hash: String,
    pub label: String,
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
}
