use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("questions", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            table.foreign_ulid("turn_id").constrained().cascade_on_delete();
            table.string("tool_use_id");
            table.json("questions");
            table.string("status").default("open");
            table.json("answers");
            table.timestamp("created_at");
            table.timestamp("answered_at").nullable();
            // daemon-only: when the answer reached a provider; not part of protocol::Question
            table.timestamp("delivered_at").nullable();
            table.index(["thread_id", "status"]);
        })
        .await
}
