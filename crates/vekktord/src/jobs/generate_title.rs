use laravel::queue::{Queueable, job};
use laravel::str::Ulid;

#[derive(Queueable)]
pub struct GenerateTitle {
    pub thread_id: Ulid,
    pub message: String,
}

#[job(tries = 1, timeout = 2.minutes())]
impl GenerateTitle {
    async fn handle(self) -> laravel::Result<()> {
        match crate::titles::suggest(&self.message).await {
            Some(title) => crate::titles::apply(self.thread_id, &title).await,
            None => Ok(()),
        }
    }
}
