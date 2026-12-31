use laravel::db::AnyTransaction;
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("threads", |table| {
            table.json("canvas").nullable();
            table.timestamp("canvas_at").nullable();
        })
        .await
}
