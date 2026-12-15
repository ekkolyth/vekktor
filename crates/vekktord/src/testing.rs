use laravel::Application;
use laravel::foundation::ApplicationBuilder;

/// Create a fresh application for tests, reading `.env.testing` or `.env` with the overrides below.
pub fn create() -> Application {
    configure().create()
}

pub fn configure() -> ApplicationBuilder {
    let builder = crate::configure().for_testing(env!("CARGO_MANIFEST_DIR"));
    // `.env.testing`'s relative URL would be joined onto a backslashed path (see `home::sqlite_url`)
    let builder = if cfg!(windows) {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("database/testing.sqlite");
        builder.with_env("DATABASE_URL", crate::home::sqlite_url(&file, "mode=rwc"))
    } else {
        builder
    };
    builder
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "true"),
            ("BCRYPT_ROUNDS", "4"),
            ("BROADCAST_CONNECTION", "discard"),
            ("CACHE_STORE", "memory"),
            ("FEATURE_STORE", "memory"),
            ("GH_BIN", "vekktor-tests-no-gh"),
            ("INERTIA_SSR", "false"),
            ("MAIL_MAILER", "log"),
            ("OTEL_SDK_DISABLED", "true"),
            ("QUEUE_CONNECTION", "sync"),
            ("SEARCH_ENGINE", "database"),
            ("SESSION_DRIVER", "memory"),
            ("SMS_SENDER", "log"),
            ("WORKFLOW_STORE", "memory"),
        ])
        .refresh_database()
}

/// A fresh session's bearer token, for tests that call guarded routes.
pub async fn session_token() -> laravel::Result<String> {
    crate::auth::issue_session("tests").await
}
