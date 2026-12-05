use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::time::ToSpan;

use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_errors(|errors, _| crate::errors::register(errors))
        .with_routing(|routing, _| {
            routing.api(routes::api::routes).health("/up");
        })
        .with_ticks(|ticks, _| {
            ticks
                .every(10.minutes(), attachments_prune)
                .name("prune-attachments")
                .when(|host| host.is_worker());
        })
}

async fn attachments_prune() -> laravel::Result<()> {
    crate::attachments::prune_expired().await.map(|_| ())
}
