use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("secrets", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            table.string("label");
            table.text("reason");
            table.text("url").nullable();
            table.json("fields");
            table.string("status").default("pending");
            table.text("error").nullable();
            table.timestamp("created_at");
            table.timestamp("removed_at").nullable();
            table.index(["thread_id", "status"]);
        })
        .await
}
