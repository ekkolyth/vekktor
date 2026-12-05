use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::{Provider, ProviderTaskKind, ProviderTaskStatus};

#[model]
pub struct ProviderTask {
    pub id: Ulid,
    pub provider: Provider,
    pub kind: ProviderTaskKind,
    #[default]
    pub status: ProviderTaskStatus,
    pub url: Option<String>,
    pub response: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
}

impl From<&ProviderTask> for protocol::ProviderTask {
    fn from(task: &ProviderTask) -> Self {
        Self {
            id: protocol::ProviderTaskId(task.id),
            provider: task.provider.into(),
            kind: task.kind.into(),
            status: task.status.into(),
            url: task.url.clone(),
            error: task.error.clone(),
            created_at: task.created_at,
            started_at: task.started_at,
            completed_at: task.completed_at,
        }
    }
}
