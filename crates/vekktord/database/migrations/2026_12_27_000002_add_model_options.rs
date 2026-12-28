use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for name in ["threads", "turns", "queued_messages"] {
        tx.schema()
            .alter(name, |table| {
                table.json("model_options").default("{}");
            })
            .await?;
    }
    tx.schema()
        .alter("providers", |table| {
            table.json("models").default("[]");
        })
        .await
}
