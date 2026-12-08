use laravel::testing::prelude::*;

#[laravel::test]
async fn the_health_route_answers(app: Application) {
    app.get("/up").await.assert_ok();
}

/// A shipped daemon runs in `production`, where hosts are checked, and the app reaches it at
/// `127.0.0.1`: refused, the app would reconnect forever.
#[laravel::test]
async fn a_production_daemon_answers_the_app_at_the_loopback_address() {
    // not `testing::configure`: it refreshes the database, which `production` refuses
    let app = app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "production"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("OTEL_SDK_DISABLED", "true"),
        ])
        .create();
    // `/up` skips the host check, so an API route is asked: no session, so 401 once the host passes
    app.get("/api/snapshot")
        .header("host", "127.0.0.1:50426")
        .await
        .assert_unauthorized();
    app.get("/api/snapshot")
        .header("host", "evil.example")
        .await
        .assert_status(400);
}
