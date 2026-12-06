use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

#[model]
pub struct CommandReceipt {
    #[key]
    pub command_id: Ulid,
    pub created_at: Timestamp,
}
