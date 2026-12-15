use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

use super::PrState;

#[model]
pub struct PrLink {
    pub id: Ulid,
    pub thread_id: Ulid,
    pub repo: String,
    pub number: i64,
    pub url: String,
    #[default]
    pub state: PrState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl From<&PrLink> for protocol::PrLink {
    fn from(link: &PrLink) -> Self {
        Self {
            id: protocol::PrLinkId(link.id),
            thread_id: protocol::ThreadId(link.thread_id),
            repo: link.repo.clone(),
            number: link.number,
            url: link.url.clone(),
            state: link.state.into(),
            created_at: link.created_at,
            updated_at: link.updated_at,
        }
    }
}
