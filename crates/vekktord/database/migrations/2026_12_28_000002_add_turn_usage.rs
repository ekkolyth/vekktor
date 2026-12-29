use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("turns", |table| {
            table.json("usage").nullable();
            table.json("compaction").nullable();
        })
        .await
}
