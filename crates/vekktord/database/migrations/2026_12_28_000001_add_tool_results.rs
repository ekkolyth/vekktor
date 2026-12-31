use laravel::db::AnyTransaction;
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("tool_events", |table| {
            table.integer("exit_code").nullable();
            table.text("diff").nullable();
            table.index(["status"]);
        })
        .await
}
