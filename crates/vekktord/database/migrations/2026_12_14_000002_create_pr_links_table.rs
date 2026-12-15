use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("pr_links", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            table.string("repo");
            table.big_integer("number");
            table.text("url");
            table.string("state").default("open");
            table.timestamp("created_at");
            table.timestamp("updated_at");
            table.unique(["thread_id", "repo", "number"]);
        })
        .await
}
