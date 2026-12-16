use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("secret_values", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            // a Secret id or a Question id
            table.ulid("owner_id");
            // a secret field name, or a question index ("0", "1", ...)
            table.string("field");
            table.text("value");
            // plain ulids, not foreign keys, for the reason queued_messages.turn_id isn't one;
            // rows go with the thread through thread_id's cascade
            table.ulid("turn_id").nullable();
            table.ulid("queued_message_id").nullable();
            table.timestamp("created_at");
            table.unique(["owner_id", "field"]);
            table.index(["thread_id"]);
            table.index(["turn_id"]);
            table.index(["queued_message_id"]);
        })
        .await
}
