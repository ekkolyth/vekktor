use laravel::queue::Queueable;
use laravel::time::Timestamp;
use laravel::workflow::{Run, workflow};
use protocol::ThreadId;

#[derive(Queueable)]
pub struct ContinueOnReset {
    pub thread_id: ThreadId,
    pub at: Timestamp,
}

#[workflow]
impl ContinueOnReset {
    async fn handle(self, run: &Run) -> laravel::Result<()> {
        run.sleep_until(self.at).await?;
        run.step(
            "continue",
            crate::thread_lifecycle::continue_thread(self.thread_id, self.at),
        )
        .await
    }
}
