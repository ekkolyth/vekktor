use laravel::auth::Authenticate;
use laravel::http::middleware::LimitBody;
use laravel::routing::Router;

use crate::auth::SessionGuard;
use crate::http::handlers::{
    attachments, changes, files, mcp, pair, pr_links, projects, providers, questions, queued,
    secrets, snapshot, threads, worktrees,
};
use crate::http::middleware::check_protocol;

pub fn routes(route: &mut Router) {
    route.post("/pair", pair::store).middleware(check_protocol);
    // called by the provider CLIs, which can't send the protocol header; the bearer is checked
    // by the handler
    route.any("/mcp", mcp::handle);
    route.any("/mcp/up/{name}", crate::mcp_servers::gateway);
    route.get("/canvas/{thread}/{key}", crate::canvas::open);
    route.post("/canvas/{thread}/{key}", crate::canvas::reply);
    guarded(route, |route| {
        route.post("/threads/{thread}/canvas/stop", crate::canvas::stop);
        route.get("/mcp-servers", crate::mcp_servers::index);
        route.post("/mcp-servers", crate::mcp_servers::change);
        route.post("/mcp-servers/{name}/login", crate::mcp_servers::login);
        route.get("/snapshot", snapshot::show);
        route.get("/changes/stream", changes::stream);
        route.post("/projects", projects::store);
        route.get("/projects/{project}/branches", projects::branches);
        route.patch("/projects/{project}", projects::update);
        route.delete("/projects/{project}", projects::destroy);
        route.get("/projects/{project}/worktrees", worktrees::index);
        route.delete("/worktrees/{worktree}", worktrees::destroy);
        route.post("/worktrees/{worktree}/setup", worktrees::retry_setup);
        route.post("/threads", threads::store);
        route.post("/threads/{thread}/terminal/{tab}", crate::terminal::handle);
        route.patch("/threads/{thread}", threads::update);
        route.delete("/threads/{thread}", threads::destroy);
        route.get("/threads/{thread}/messages", threads::messages_page);
        route.post("/threads/{thread}/files", files::search);
        route.get("/threads/{thread}/file", files::show);
        route.post("/threads/{thread}/messages", threads::messages);
        route.get("/threads/{thread}/git", crate::git_actions::status);
        route.post("/threads/{thread}/git", crate::git_actions::apply);
        route.post("/threads/{thread}/git/draft", crate::git_actions::draft);
        route.post("/threads/{thread}/find", threads::find);
        route.get("/threads/{thread}/diff", threads::diff);
        route.post("/threads/search", threads::search);
        route.post("/threads/fork", threads::fork);
        route.post("/threads/{thread}/rewind", threads::rewind);
        route.post("/threads/{thread}/implement-plan", threads::implement_plan);
        route.post("/threads/{thread}/save-plan", threads::save_plan);
        route.post("/threads/{thread}/interrupt", threads::interrupt);
        route.post(
            "/threads/{thread}/background/stop",
            threads::stop_background,
        );
        route.patch("/queued/{queued}", queued::update);
        route.delete("/queued/{queued}", queued::destroy);
        route.post("/queued/{queued}/send-now", queued::send_now);
        route.post("/queued/{queued}/steer", queued::steer);
        route.post("/queued/{queued}/edit", queued::start_edit);
        route.post("/queued/{queued}/edit/cancel", queued::cancel_edit);
        route.post("/threads/{thread}/pr-links", pr_links::store);
        route.delete("/pr-links/{pr_link}", pr_links::destroy);
        route.post("/approvals/{approval}/answer", questions::answer_approval);
        route.post("/questions/{question}/answer", questions::answer);
        route.post("/questions/{question}/dismiss", questions::dismiss);
        route.post("/questions/{question}/resume", questions::resume);
        route.post("/secrets/{secret}/answer", secrets::answer);
        route.post("/secrets/{secret}/decline", secrets::decline);
        // a body read into memory is capped at 2 MB by default; files may be up to 20 MiB
        route
            .post("/attachments", attachments::store)
            .middleware(LimitBody::megabytes(21));
        route.get("/attachments/{attachment}", attachments::show);
        route.post("/providers/{provider}/api-key", providers::api_key);
        route.post("/providers/{provider}/sign-out", providers::sign_out);
        route.post("/providers/{provider}/sign-in", providers::sign_in);
        route.post("/providers/{provider}/update", providers::update);
        route.post("/providers/{provider}/usage", providers::usage);
        route.post("/provider-tasks/{task}/respond", providers::respond);
        route.post("/provider-tasks/{task}/cancel", providers::cancel);
    });

    route.fallback(async || laravel::abort(404));
}

/// Every route but `/pair` and `/mcp` sits behind the session guard; the protocol check runs first.
pub fn guarded(route: &mut Router, routes: impl FnOnce(&mut Router)) {
    route
        .middleware((check_protocol, Authenticate::via::<SessionGuard>()))
        .group(routes);
}
