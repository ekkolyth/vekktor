use crate::{errors::ApiError, git, http::input};
use laravel::{
    http::{Json, NoContent, Request},
    routing::Params,
};
use protocol::{
    ChangeMcp, McpAction, McpLogin, McpServer, McpState, McpStatus, McpTransport, Provider,
};
use rmcp::transport::auth::{
    AuthorizationManager, AuthorizationRequest, CredentialStore, InMemoryCredentialStore,
    OAuthState, StoredCredentials,
};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    io::Write as _,
    path::PathBuf,
    sync::LazyLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
mod gateway;
pub use gateway::gateway;

type Secrets = BTreeMap<String, String>;
type Pending = (Instant, OAuthState, InMemoryCredentialStore);
static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Default::default);
static STATUS: LazyLock<Mutex<HashMap<(String, Provider), McpState>>> =
    LazyLock::new(Default::default);
static EDIT: Mutex<()> = Mutex::const_new(());
fn file() -> PathBuf {
    git::runner_home().join("mcp-servers.json")
}
fn read() -> anyhow::Result<Vec<McpServer>> {
    match std::fs::read(file()) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}
fn write(servers: &[McpServer]) -> anyhow::Result<()> {
    let temp = file().with_extension(format!("{}.tmp", laravel::str::ulid()));
    let mut f = platform::private_file()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    f.write_all(&serde_json::to_vec(servers)?)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(temp, file())?;
    Ok(())
}
fn valid(s: &McpServer) -> bool {
    !s.name.is_empty()
        && s.name.len() <= 64
        && !s.name.eq_ignore_ascii_case("vekktor")
        && s.name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && match &s.transport {
            McpTransport::Http { url, .. } => reqwest::Url::parse(url).is_ok_and(|u| {
                u.username().is_empty()
                    && u.password().is_none()
                    && u.fragment().is_none()
                    && u.query().is_none()
                    && (u.scheme() == "https"
                        || (u.scheme() == "http"
                            && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))))
            }),
            McpTransport::Stdio { command, args } => {
                !command.trim().is_empty()
                    && !command.contains('\0')
                    && args.iter().all(|s| !s.contains('\0'))
            }
        }
}
fn identity(s: &McpServer) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(&(file(), &s.name, &s.transport)).expect("serializable MCP destination"),
    ))
}
async fn credential<T: serde::de::DeserializeOwned + serde::Serialize + Send + 'static>(
    id: String,
    kind: &'static str,
    change: Option<Option<T>>,
) -> anyhow::Result<Option<T>> {
    tokio::task::spawn_blocking(move || {
        let entry = keyring::Entry::new("Vekktor MCP", &format!("{kind}-{id}"))?;
        match change {
            Some(Some(v)) => entry.set_password(&serde_json::to_string(&v)?)?,
            Some(None) => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => (),
                Err(e) => return Err(e.into()),
            },
            None => {
                return match entry.get_password() {
                    Ok(v) => Ok(Some(serde_json::from_str(&v)?)),
                    Err(keyring::Error::NoEntry) => Ok(None),
                    Err(e) => Err(e.into()),
                };
            }
        }
        Ok(None)
    })
    .await?
}
pub fn enabled(provider: Provider) -> laravel::Result<Vec<String>> {
    Ok(read()?
        .into_iter()
        .filter(|s| valid(s) && s.providers.contains(&provider))
        .map(|s| s.name)
        .collect())
}
fn imported(home: &std::path::Path) -> Vec<McpServer> {
    let mut out = vec![];
    for (source, path, key) in [
        (Provider::Claude, ".claude.json", "mcpServers"),
        (Provider::Codex, ".codex/config.toml", "mcp_servers"),
    ] {
        let Ok(raw) = std::fs::read_to_string(home.join(path)) else {
            continue;
        };
        let parsed: Option<serde_json::Value> = match source {
            Provider::Claude => serde_json::from_str(&raw).ok(),
            Provider::Codex => toml::from_str::<toml::Value>(&raw)
                .ok()
                .and_then(|v| serde_json::to_value(v).ok()),
        };
        let Some(map) = parsed.as_ref().and_then(|v| v[key].as_object()) else {
            continue;
        };
        for (name, v) in map {
            let transport = if let Some(url) = v["url"].as_str() {
                McpTransport::Http {
                    url: url.into(),
                    oauth: false,
                }
            } else if let Some(command) = v["command"].as_str() {
                // Host argument lists can contain literal credentials. Require re-entry.
                McpTransport::Stdio {
                    command: command.into(),
                    args: vec![],
                }
            } else {
                continue;
            };
            let s = McpServer {
                name: name.clone(),
                source: Some(source),
                transport,
                providers: vec![],
                secret_names: vec![],
            };
            if valid(&s) && !out.iter().any(|a: &McpServer| a.name == s.name) {
                out.push(s);
            }
        }
    }
    out
}
pub async fn index() -> laravel::Result<Json<Vec<McpStatus>>> {
    let servers = {
        let _guard = EDIT.lock().await;
        if !file().exists() {
            write(&imported(&crate::home::user_home()))?;
        }
        read()?
    };
    let mut rows = vec![];
    for server in servers {
        let id = identity(&server);
        let default = if matches!(server.transport, McpTransport::Http { oauth: true, .. })
            && credential::<StoredCredentials>(id.clone(), "oauth", None)
                .await
                .ok()
                .flatten()
                .is_none()
        {
            McpState::SignInRequired
        } else {
            McpState::Unchecked
        };
        let status = STATUS.lock().await;
        let state = |p| {
            if server.providers.contains(&p) {
                status.get(&(id.clone(), p)).copied().unwrap_or(default)
            } else {
                McpState::Disabled
            }
        };
        rows.push(McpStatus {
            claude: state(Provider::Claude),
            codex: state(Provider::Codex),
            server,
        });
    }
    Ok(Json(rows))
}
fn failed() -> ApiError {
    ApiError::Conflict(
        "MCP settings could not be applied. Check the server and unlock the credential store."
            .into(),
    )
}
pub async fn change(request: Request) -> laravel::Result<NoContent> {
    let change: ChangeMcp = input::body(&request)?;
    crate::commands::once(change.command_id, async move {
        let _guard = EDIT.lock().await;
        apply(change.action).await.map_err(|_| failed())?;
        Ok(())
    })
    .await?;
    Ok(NoContent)
}
async fn apply(action: McpAction) -> anyhow::Result<()> {
    let _refresh = gateway::REFRESH.lock().await;
    let mut servers = read()?;
    let name = match &action {
        McpAction::Save { server, .. } => &server.name,
        McpAction::Remove { name }
        | McpAction::SignOut { name }
        | McpAction::FinishLogin { name, .. } => name,
    };
    let old = servers.iter().find(|s| s.name == *name).cloned();
    let prior = old.as_ref().map(identity);
    let mut erase = false;
    match action {
        McpAction::Save {
            mut server,
            secrets,
        } => {
            anyhow::ensure!(valid(&server), "Invalid server");
            let id = identity(&server);
            erase = prior.as_ref() != Some(&id);
            if let Some(values) = secrets {
                for (name, value) in &values {
                    match &server.transport {
                        McpTransport::Http { oauth, .. } => {
                            let header = axum::http::HeaderName::from_bytes(name.as_bytes())?;
                            anyhow::ensure!(
                                !matches!(
                                    header.as_str(),
                                    "host"
                                        | "content-length"
                                        | "transfer-encoding"
                                        | "connection"
                                        | "mcp-session-id"
                                        | "proxy-authorization"
                                ) && !(*oauth && header == "authorization"),
                                "Reserved header"
                            );
                            axum::http::HeaderValue::from_str(value)?;
                        }
                        McpTransport::Stdio { .. } => {
                            anyhow::ensure!(
                                !name.is_empty()
                                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                                    && !value.contains('\0'),
                                "Invalid environment setting"
                            );
                        }
                    }
                }
                server.secret_names = values.keys().cloned().collect();
                if !values.is_empty() || old.as_ref().is_some_and(|s| !s.secret_names.is_empty()) {
                    credential(id, "secrets", Some((!values.is_empty()).then_some(values))).await?;
                }
            } else {
                server.secret_names = old
                    .as_ref()
                    .filter(|_| !erase)
                    .map(|s| s.secret_names.clone())
                    .unwrap_or_default();
            }
            servers.retain(|s| s.name != server.name);
            servers.push(server);
        }
        McpAction::Remove { name } => {
            erase = true;
            servers.retain(|s| s.name != name);
        }
        McpAction::SignOut { .. } => {
            credential::<StoredCredentials>(prior.clone().ok_or_else(failed)?, "oauth", Some(None))
                .await?;
        }
        McpAction::FinishLogin { callback_url, .. } => {
            let id = prior.clone().ok_or_else(failed)?;
            let (at, mut state, store) = PENDING.lock().await.remove(&id).ok_or_else(failed)?;
            anyhow::ensure!(at.elapsed() < Duration::from_secs(600), "Login expired");
            state.handle_callback_url(&callback_url).await?;
            credential(
                id,
                "oauth",
                Some(Some(store.load().await?.ok_or_else(failed)?)),
            )
            .await?;
        }
    }
    if let Some(s) = old {
        let id = identity(&s);
        gateway::revoke(&id).await;
        PENDING.lock().await.remove(&id);
        STATUS.lock().await.retain(|(k, _), _| *k != id);
        if erase {
            if !s.secret_names.is_empty() {
                credential::<Secrets>(id.clone(), "secrets", Some(None)).await?;
            }
            if matches!(s.transport, McpTransport::Http { oauth: true, .. }) {
                credential::<StoredCredentials>(id, "oauth", Some(None)).await?;
            }
        }
    }
    write(&servers)
}
pub async fn login(Params(name): Params<String>) -> laravel::Result<Json<McpLogin>> {
    let server = read()?
        .into_iter()
        .find(|s| s.name == name && valid(s))
        .ok_or_else(failed)?;
    let McpTransport::Http { url, oauth: true } = &server.transport else {
        return Err(failed().into());
    };
    let mut manager = AuthorizationManager::new(url.as_str())
        .await
        .map_err(|_| failed())?;
    let store = InMemoryCredentialStore::new();
    manager.set_credential_store(store.clone());
    let mut state = OAuthState::Unauthorized(manager);
    state
        .start_authorization(
            AuthorizationRequest::new("http://127.0.0.1:1456/callback").with_client_name("Vekktor"),
        )
        .await
        .map_err(|_| failed())?;
    let authorization_url = state.get_authorization_url().await.map_err(|_| failed())?;
    PENDING
        .lock()
        .await
        .insert(identity(&server), (Instant::now(), state, store));
    Ok(Json(McpLogin { authorization_url }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imports_are_inactive_and_do_not_copy_credentials() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".claude.json"), r#"{"mcpServers":{"search":{"url":"https://example.com","headers":{"Authorization":"sensitive"}},"bad":{"url":"https://example.com/?key=sensitive"},"vekktor":{"command":"fake"}}}"#).unwrap();
        std::fs::create_dir(home.path().join(".codex")).unwrap();
        std::fs::write(
            home.path().join(".codex/config.toml"),
            "[mcp_servers.files]\ncommand='ls'\nargs=['sensitive']\n",
        )
        .unwrap();
        let rows = imported(home.path());
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|s| s.providers.is_empty()));
        assert!(!serde_json::to_string(&rows).unwrap().contains("sensitive"));
    }
}
