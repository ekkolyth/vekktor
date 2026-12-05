use laravel::db::{self, values};
use protocol::CommandId;

/// Attempts for a write transaction that reads before it writes (`db::transaction_with_attempts`).
/// `serve` and `queue:work` both write; SQLite fails a deferred transaction whose read snapshot
/// went stale before its first write with `BUSY`, which Laravel retries (`DB/db/backend.rs:333-338`).
pub const WRITE_ATTEMPTS: u32 = 5;

/// Runs `apply` once per `command_id`, in one transaction with the receipt. A replayed id
/// returns `None` and runs nothing; a failed `apply` rolls the receipt back, so the client may
/// retry with the same id.
///
/// The receipt insert is the transaction's first statement, so the transaction holds SQLite's
/// write lock (waiting up to `busy_timeout`) before `apply` reads anything; no read snapshot can
/// go stale under the other daemon process.
pub async fn once<T>(
    command_id: CommandId,
    apply: impl Future<Output = laravel::Result<T>> + Send,
) -> laravel::Result<Option<T>> {
    db::transaction(async move |_tx| {
        let inserted = db::table("command_receipts")
            .insert_or_ignore(values! { command_id: command_id.0, created_at: laravel::now() })
            .await?;
        if inserted == 0 {
            return Ok(None);
        }
        apply.await.map(Some)
    })
    .await
}
