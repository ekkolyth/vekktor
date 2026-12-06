use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("checklists", |table| {
            table.ulid("id").primary();
            table
                .foreign_ulid("thread_id")
                .unique()
                .constrained()
                .cascade_on_delete();
            table.json("checklist").nullable();
            table.json("cursor").nullable();
            table.json("opened_root").nullable();
            table.big_integer("revision").default(0);
        })
        .await?;
    for (name, column) in [
        ("checklist_tasks", "task"),
        ("checklist_runs", "run"),
        ("checklist_agents", "binding"),
        ("checklist_attempts", "binding"),
        ("checklist_bindings", "binding"),
        ("checklist_receipts", "receipt"),
    ] {
        tx.schema()
            .create(name, |table| {
                table.ulid("id").primary();
                table
                    .foreign_ulid("thread_id")
                    .index()
                    .constrained()
                    .cascade_on_delete();
                table.json(column);
            })
            .await?;
    }
    Ok(())
}
