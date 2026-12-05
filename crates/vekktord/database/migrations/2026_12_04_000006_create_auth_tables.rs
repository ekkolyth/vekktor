use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for name in ["pairing_tokens", "sessions"] {
        tx.schema()
            .create(name, |table| {
                table.ulid("id").primary();
                table.string("token_hash").unique();
                table.string("label");
                table.timestamp("created_at");
                table.timestamp("expires_at").nullable();
                table.timestamp("revoked_at").nullable();
            })
            .await?;
    }
    Ok(())
}
