use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("queued_messages", |table| {
            table.ulid("turn_id").nullable();
            table.timestamp("editing_at").nullable();
        })
        .await
}
