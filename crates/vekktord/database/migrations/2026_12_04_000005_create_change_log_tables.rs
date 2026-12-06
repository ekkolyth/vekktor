use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("changes", |table| {
            table.big_increments("sequence");
            table.string("entity");
            table.string("entity_id");
            table.string("op");
            table.json("payload").nullable();
            table.timestamp("occurred_at");
            table.index(["entity", "entity_id"]);
        })
        .await?;
    tx.schema()
        .create("command_receipts", |table| {
            table.ulid("command_id").primary();
            table.timestamp("created_at");
        })
        .await
}
