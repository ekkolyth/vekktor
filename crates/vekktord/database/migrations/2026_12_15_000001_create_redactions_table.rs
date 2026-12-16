use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("redactions", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            table.text("value");
            table.timestamp("created_at");
            table.unique(["thread_id", "value"]);
            table.index(["thread_id"]);
        })
        .await
}
