use laravel::auth::Authenticate;
use laravel::routing::Router;

use crate::auth::SessionGuard;
use crate::http::handlers::{changes, pair, projects, snapshot, worktrees};
use crate::http::middleware::check_protocol;

pub fn routes(route: &mut Router) {
    route.post("/pair", pair::store).middleware(check_protocol);
    guarded(route, |route| {
        route.get("/snapshot", snapshot::show);
        route.get("/changes/stream", changes::stream);
        route.post("/projects", projects::store);
        route.patch("/projects/{project}", projects::update);
        route.delete("/projects/{project}", projects::destroy);
        route.get("/projects/{project}/worktrees", worktrees::index);
        route.delete("/worktrees/{worktree}", worktrees::destroy);
        route.post("/worktrees/{worktree}/setup", worktrees::retry_setup);
    });

    route.fallback(async || laravel::abort(404));
}

/// Every route but `/pair` sits behind the session guard; the protocol check runs first.
pub fn guarded(route: &mut Router, routes: impl FnOnce(&mut Router)) {
    route
        .middleware((check_protocol, Authenticate::via::<SessionGuard>()))
        .group(routes);
}
