use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::SecretStatus;

#[model]
pub struct Secret {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub label: String,
    pub reason: String,
    pub url: Option<String>,
    pub fields: Json<Vec<protocol::SecretField>>,
    #[default]
    pub status: SecretStatus,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub removed_at: Option<Timestamp>,
}

impl From<&Secret> for protocol::Secret {
    fn from(secret: &Secret) -> Self {
        Self {
            id: protocol::SecretId(secret.id),
            thread_id: protocol::ThreadId(secret.thread_id),
            label: secret.label.clone(),
            reason: secret.reason.clone(),
            url: secret.url.clone(),
            fields: secret.fields.0.clone(),
            status: secret.status.into(),
            error: secret.error.clone(),
            created_at: secret.created_at,
            removed_at: secret.removed_at,
        }
    }
}
