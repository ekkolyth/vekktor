use laravel::db::AnyTransaction;
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema().alter("threads", |table| {
        table.json("forked_from").nullable();
        table.json("pending_fork").nullable();
    }).await?;
    tx.schema().alter("messages", |table| {
        table.json("fork_point").nullable();
    }).await
}
