use super::*;
use crate::models::{Thread, TurnStatus};
use axum::{
    body::{Body, to_bytes},
    extract::Request as RawRequest,
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use std::process::Stdio;
use tokio::{
    io::{AsyncWriteExt as _, BufReader},
    process::{Child, ChildStdout, Command},
};

const LIMIT: usize = 8 * 1024 * 1024;
const SESSION: &str = "mcp-session-id";
type Binding = (String, String);
static SESSIONS: LazyLock<Mutex<HashMap<Binding, String>>> = LazyLock::new(Default::default);
pub(super) static REFRESH: Mutex<()> = Mutex::const_new(());
pub(super) async fn revoke(id: &str) {
    SESSIONS.lock().await.retain(|(server, _), _| server != id);
    PROCESSES.lock().await.retain(|(name, _), _| name != id);
}
async fn token(server: &McpServer, url: &str) -> anyhow::Result<String> {
    let _guard = REFRESH.lock().await;
    let id = identity(server);
    let saved = credential::<StoredCredentials>(id.clone(), "oauth", None)
        .await?
        .ok_or_else(failed)?;
    let mut manager = AuthorizationManager::new(url).await?;
    let store = InMemoryCredentialStore::new();
    store.save(saved.clone()).await?;
    manager.set_credential_store(store.clone());
    let meta = manager.resolve_metadata().await?.metadata;
    anyhow::ensure!(saved.issuer == meta.issuer, "OAuth issuer changed");
    manager.set_metadata(meta);
    manager.configure_client_id(&saved.client_id)?;
    if let (Some(received), Some(token)) = (saved.token_received_at, saved.token_response.as_ref())
    {
        let token = serde_json::to_value(token)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        if token["refresh_token"].is_string()
            && token["expires_in"].as_u64().is_some_and(|ttl| {
                now.saturating_sub(received) >= ttl.saturating_sub(300.min(ttl / 2))
            })
        {
            manager.refresh_token().await?;
        }
    }
    let access = manager.get_access_token().await?;
    let next = store.load().await?.ok_or_else(failed)?;
    if next.token_received_at != saved.token_received_at {
        credential(id, "oauth", Some(Some(next))).await?;
    }
    Ok(access)
}
pub async fn gateway(
    Params(name): Params<String>,
    request: RawRequest,
) -> laravel::Result<Response> {
    let turn = crate::http::handlers::mcp::authenticate(request.headers()).await?;
    let deny = || ApiError::Unauthorized("This tool is not enabled for this turn.".into());
    if turn.status != TurnStatus::Running {
        return Err(deny().into());
    }
    let thread = Thread::find(turn.thread_id).await?.ok_or_else(deny)?;
    let provider = thread.provider.into();
    let server = read()?
        .into_iter()
        .find(|s| valid(s) && s.name == name && s.providers.contains(&provider))
        .ok_or_else(deny)?;
    let id = identity(&server);
    let result = relay(&server, request, &turn).await;
    let response = result.unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
    let state = match response.status() {
        StatusCode::UNAUTHORIZED => McpState::SignInRequired,
        status if status.is_success() => McpState::Connected,
        StatusCode::METHOD_NOT_ALLOWED => return Ok(response),
        _ => McpState::Failed,
    };
    if state == McpState::SignInRequired
        && matches!(server.transport, McpTransport::Http { oauth: true, .. })
    {
        let tool_use_id = format!("mcp-login/{}", server.name);
        let exists = crate::models::Approval::query()
            .filter(
                crate::models::Approval::turn_id.eq(turn.id)
                    & crate::models::Approval::tool_use_id.eq(tool_use_id.clone()),
            )
            .first()
            .await?
            .is_some();
        if !exists {
            crate::approvals::open(
                turn.thread_id,
                turn.id,
                &providers::questions::ApprovalRequest {
                    tool_use_id,
                    subagent: None,
                    kind: protocol::ApprovalKind::McpElicitation,
                    prompt: format!("Sign in to {}", server.name),
                    details: Some("Finish sign-in in MCP settings, then retry the tool.".into()),
                    choices: vec![protocol::ApprovalDecision::Cancel],
                },
            )
            .await?;
        }
    }
    STATUS.lock().await.insert((id, provider), state);
    Ok(response)
}
async fn relay(
    server: &McpServer,
    request: RawRequest,
    turn: &crate::models::Turn,
) -> anyhow::Result<Response> {
    let values = if server.secret_names.is_empty() {
        Secrets::new()
    } else {
        credential::<Secrets>(identity(server), "secrets", None)
            .await?
            .ok_or_else(failed)?
    };
    let (parts, body) = request.into_parts();
    if !matches!(parts.method.as_str(), "POST" | "GET" | "DELETE") {
        return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let data = to_bytes(body, LIMIT).await?;
    let McpTransport::Http { url, oauth } = &server.transport else {
        if parts.method != "POST" {
            return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
        }
        return stdio(server, turn, values, &data).await;
    };
    let binding = (identity(server), turn.thread_id.to_string());
    let initializing = serde_json::from_slice::<serde_json::Value>(&data)
        .ok()
        .is_some_and(|v| v["method"] == "initialize");
    let deleting = parts.method == "DELETE";
    if let Some(session) = parts.headers.get(SESSION) {
        let sessions = SESSIONS.lock().await;
        if initializing || sessions.get(&binding).map(String::as_str) != Some(session.to_str()?) {
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
    }
    let client = reqwest::Client::builder()
        .redirect_policy(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let mut upstream = client.request(parts.method, url).body(data);
    for h in [
        SESSION,
        "content-type",
        "accept",
        "mcp-protocol-version",
        "last-event-id",
    ] {
        if let Some(v) = parts.headers.get(h) {
            upstream = upstream.header(h, v);
        }
    }
    for (name, value) in values {
        upstream = upstream.header(name, value);
    }
    if *oauth {
        let Ok(access) = token(server, url).await else {
            return Ok(StatusCode::UNAUTHORIZED.into_response());
        };
        upstream = upstream.bearer_auth(access);
    }
    let result = upstream.send().await?;
    if result.status().is_success() {
        if deleting {
            SESSIONS.lock().await.remove(&binding);
        } else if initializing && let Some(session) = result.headers().get(SESSION) {
            SESSIONS
                .lock()
                .await
                .insert(binding, session.to_str()?.to_owned());
        }
    }
    let mut response = Response::builder().status(result.status());
    for h in [SESSION, "content-type", "mcp-protocol-version"] {
        if let Some(v) = result.headers().get(h) {
            response = response.header(h, v);
        }
    }
    Ok(response.body(Body::from_stream(result.bytes_stream()))?)
}

struct Process {
    child: Child,
    output: BufReader<ChildStdout>,
    dir: Option<PathBuf>,
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        if let Some(dir) = self.dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
type Processes = HashMap<(String, String), std::sync::Arc<Mutex<Option<Process>>>>;
static PROCESSES: LazyLock<Mutex<Processes>> = LazyLock::new(Default::default);
fn start(server: &McpServer, values: Secrets) -> anyhow::Result<Process> {
    let McpTransport::Stdio { command, args } = &server.transport else {
        anyhow::bail!("Expected stdio")
    };
    let cwd = crate::home::user_home();
    let wrapped = sandbox::native().wrap(
        std::path::Path::new(command),
        &args.iter().map(Into::into).collect::<Vec<_>>(),
        &cwd,
        &sandbox::Policy {
            hidden: crate::provider_sandbox::hidden(&git::runner_home()),
            allow_network: true,
            ..Default::default()
        },
    )?;
    let mut cmd = Command::new(wrapped.program);
    cmd.args(wrapped.args)
        .current_dir(cwd)
        .env_clear()
        .envs(std::env::vars_os().filter(|(k, _)| {
            matches!(
                k.to_str(),
                Some("PATH" | "HOME" | "LANG" | "USERPROFILE" | "SystemRoot")
            )
        }))
        .envs(values)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in wrapped.env_remove {
        cmd.env_remove(key);
    }
    platform::isolate_provider(cmd.as_std_mut())?;
    let mut child = cmd.spawn()?;
    let output = BufReader::new(child.stdout.take().ok_or_else(failed)?);
    Ok(Process {
        child,
        output,
        dir: wrapped.temp_dir,
    })
}
async fn stdio(
    server: &McpServer,
    turn: &crate::models::Turn,
    values: Secrets,
    data: &[u8],
) -> anyhow::Result<Response> {
    let message: serde_json::Value = serde_json::from_slice(data)?;
    let init = message["method"] == "initialize";
    let key = (identity(server), turn.thread_id.to_string());
    let slot = {
        let mut map = PROCESSES.lock().await;
        if init {
            map.entry(key.clone()).or_default().clone()
        } else {
            map.get(&key).cloned().ok_or_else(failed)?
        }
    };
    let mut lock = slot.lock().await;
    if init {
        *lock = Some(start(server, values)?);
        let weak = std::sync::Arc::downgrade(&slot);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(300)).await;
                let mut map = PROCESSES.lock().await;
                if !map
                    .get(&key)
                    .is_some_and(|p| weak.ptr_eq(&std::sync::Arc::downgrade(p)))
                {
                    break;
                }
                if weak.strong_count() == 1 {
                    map.remove(&key);
                    break;
                }
            }
        });
    }
    let p = lock.as_mut().ok_or_else(failed)?;
    let mut line = serde_json::to_vec(&message)?;
    line.push(b'\n');
    p.child
        .stdin
        .as_mut()
        .ok_or_else(failed)?
        .write_all(&line)
        .await?;
    if message.get("id").is_none() {
        return Ok(StatusCode::ACCEPTED.into_response());
    }
    let mut response = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            response.clear();
            anyhow::ensure!(
                matches!(
                    platform::lines::read_line(&mut p.output, &mut response, LIMIT).await?,
                    platform::lines::Line::Complete
                ),
                "Missing MCP response"
            );
            let value: serde_json::Value = serde_json::from_slice(&response)?;
            if value.get("id").is_some() && value.get("method").is_some(){
                let reply=if value["method"]=="elicitation/create" {
                    let result=elicit(server,turn,&value["params"]).await?;
                    serde_json::json!({"jsonrpc":"2.0","id":value["id"],"result":result})
                }else{
                    serde_json::json!({"jsonrpc":"2.0","id":value["id"],"error":{"code":-32601,"message":"Unsupported client method"}})
                };
                let mut line=serde_json::to_vec(&reply)?;
                line.push(b'\n');
                p.child.stdin.as_mut().ok_or_else(failed)?.write_all(&line).await?;
                continue;
            }
            if value.get("id") == message.get("id") && value.get("method").is_none() {
                return anyhow::Ok(value);
            }
        }
    })
    .await;
    if !matches!(result, Ok(Ok(_))) {
        *lock = None;
    }
    Ok(axum::Json(result??).into_response())
}

async fn elicit(
    server: &McpServer,
    turn: &crate::models::Turn,
    params: &serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    use crate::models::Approval;
    use protocol::ApprovalDecision as D;
    let prompt = params["message"].as_str().unwrap_or("Allow this request?");
    let request = providers::questions::ApprovalRequest {
        tool_use_id: format!("mcp-elicitation/{}", laravel::str::ulid()),
        kind: protocol::ApprovalKind::McpElicitation,
        subagent: None,
        prompt: format!("Request from {}", server.name),
        details: Some(prompt.chars().take(4096).collect()),
        choices: vec![D::Accept, D::Decline, D::Cancel],
    };
    let id = crate::approvals::open(turn.thread_id, turn.id, &request)
        .await
        .map_err(|_| failed())?;
    loop {
        let row = Approval::find_or_fail(id).await.map_err(|_| failed())?;
        if let Some(decision) = row.decision {
            return Ok(match decision.0 {
                D::Accept => serde_json::json!({"action":"accept","content":{}}),
                D::Decline => serde_json::json!({"action":"decline"}),
                _ => serde_json::json!({"action":"cancel"}),
            });
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
