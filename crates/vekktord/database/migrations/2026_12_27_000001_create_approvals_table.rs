use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("threads", |table| {
            table.json("permission_mode").default("\"full_access\"");
        })
        .await?;
    tx.schema()
        .create("approvals", |table| {
            table.ulid("id").primary();
            table
                .foreign_ulid("thread_id")
                .constrained()
                .cascade_on_delete();
            table
                .foreign_ulid("turn_id")
                .constrained()
                .cascade_on_delete();
            table.string("tool_use_id");
            table.string("subagent").nullable();
            table.json("kind");
            table.text("prompt");
            table.text("details").nullable();
            table.json("choices");
            table.json("decision").nullable();
            table.text("feedback").nullable();
            table.timestamp("created_at");
            table.timestamp("answered_at").nullable();
            table.index(["thread_id", "answered_at"]);
            table.index(["turn_id"]);
        })
        .await
}
