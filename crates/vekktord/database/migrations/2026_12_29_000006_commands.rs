use laravel::db::AnyTransaction;
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("providers", |table| {
            table.json("commands").default("[]");
        })
        .await
}
