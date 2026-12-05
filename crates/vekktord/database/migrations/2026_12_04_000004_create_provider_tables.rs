use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("providers", |table| {
            table.string("provider").primary();
            table.boolean("signed_in").default(false);
            table.string("account").nullable();
            table.string("version").nullable();
            table.string("latest_version").nullable();
            table.string("pinned_version").nullable();
            table.json("skills");
            table.json("usage").nullable();
            table.timestamp("checked_at");
        })
        .await?;
    tx.schema()
        .create("provider_tasks", |table| {
            table.ulid("id").primary();
            table.string("provider");
            table.string("kind");
            table.string("status").default("pending");
            table.text("url").nullable();
            table.text("response").nullable();
            table.text("error").nullable();
            table.timestamp("created_at");
            table.timestamp("started_at").nullable();
            table.timestamp("completed_at").nullable();
            table.index(["provider", "created_at"]);
        })
        .await
}
