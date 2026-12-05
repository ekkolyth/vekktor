use laravel::container::Inject;
use laravel::queue::{Queueable, job};
use protocol::TurnId;

use crate::providers_runtime::ProviderFactory;

#[derive(Queueable)]
pub struct RunTurn {
    pub turn_id: TurnId,
}

// tries = 1: a turn is never replayed. 12 hours sits well above the provider's 15-minute stall
// limit and bounds a leaked job.
#[job(tries = 1, timeout = 12.hours())]
impl RunTurn {
    async fn handle(self, factory: Inject<ProviderFactory>) -> laravel::Result<()> {
        crate::turns::run(self.turn_id, &factory).await
    }

    pub async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        crate::turns::fail(self.turn_id, "Failed to run turn.").await
    }
}
