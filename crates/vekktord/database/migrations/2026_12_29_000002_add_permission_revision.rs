use laravel::db::AnyTransaction;
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("threads", |table| {
            table.big_integer("permission_revision").default(0);
        })
        .await
}
