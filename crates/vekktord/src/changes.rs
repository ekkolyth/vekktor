use laravel::model::create;
use laravel::time::ToSpan;
use protocol::{Change, ChangeOp, Entity, EntityKind};

use crate::models::{ChangeRow, CommandReceipt};

/// How many of the newest change rows the log keeps.
pub const WINDOW: i64 = 10_000;
/// Prune on every this-many-th sequence, not on every write.
pub const PRUNE_EVERY: i64 = 1_000;
/// How long a command id is remembered for replays.
pub const RECEIPT_HOURS: i64 = 24;

/// Writes the change row for `entity`. Call it inside the transaction that wrote the row, so
/// both commit or neither does.
pub async fn record(entity: Entity) -> laravel::Result<i64> {
    let payload = serde_json::to_value(&entity)?;
    insert(entity.kind(), &entity.id(), ChangeOp::Upsert, Some(payload)).await
}

pub async fn record_delete(kind: EntityKind, id: &str) -> laravel::Result<i64> {
    insert(kind, id, ChangeOp::Delete, None).await
}

async fn insert(
    kind: EntityKind,
    id: &str,
    op: ChangeOp,
    payload: Option<serde_json::Value>,
) -> laravel::Result<i64> {
    let row = create!(ChangeRow {
        entity: kind.as_str(),
        entity_id: id,
        op: op.as_str(),
        payload,
        occurred_at: laravel::now(),
    })
    .await?;
    if row.sequence % PRUNE_EVERY == 0 {
        ChangeRow::query()
            .filter(ChangeRow::sequence.le(row.sequence - WINDOW))
            .delete()
            .await?;
        CommandReceipt::query()
            .filter(CommandReceipt::created_at.lt(laravel::now() - RECEIPT_HOURS.hours()))
            .delete()
            .await?;
    }
    Ok(row.sequence)
}

pub async fn after(cursor: i64, limit: u64) -> laravel::Result<Vec<Change>> {
    ChangeRow::query()
        .filter(ChangeRow::sequence.gt(cursor))
        .order_by(ChangeRow::sequence.asc())
        .limit(limit)
        .get()
        .await?
        .iter()
        .map(ChangeRow::to_protocol)
        .collect()
}

pub async fn latest_sequence() -> laravel::Result<i64> {
    Ok(ChangeRow::query()
        .latest(ChangeRow::sequence)
        .first()
        .await?
        .map_or(0, |row| row.sequence))
}

async fn oldest_sequence() -> laravel::Result<Option<i64>> {
    Ok(ChangeRow::query()
        .oldest(ChangeRow::sequence)
        .first()
        .await?
        .map(|row| row.sequence))
}

/// Whether a client that has seen everything through `after` can no longer resume.
pub async fn needs_snapshot(after: i64) -> laravel::Result<bool> {
    if after < 0 || after > latest_sequence().await? {
        return Ok(true);
    }
    Ok(oldest_sequence()
        .await?
        .is_some_and(|oldest| after + 1 < oldest))
}
