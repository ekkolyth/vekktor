mod support;

use support::Client;

use app::models::{Secret, SecretStatus, Thread, Turn, TurnStatus};
use laravel::queue;
use laravel::testing::prelude::*;
use protocol::{Provider, ThreadId, WorktreeChoice};
use serde_json::{Value, json};

async fn running_thread(app: &Application) -> laravel::Result<(Thread, String)> {
    let token = support::token().await;
    let id = ThreadId(laravel::str::Ulid::new());
    let body = protocol::CreateThread {
        command_id: support::command_id(),
        id,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "deploy".into(),
        attachment_ids: vec![],
    };
    app.post("/api/threads")
        .client(&token)
        .json(&body)
        .await
        .assert_no_content();
    let capability = app::secrets::capability(id.0)?;
    let mut turn = Turn::query()
        .filter(Turn::thread_id.eq(id.0))
        .first()
        .await?
        .unwrap();
    laravel::model::update!(turn {
        status: TurnStatus::Running,
        secret_capability_hash: Some(app::secrets::capability_hash(&capability))
    })
    .await?;
    Ok((Thread::find(id.0).await?.unwrap(), capability))
}

/// One JSON-RPC exchange; the response body is either JSON or SSE `data:` lines.
async fn rpc(
    app: &Application,
    bearer: &str,
    session: Option<&str>,
    body: Value,
) -> (Option<String>, Option<Value>) {
    let mut request = app
        .post("/api/mcp")
        .header("authorization", &format!("Bearer {bearer}"))
        .header("mcp-protocol-version", "2025-06-18");
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    // `json` sets `accept` to JSON only, and the streamable transport requires both
    let response = request
        .json(&body)
        .header("accept", "application/json, text/event-stream")
        .await;
    let session = response.header("mcp-session-id").map(str::to_owned);
    let text = response.text();
    // rmcp opens each stream with an empty priming event
    let payload = text
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .find(|data| !data.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| (!text.trim().is_empty()).then(|| text.clone()));
    (
        session,
        payload.and_then(|payload| serde_json::from_str(&payload).ok()),
    )
}

async fn connect(app: &Application, bearer: &str) -> String {
    let (session, _) = rpc(
        app,
        bearer,
        None,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }
        }),
    )
    .await;
    let session = session.expect("session id");
    rpc(
        app,
        bearer,
        Some(&session),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    session
}

fn call(args: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "request_secret", "arguments": args } })
}

#[laravel::test]
async fn an_unknown_bearer_is_refused(app: Application) -> laravel::Result<()> {
    app.post("/api/mcp")
        .header("authorization", "Bearer nope")
        .json(&json!({}))
        .await
        .assert_unauthorized();
    Ok(())
}

#[laravel::test]
async fn a_missing_bearer_is_refused(app: Application) -> laravel::Result<()> {
    app.post("/api/mcp")
        .json(&json!({}))
        .await
        .assert_unauthorized();
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_running_thread_can_request_a_secret(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, capability) = running_thread(&app).await?;
    let session = connect(&app, &capability).await;

    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        call(json!({
            "label": "Fly token", "reason": "Deploy to Fly", "url": "https://fly.io/tokens",
            "fields": [{ "name": "FLY_TOKEN", "label": "Token", "placeholder": "fo1_..." }]
        })),
    )
    .await;

    let result = &reply.expect("reply")["result"];
    let structured: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(structured["status"], "pending");
    let secret = Secret::find(
        structured["secretId"]
            .as_str()
            .unwrap()
            .parse::<laravel::str::Ulid>()?,
    )
    .await?
    .unwrap();
    assert_eq!(
        (secret.thread_id, secret.label.as_str(), secret.status),
        (thread.id, "Fly token", SecretStatus::Pending)
    );
    assert!(
        support::changes("secret")
            .await
            .iter()
            .any(|(op, _)| op == "upsert")
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn bad_field_names_and_idle_threads_get_tool_errors(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, capability) = running_thread(&app).await?;
    let session = connect(&app, &capability).await;

    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        call(json!({
            "label": "x", "reason": "y", "fields": [{ "name": "A", "label": "a" }, { "name": "A", "label": "b" }]
        })),
    )
    .await;
    assert!(
        reply
            .unwrap()
            .to_string()
            .contains("Field names must be unique")
    );

    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        call(
            json!({ "label": "x", "reason": "y", "fields": [{ "name": "../KEY", "label": "a" }] }),
        ),
    )
    .await;
    assert!(
        reply
            .unwrap()
            .to_string()
            .contains("That request isn't valid.")
    );

    let turn = Turn::query()
        .filter(Turn::thread_id.eq(thread.id))
        .first()
        .await?
        .unwrap();
    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;
    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        call(json!({ "label": "x", "reason": "y", "fields": [{ "name": "A", "label": "a" }] })),
    )
    .await;
    assert!(
        reply
            .unwrap()
            .to_string()
            .contains("This thread has no running reply.")
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn archived_and_deleted_threads_get_tool_errors(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (mut thread, capability) = running_thread(&app).await?;
    let session = connect(&app, &capability).await;
    let request =
        || call(json!({ "label": "x", "reason": "y", "fields": [{ "name": "A", "label": "a" }] }));

    let now = laravel::now().timestamp();
    laravel::model::update!(thread {
        archived_at: Some(now)
    })
    .await?;
    let (_, reply) = rpc(&app, &capability, Some(&session), request()).await;
    assert!(
        reply
            .unwrap()
            .to_string()
            .contains("This thread is archived.")
    );

    laravel::model::update!(thread {
        deleted_at: Some(now)
    })
    .await?;
    let (_, reply) = rpc(&app, &capability, Some(&session), request()).await;
    assert!(reply.unwrap().to_string().contains("Thread not found."));
    assert!(Secret::query().first().await?.is_none());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_url_with_a_backslash_in_its_host_is_refused(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (_, capability) = running_thread(&app).await?;
    let session = connect(&app, &capability).await;

    // a browser opens evil.example, while the card would label it dashboard.stripe.com
    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        call(json!({
            "label": "Stripe key", "reason": "Run the webhook test",
            "url": "https://evil.example\\@dashboard.stripe.com/apikeys",
            "fields": [{ "name": "STRIPE_KEY", "label": "Key" }]
        })),
    )
    .await;
    assert!(
        reply
            .unwrap()
            .to_string()
            .contains("That request isn't valid.")
    );
    assert_eq!(Secret::query().count().await?, 0);
    Ok(())
}
