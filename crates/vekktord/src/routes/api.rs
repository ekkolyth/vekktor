use laravel::auth::Authenticate;
use laravel::routing::Router;

use crate::auth::SessionGuard;
use crate::http::handlers::{changes, pair, snapshot};
use crate::http::middleware::check_protocol;

pub fn routes(route: &mut Router) {
    route.post("/pair", pair::store).middleware(check_protocol);
    guarded(route, |route| {
        route.get("/snapshot", snapshot::show);
        route.get("/changes/stream", changes::stream);
    });

    route.fallback(async || laravel::abort(404));
}

/// Every route but `/pair` sits behind the session guard; the protocol check runs first.
pub fn guarded(route: &mut Router, routes: impl FnOnce(&mut Router)) {
    route
        .middleware((check_protocol, Authenticate::via::<SessionGuard>()))
        .group(routes);
}
