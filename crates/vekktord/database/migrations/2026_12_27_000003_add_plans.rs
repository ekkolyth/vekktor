use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("threads", |table| {
            table.json("interaction_mode").default("\"default\"");
            table.json("active_plan").nullable();
        })
        .await?;
    tx.schema()
        .alter("turns", |table| {
            table.json("plan").nullable();
        })
        .await
}
