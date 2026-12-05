use laravel::queue::{Queueable, job};
use protocol::Provider;

#[derive(Queueable)]
pub struct ReadUsage {
    pub provider: Provider,
}

#[job(tries = 1, timeout = 1.minutes())]
impl ReadUsage {
    async fn handle(self) -> laravel::Result<()> {
        crate::usage::read(self.provider).await
    }
}
