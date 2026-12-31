use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::time::ToSpan;

use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_errors(|errors, _| crate::errors::register(errors))
        // The daemon listens on loopback only, and the app reaches it at `127.0.0.1`, directly
        // or through an SSH tunnel. Outside `local` and `testing` the default trusts only
        // `APP_URL`'s host, `localhost`, and answers every app request with 400.
        .with_middleware(|middleware, _| {
            middleware.trust_hosts(["127.0.0.1", "localhost"]);
        })
        .with_routing(|routing, _| {
            routing.api(routes::api::routes).health("/up");
        })
        .with_ticks(|ticks, _| {
            ticks
                .every(60.minutes(), crate::thread_lifecycle::purge)
                .name("purge-archives")
                .when(|host| host.is_worker());
            ticks
                .every(10.minutes(), attachments_prune)
                .name("prune-attachments")
                .when(|host| host.is_worker());
            ticks
                .every(60.seconds(), refresh_providers)
                .name("refresh-providers")
                .immediately()
                .when(|host| host.is_worker());
        })
}

async fn attachments_prune() -> laravel::Result<()> {
    crate::terminal::sweep().await?;
    crate::canvas::expire(false).await?;
    crate::attachments::prune_expired().await.map(|_| ())
}

async fn refresh_providers() -> laravel::Result<()> {
    crate::provider_status::refresh().await
}
