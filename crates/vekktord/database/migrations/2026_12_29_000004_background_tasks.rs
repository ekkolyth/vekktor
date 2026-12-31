use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("queued_messages", |table| {
            table.boolean("hidden").default(false);
        })
        .await?;
    tx.schema()
        .alter("tasks", |table| {
            table.boolean("stop_requested").default(false);
            table.json("kind").default("\"subagent\"");
            table.string("process_id").nullable();
            table.ulid("thread_id").nullable();
            table.index(["thread_id", "background", "status"]);
        })
        .await?;
    tx.query("UPDATE tasks SET thread_id = (SELECT thread_id FROM messages WHERE messages.id = tasks.message_id)").statement().await?;
    tx.schema()
        .alter("turns", |table| {
            table.drop_column("waiting_on_tasks");
        })
        .await
}
