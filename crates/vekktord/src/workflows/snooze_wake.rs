use laravel::queue::Queueable;
use laravel::time::Timestamp;
use laravel::workflow::{Run, workflow};
use protocol::ThreadId;

#[derive(Queueable)]
pub struct SnoozeWake {
    pub thread_id: ThreadId,
    pub until: Timestamp,
}

#[workflow]
impl SnoozeWake {
    async fn handle(self, run: &Run) -> laravel::Result<()> {
        run.sleep_until(self.until).await?;
        run.step(
            "wake",
            crate::thread_lifecycle::wake(self.thread_id, self.until),
        )
        .await
    }
}
