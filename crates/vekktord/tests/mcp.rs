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
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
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

fn call_tool(name: &str, args: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": name, "arguments": args } })
}

/// Stores `fo1_live` for the thread's running turn under a fresh owner and returns its reference.
async fn stored_reference(thread: &Thread) -> laravel::Result<String> {
    let turn = app::threads::active_turn(thread.id).await?.unwrap();
    let owner = laravel::str::Ulid::new();
    app::secrets::store_values(
        thread.id,
        owner,
        Some(turn.id),
        &[("FLY_TOKEN".to_owned(), "fo1_live".to_owned())].into(),
    )
    .await?;
    Ok(app::secrets::reference(owner, "FLY_TOKEN"))
}

fn tool_text(reply: Option<Value>) -> (bool, String) {
    let result = reply.expect("reply")["result"].clone();
    (
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"].as_str().unwrap().to_owned(),
    )
}

#[laravel::test(app = support::in_temp_home)]
async fn secret_file_writes_an_owner_only_file(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, capability) = running_thread(&app).await?;
    let reference = stored_reference(&thread).await?;
    let session = connect(&app, &capability).await;

    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        call_tool("secret_file", json!({ "reference": reference })),
    )
    .await;

    let (is_error, text) = tool_text(reply);
    assert!(!is_error, "{text}");
    let path = std::path::PathBuf::from(
        serde_json::from_str::<Value>(&text).unwrap()["path"]
            .as_str()
            .unwrap(),
    );
    let folder = app::secrets::folder(&app::git::runner_home(), thread.id);
    assert_eq!(path.parent(), Some(folder.as_path()));
    let name = path.file_name().unwrap().to_str().unwrap();
    let suffix = name.strip_prefix("FLY_TOKEN.").expect("named by field");
    assert!(
        suffix.len() == 16 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{name}"
    );
    assert_eq!(std::fs::read_to_string(&path)?, "fo1_live");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_unknown_reference_is_refused(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, capability) = running_thread(&app).await?;
    let session = connect(&app, &capability).await;

    for reference in [
        format!("vekktor://{}/FLY_TOKEN", laravel::str::Ulid::new()),
        "op://x/y".to_owned(),
    ] {
        let (_, reply) = rpc(
            &app,
            &capability,
            Some(&session),
            call_tool("secret_file", json!({ "reference": reference })),
        )
        .await;
        assert_eq!(
            tool_text(reply),
            (true, "That request isn't valid.".to_owned())
        );
    }
    let folder = app::secrets::folder(&app::git::runner_home(), thread.id);
    assert!(std::fs::read_dir(folder).map_or(true, |mut entries| entries.next().is_none()));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn another_threads_reference_is_refused(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread_a, _) = running_thread(&app).await?;
    let (thread_b, capability_b) = running_thread(&app).await?;
    let reference = stored_reference(&thread_a).await?;
    let session = connect(&app, &capability_b).await;

    let (_, reply) = rpc(
        &app,
        &capability_b,
        Some(&session),
        call_tool("secret_file", json!({ "reference": reference })),
    )
    .await;

    assert_eq!(
        tool_text(reply),
        (true, "That request isn't valid.".to_owned())
    );
    for thread in [&thread_a, &thread_b] {
        let folder = app::secrets::folder(&app::git::runner_home(), thread.id);
        assert!(std::fs::read_dir(folder).map_or(true, |mut entries| entries.next().is_none()));
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn secret_file_needs_a_running_turn(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, capability) = running_thread(&app).await?;
    let reference = stored_reference(&thread).await?;
    let session = connect(&app, &capability).await;
    let turn = app::threads::active_turn(thread.id).await?.unwrap();
    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;

    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        call_tool("secret_file", json!({ "reference": reference })),
    )
    .await;

    assert_eq!(
        tool_text(reply),
        (true, "This thread has no running reply.".to_owned())
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn the_tools_describe_references_and_files(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (_, capability) = running_thread(&app).await?;
    let session = connect(&app, &capability).await;

    let (_, reply) = rpc(
        &app,
        &capability,
        Some(&session),
        json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" }),
    )
    .await;

    let reply = reply.expect("reply");
    let description = |name: &str| {
        reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no {name} tool"))["description"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        description("request_secret"),
        "Ask the user for a credential (token, key, password) in a private card in this thread. Never ask for one in chat. Returns at once with status pending: end your turn and wait. A follow-up message gives a reference per field; call secret_file to get a file; read the value from that file inside the command that needs it, and never print it."
    );
    assert_eq!(
        description("secret_file"),
        "Write a secret to a file only you can read, from a reference a request_secret follow-up gave. Returns {\"path\": ...}. Read the file inside the command that needs it and never print it; the file is deleted when your turn ends."
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[laravel::test(app = support::in_temp_home)]
async fn gateway_checks_the_provider_and_runs_a_stdio_exchange(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, capability) = running_thread(&app).await?;
    let path = "/api/mcp/up/demo";
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize"});
    let save = |providers: Vec<Provider>| protocol::ChangeMcp {
        command_id: support::command_id(),
        action: protocol::McpAction::Save {
            server: protocol::McpServer {
                name: "demo".into(),
                source: None,
                secret_names: vec![],
                providers,
                transport: protocol::McpTransport::Stdio {
                    command: "/bin/sh".into(),
                    args: vec![
                        "-c".into(),
                        r#"read -r request; echo '{"jsonrpc":"2.0","id":1,"result":{}}'"#.into(),
                    ],
                },
            },
            secrets: None,
        },
    };
    for (providers, status) in [
        (vec![Provider::Codex], 401),
        (vec![Provider::Claude], 200),
        (vec![], 401),
    ] {
        app.post("/api/mcp-servers")
            .client(&token)
            .json(&save(providers))
            .await
            .assert_no_content();
        app.post(path)
            .header("authorization", &format!("Bearer {capability}"))
            .json(&init)
            .await
            .assert_status(status);
    }
    app.post(path)
        .header("authorization", "Bearer unknown")
        .json(&init)
        .await
        .assert_status(401);
    app.post("/api/mcp-servers")
        .client(&token)
        .json(&protocol::ChangeMcp {
            command_id: support::command_id(),
            action: protocol::McpAction::Remove {
                name: "demo".into(),
            },
        })
        .await
        .assert_no_content();
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn gateway_does_not_forward_the_thread_bearer_or_share_sessions(
    app: Application,
) -> laravel::Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, first) = running_thread(&app).await?;
    let (_, other) = running_thread(&app).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/mcp", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
        assert!(!request.contains("authorization:"));
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: session-a\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
    });
    app.post("/api/mcp-servers")
        .client(&token)
        .json(&protocol::ChangeMcp {
            command_id: support::command_id(),
            action: protocol::McpAction::Save {
                server: protocol::McpServer {
                    name: "remote".into(),
                    source: None,
                    secret_names: vec![],
                    providers: vec![Provider::Claude],
                    transport: protocol::McpTransport::Http { url, oauth: false },
                },
                secrets: None,
            },
        })
        .await
        .assert_no_content();
    let path = "/api/mcp/up/remote";
    app.post(path)
        .header("authorization", &format!("Bearer {first}"))
        .json(&json!({"method":"initialize"}))
        .await
        .assert_status(200);
    server.await.unwrap();
    app.post(path)
        .header("authorization", &format!("Bearer {other}"))
        .header("mcp-session-id", "session-a")
        .json(&json!({"method":"tools/list"}))
        .await
        .assert_status(404);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn missing_oauth_grant_opens_one_sign_in_card(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, capability) = running_thread(&app).await?;
    app.post("/api/mcp-servers")
        .client(&token)
        .json(&support::sample("mcp-change.json"))
        .await
        .assert_no_content();
    for _ in 0..2 {
        app.post("/api/mcp/up/docs")
            .header("authorization", &format!("Bearer {capability}"))
            .json(&json!({"method":"initialize"}))
            .await
            .assert_status(401);
    }
    let rows = app::models::Approval::query().get().await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].prompt, "Sign in to docs");
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn canvas_accepts_one_choice_on_its_private_link(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (thread, bearer) = running_thread(&app).await?;
    let session = connect(&app, &bearer).await;
    let (_,reply)=rpc(&app,&bearer,Some(&session),json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"publish_canvas","arguments":{"title":"Layout","html":"<button data-choice='A'>A</button>","waiting":true}}})).await;
    let page = Thread::find_or_fail(thread.id)
        .await?
        .canvas
        .unwrap_or_else(|| panic!("{reply:?}"));
    let path = format!("/api/canvas/{}/{}", thread.id, page.url);
    let screen = app.get(&path).await;
    screen.assert_ok();
    assert!(screen.text().contains("sandbox=\"allow-scripts\""));
    let choices = json!({"choices":["A"]});
    app.post(&path).json(&choices).await.assert_status(404);
    app.post(&path)
        .header("X-Canvas", "1")
        .json(&choices)
        .await
        .assert_no_content();
    app.get(&path).await.assert_status(404);
    let queued = app::models::QueuedMessage::query().first().await?.unwrap();
    assert_eq!(queued.content, "On \"Layout\", I chose A.");
    Ok(())
}
