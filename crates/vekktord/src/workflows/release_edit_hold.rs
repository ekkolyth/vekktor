use laravel::queue::Queueable;
use laravel::time::Timestamp;
use laravel::workflow::{Run, workflow};
use protocol::QueuedMessageId;

use crate::queued::EDIT_HOLD;

#[derive(Queueable)]
pub struct ReleaseEditHold {
    pub queued_id: QueuedMessageId,
    pub editing_at: Timestamp,
}

#[workflow]
impl ReleaseEditHold {
    async fn handle(self, run: &Run) -> laravel::Result<()> {
        run.sleep_until(self.editing_at + EDIT_HOLD).await?;
        run.step(
            "release",
            crate::queued::release_edit_hold(self.queued_id, self.editing_at),
        )
        .await
    }
}
