use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("turns", |table| {
            table.integer("restart_attempt").default(0);
        })
        .await
}
