use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_errors(|errors, _| crate::errors::register(errors))
        .with_routing(|routing, _| {
            routing.api(routes::api::routes).health("/up");
        })
}
