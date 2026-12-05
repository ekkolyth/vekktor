use laravel::auth::Authenticate;
use laravel::routing::Router;

use crate::auth::SessionGuard;
use crate::http::handlers::pair;
use crate::http::middleware::check_protocol;

pub fn routes(route: &mut Router) {
    route.post("/pair", pair::store).middleware(check_protocol);
    guarded(route, |_route| {});

    route.fallback(async || laravel::abort(404));
}

/// Every route but `/pair` sits behind the session guard; the protocol check runs first.
pub fn guarded(route: &mut Router, routes: impl FnOnce(&mut Router)) {
    route
        .middleware((check_protocol, Authenticate::via::<SessionGuard>()))
        .group(routes);
}
