use laravel::config::database::{ConnectionConfig, Database};
use laravel::config::{self, Env};

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);

    database
        .add_connection(
            "postgres",
            ConnectionConfig::new("postgres://postgres@127.0.0.1/laravel"),
        )
        .apply_env(env);

    // a URL parameter can't set this, and SQLite keeps it per connection: deleted secret values
    // are overwritten instead of left in freed pages
    if let Some(connection) = database.connections.remove(&database.default) {
        database.connections.insert(
            database.default.clone(),
            connection.initialize("PRAGMA secure_delete = ON"),
        );
    }

    database
}
