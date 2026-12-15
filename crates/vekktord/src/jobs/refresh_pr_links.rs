use laravel::queue::{Queueable, job};
use protocol::ThreadId;

/// `Some`: probe that thread's branch first. Either way, refresh every open link.
#[derive(Queueable)]
pub struct RefreshPrLinks {
    pub thread_id: Option<ThreadId>,
}

#[job(tries = 1, timeout = 5.minutes())]
impl RefreshPrLinks {
    async fn handle(self) -> laravel::Result<()> {
        if let Some(thread_id) = self.thread_id {
            crate::pr_links::probe_branch(thread_id).await?;
        }
        crate::pr_links::refresh_open().await
    }
}
