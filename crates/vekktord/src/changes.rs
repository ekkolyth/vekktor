use laravel::model::create;
use protocol::{ChangeOp, Entity, EntityKind};

use crate::models::ChangeRow;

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
    Ok(row.sequence)
}
