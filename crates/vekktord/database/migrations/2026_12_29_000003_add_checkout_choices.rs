use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("worktrees", |table| {
            table.boolean("is_main").default(false);
            table.string("base_branch").nullable();
        })
        .await
}
