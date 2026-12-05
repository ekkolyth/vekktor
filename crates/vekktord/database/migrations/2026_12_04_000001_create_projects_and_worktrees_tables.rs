use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("projects", |table| {
            table.ulid("id").primary();
            table.string("key").unique();
            table.string("name");
            table.text("path");
            table.string("default_branch").nullable();
            table.json("setup_commands");
            table.json("env_globs");
            table.timestamps();
            table.timestamp("removed_at").nullable();
        })
        .await?;
    tx.schema()
        .create("worktrees", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("project_id").constrained();
            table.string("name");
            table.string("folder");
            table.string("branch");
            table.text("path").nullable();
            table.string("setup_status").default("pending");
            table.text("setup_error").nullable();
            table.timestamp("created_at");
            table.timestamp("last_used_at");
            table.timestamp("removed_at").nullable();
            table.unique(["project_id", "name"]);
            table.index(["project_id", "last_used_at"]);
        })
        .await
}
