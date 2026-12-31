pub mod commands;
pub mod launcher;
pub mod runner_list;
mod sse;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod tokio_bridge;

use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use futures::future::{BoxFuture, Either};
use futures::{AsyncReadExt as _, StreamExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AppContext as _, AsyncApp, Context, Entity, Task, WeakEntity, Window};
use http_client::http::header::CONTENT_TYPE;
use http_client::http::{HeaderMap, HeaderValue, Method, StatusCode};
use http_client::{AsyncBody, HttpClient, Request, Url};
use protocol::{
    AttachmentId, CommandError, ErrorCode, PROTOCOL_HEADER, PROTOCOL_VERSION, Pair, Snapshot,
    StreamFrame, ThreadId,
};
use serde::de::DeserializeOwned;
use ulid::Ulid;

pub use commands::Command;
pub use store::{RunnerStore, StoreEvent, Transcript};

use crate::commands::{GetMessages, GetSnapshot, PairWith};
use crate::sse::SseItem;

/// Two missed 15 s pings.
pub const PING_TIMEOUT: Duration = Duration::from_secs(30);
/// Launch plus SSH tunnel readiness.
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(90);
/// After this many failed attempts in a row the runner shows as offline; it keeps retrying.
pub const MAX_RECONNECT_ATTEMPTS: u32 = 5;

/// Installs the tokio runtime and an HTTP client that runs on it.
pub fn init(cx: &mut App) {
    tokio_bridge::init(cx);
    let http = {
        // reqwest picks up the current tokio handle, so requests run on the bridge
        // runtime instead of a private one.
        let _guard = tokio_bridge::handle(cx).enter();
        reqwest_client::ReqwestClient::user_agent("vekktor").expect("could not start HTTP client")
    };
    cx.set_http_client(Arc::new(http));
}

/// Runs the command in the background; a failure shows as an error notification.
pub fn send<C: Command + 'static>(
    runner: &Entity<Runner>,
    command: C,
    window: &mut Window,
    cx: &mut App,
) where
    C::Response: Send + 'static,
{
    let request = runner.update(cx, |runner, cx| runner.send(command, cx));
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = request.await {
                // the window may have closed while the command ran
                cx.update(|window, cx| {
                    window.push_notification(Notification::error(error.user_message()), cx)
                })
                .ok();
            }
        })
        .detach();
}

/// Shown when the runner's daemon speaks another protocol version.
pub fn incompatible_message(daemon: u32) -> String {
    format!(
        "This runner speaks protocol {daemon} and this app speaks {PROTOCOL_VERSION}. Run `vktr update` on the runner."
    )
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunnerConfig {
    pub id: Ulid,
    pub name: String,
    pub kind: RunnerKind,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerKind {
    Local,
    Ssh { target: String },
}

/// Where a launched daemon listens on this machine. For an SSH runner `port` is the
/// local end of `tunnel`, which closes when the endpoint is dropped.
pub struct Endpoint {
    pub port: u16,
    pub tunnel: Option<smol::process::Child>,
}

impl Endpoint {
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/api", self.port)
    }
}

pub trait Connector: Send + Sync + 'static {
    /// Starts the daemon, or adopts the one already running.
    fn launch(&self) -> BoxFuture<'static, anyhow::Result<Endpoint>>;
    /// A one-time token for `POST /pair`.
    fn pairing_token(&self, endpoint: &Endpoint) -> BoxFuture<'static, anyhow::Result<String>>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConnectionState {
    #[default]
    Connecting,
    Connected,
    Reconnecting {
        attempt: u32,
    },
    Offline(String),
    /// The daemon speaks another protocol version; no retry until `Runner::connect`.
    Incompatible {
        daemon: u32,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("runner is not connected")]
    Offline,
    #[error("{}", .0.message)]
    Api(CommandError),
    #[error("daemon speaks protocol version {daemon}")]
    Incompatible { daemon: u32 },
    #[error(transparent)]
    Transport(anyhow::Error),
}

impl ClientError {
    // transport and API messages may contain URLs or response bodies
    pub fn log_kind(&self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Api(_) => "api",
            Self::Incompatible { .. } => "incompatible",
            Self::Transport(_) => "transport",
        }
    }

    /// The text a view shows when a command fails.
    pub fn user_message(&self) -> String {
        match self {
            ClientError::Api(error) => error.message.clone(),
            ClientError::Offline => "The runner is offline.".into(),
            ClientError::Incompatible { daemon } => incompatible_message(*daemon),
            ClientError::Transport(error) => error.to_string(),
        }
    }
}

pub struct Runner {
    config: RunnerConfig,
    connector: Arc<dyn Connector>,
    http: Arc<dyn HttpClient>,
    store: Entity<RunnerStore>,
    state: ConnectionState,
    endpoint: Option<Arc<Endpoint>>,
    token: Option<String>,
    keychain_read: bool,
    _connection: Option<Task<()>>,
}

impl Runner {
    pub fn new(
        config: RunnerConfig,
        connector: Arc<dyn Connector>,
        http: Arc<dyn HttpClient>,
        cx: &mut Context<Runner>,
    ) -> Runner {
        Runner {
            config,
            connector,
            http,
            store: cx.new(|_| RunnerStore::default()),
            state: ConnectionState::default(),
            endpoint: None,
            token: None,
            keychain_read: false,
            _connection: None,
        }
    }

    pub fn canvas_url(&self, id: protocol::ThreadId, key: &str) -> Option<String> {
        if key.len() != 48 || !key.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        Some(format!(
            "{}/canvas/{}/{key}",
            self.endpoint.as_ref()?.base_url(),
            id.0
        ))
    }

    pub fn config(&self) -> &RunnerConfig {
        &self.config
    }

    pub fn store(&self) -> Entity<RunnerStore> {
        self.store.clone()
    }

    pub fn state(&self) -> ConnectionState {
        self.state.clone()
    }

    /// Starts the connection loop, or restarts it: replacing `_connection` drops (cancels)
    /// the old loop.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.endpoint = None;
        self.set_state(ConnectionState::Connecting, cx);
        self._connection = Some(cx.spawn(async move |this, cx| run_connection(this, cx).await));
    }

    pub fn send<C: Command>(
        &self,
        command: C,
        cx: &mut App,
    ) -> Task<Result<C::Response, ClientError>>
    where
        C::Response: Send + 'static,
    {
        let (ConnectionState::Connected, Some(endpoint), Some(token)) =
            (&self.state, &self.endpoint, &self.token)
        else {
            return Task::ready(Err(ClientError::Offline));
        };
        let request = build_request(&endpoint.base_url(), Some(token), &command);
        let http = self.http.clone();
        cx.background_spawn(async move { execute::<C::Response>(http.as_ref(), request?).await })
    }

    /// The stored bytes of an attachment, as uploaded.
    pub fn fetch_attachment(
        &self,
        id: AttachmentId,
        cx: &mut App,
    ) -> Task<Result<Vec<u8>, ClientError>> {
        let (ConnectionState::Connected, Some(endpoint), Some(token)) =
            (&self.state, &self.endpoint, &self.token)
        else {
            return Task::ready(Err(ClientError::Offline));
        };
        let request = raw_request(
            Method::GET,
            &format!("{}/attachments/{}", endpoint.base_url(), id.0),
            Some(token),
            AsyncBody::empty(),
        );
        let http = self.http.clone();
        cx.background_spawn(async move { execute_bytes(http.as_ref(), request?).await })
    }

    /// Stores a file for a message on `thread_id`, before or after the thread exists. The
    /// body is the raw bytes; the daemon types the file by `mime`.
    pub fn upload_attachment(
        &self,
        thread_id: ThreadId,
        name: String,
        mime: String,
        bytes: Vec<u8>,
        cx: &mut App,
    ) -> Task<Result<protocol::Attachment, ClientError>> {
        let (ConnectionState::Connected, Some(endpoint), Some(token)) =
            (&self.state, &self.endpoint, &self.token)
        else {
            return Task::ready(Err(ClientError::Offline));
        };
        let query = protocol::UploadAttachment { thread_id, name };
        let request = Url::parse(&format!("{}/attachments", endpoint.base_url()))
            .map_err(|error| ClientError::Transport(error.into()))
            .and_then(|mut url| {
                url.query_pairs_mut()
                    .append_pair("thread_id", &query.thread_id.0.to_string())
                    .append_pair("name", &query.name);
                raw_request(Method::POST, url.as_str(), Some(token), bytes.into())
            })
            .and_then(|mut request| {
                let mime = HeaderValue::from_str(&mime)
                    .map_err(|error| ClientError::Transport(error.into()))?;
                request.headers_mut().insert(CONTENT_TYPE, mime);
                Ok(request)
            });
        let http = self.http.clone();
        cx.background_spawn(async move { execute(http.as_ref(), request?).await })
    }

    /// Loads a thread's first page, or the page before its oldest loaded message. Does
    /// nothing while a load is running or when there is nothing older; never retries on
    /// its own.
    pub fn load_older(
        &self,
        thread: ThreadId,
        cx: &mut Context<Runner>,
    ) -> Task<Result<(), ClientError>> {
        let store = self.store.clone();
        let (before, loaded) = match store.read(cx).transcript(thread) {
            Some(transcript) if transcript.loading_older || !transcript.has_more => {
                return Task::ready(Ok(()));
            }
            Some(transcript) => (
                transcript.messages.first().map(|message| message.id),
                Some(transcript.generation),
            ),
            None => (None, None),
        };
        let request = self.send(
            GetMessages {
                thread_id: thread,
                before,
            },
            cx,
        );
        let generation = match loaded {
            None => store.update(cx, |store, cx| {
                cx.notify();
                store.start_transcript(thread)
            }),
            Some(generation) => {
                set_loading_older(&store, thread, true, cx);
                generation
            }
        };
        let first_page = loaded.is_none();
        cx.spawn(async move |_, cx| {
            let result = request.await;
            store.update(cx, |store, cx| {
                // a refetch dropped the transcript this page was asked for; merging it into
                // the new one would leave a gap between it and the new page one
                if store
                    .transcript(thread)
                    .is_none_or(|transcript| transcript.generation != generation)
                {
                    return;
                }
                match &result {
                    Ok(page) => store.apply_page(thread, page.clone(), cx),
                    Err(_) if first_page => store.drop_transcript(thread),
                    Err(_) => {}
                }
                if let Some(transcript) = store.transcript_mut(thread) {
                    transcript.loading_older = false;
                    // a failed page leaves rows held for it; the next page is newer than them
                    transcript.pending.clear();
                }
                cx.notify();
            });
            result.map(|_| ())
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_state_for_test(&mut self, state: ConnectionState, cx: &mut Context<Self>) {
        self.set_state(state, cx);
    }

    fn set_state(&mut self, state: ConnectionState, cx: &mut Context<Self>) {
        self.state = state.clone();
        self.store
            .update(cx, |store, cx| store.set_connection(state, cx));
        cx.notify();
    }
}

fn set_loading_older(store: &Entity<RunnerStore>, thread: ThreadId, loading: bool, cx: &mut App) {
    store.update(cx, |store, cx| {
        if let Some(transcript) = store.transcript_mut(thread) {
            transcript.loading_older = loading;
            cx.notify();
        }
    });
}

fn build_request<C: Command>(
    base: &str,
    token: Option<&str>,
    command: &C,
) -> Result<Request<AsyncBody>, ClientError> {
    let body = if C::METHOD == Method::GET {
        AsyncBody::empty()
    } else {
        serde_json::to_vec(command)
            .map_err(|error| ClientError::Transport(error.into()))?
            .into()
    };
    raw_request(C::METHOD, &format!("{base}{}", command.path()), token, body)
}

fn raw_request(
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: AsyncBody,
) -> Result<Request<AsyncBody>, ClientError> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string());
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder
        .body(body)
        .map_err(|error| ClientError::Transport(error.into()))
}

async fn execute<R: DeserializeOwned>(
    http: &dyn HttpClient,
    request: Request<AsyncBody>,
) -> Result<R, ClientError> {
    let bytes = execute_bytes(http, request).await?;
    // `204 No Content` decodes as JSON `null`, which every write response ignores.
    let bytes = if bytes.is_empty() {
        b"null".to_vec()
    } else {
        bytes
    };
    serde_json::from_slice(&bytes).map_err(|error| ClientError::Transport(error.into()))
}

async fn execute_bytes(
    http: &dyn HttpClient,
    request: Request<AsyncBody>,
) -> Result<Vec<u8>, ClientError> {
    let response = http.send(request).await.map_err(ClientError::Transport)?;
    let status = response.status();
    let headers = response.headers().clone();
    let mut bytes = Vec::new();
    response
        .into_body()
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| ClientError::Transport(error.into()))?;
    if status.is_success() {
        return Ok(bytes);
    }
    Err(error_from(status, &headers, &bytes))
}

/// The one mapping for a non-2xx answer. A `version_mismatch` carries the daemon's own
/// version in the protocol header.
fn error_from(status: StatusCode, headers: &HeaderMap, bytes: &[u8]) -> ClientError {
    match serde_json::from_slice::<CommandError>(bytes) {
        Ok(error) if error.code == ErrorCode::VersionMismatch => {
            match headers
                .get(PROTOCOL_HEADER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u32>().ok())
            {
                Some(daemon) => ClientError::Incompatible { daemon },
                None => ClientError::Api(error),
            }
        }
        Ok(error) => ClientError::Api(error),
        Err(_) => ClientError::Transport(anyhow!("HTTP {status}")),
    }
}

enum Ended {
    StreamDropped,
}

async fn run_connection(this: WeakEntity<Runner>, cx: &mut AsyncApp) {
    let mut attempt = 0u32;
    loop {
        let (error, kind) = match connect_once(&this, cx).await {
            Ok(Ended::StreamDropped) => {
                attempt = 0;
                ("the change stream stopped".to_string(), "stream stopped")
            }
            Err(error) => match error.downcast_ref::<ClientError>() {
                // Any request may meet the mismatch first: `POST /pair` on a fresh runner,
                // the snapshot, or the stream on resume. Refused for good; the user
                // retries with `Runner::connect` after updating the daemon.
                Some(ClientError::Incompatible { daemon }) => {
                    set_state(&this, ConnectionState::Incompatible { daemon: *daemon }, cx);
                    return;
                }
                Some(ClientError::Api(api)) if api.code == ErrorCode::Unauthorized => {
                    // The session is gone (a reset daemon); pair again on the next attempt.
                    if forget_token(&this, cx).await.is_err() {
                        return;
                    }
                    (format!("{error:#}"), "unauthorized")
                }
                other => (
                    format!("{error:#}"),
                    other.map_or("connection", ClientError::log_kind),
                ),
            },
        };
        log::warn!(
            attempt = attempt + 1, error = kind; "lost runner connection"
        );
        attempt += 1;
        let state = if attempt > MAX_RECONNECT_ATTEMPTS {
            ConnectionState::Offline(error)
        } else {
            ConnectionState::Reconnecting { attempt }
        };
        set_state(&this, state, cx);
        if this.update(cx, |runner, _| runner.endpoint = None).is_err() {
            return;
        }
        cx.background_executor().timer(backoff(attempt)).await;
    }
}

/// 1 s, 2 s, 4 s, 8 s, 16 s, then every 30 s.
fn backoff(attempt: u32) -> Duration {
    Duration::from_secs((1u64 << attempt.saturating_sub(1).min(5)).min(30))
}

fn set_state(this: &WeakEntity<Runner>, state: ConnectionState, cx: &mut AsyncApp) {
    this.update(cx, |runner, cx| runner.set_state(state, cx))
        .ok();
}

/// One launch, pair, snapshot and stream; returns when the stream ends. Every
/// `ClientError` is returned inside the `anyhow::Error` so `run_connection` can read it.
async fn connect_once(this: &WeakEntity<Runner>, cx: &mut AsyncApp) -> anyhow::Result<Ended> {
    let (connector, http, store) = this.read_with(cx, |runner, _| {
        (
            runner.connector.clone(),
            runner.http.clone(),
            runner.store.clone(),
        )
    })?;

    let launch = connector.launch();
    let timeout = cx.background_executor().timer(LAUNCH_TIMEOUT);
    let endpoint = match futures::future::select(launch, timeout).await {
        Either::Left((endpoint, _)) => Arc::new(endpoint?),
        Either::Right(_) => anyhow::bail!("launch timed out after {}s", LAUNCH_TIMEOUT.as_secs()),
    };
    this.update(cx, |runner, _| runner.endpoint = Some(endpoint.clone()))?;

    let mut token = ensure_token(this, connector.as_ref(), http.as_ref(), &endpoint, cx).await?;
    if store.read_with(cx, |store, _| store.sequence()) == 0 {
        let snapshot = match fetch_snapshot(http.as_ref(), &endpoint, &token).await {
            Err(ClientError::Api(error)) if error.code == ErrorCode::Unauthorized => {
                forget_token(this, cx).await?;
                token =
                    ensure_token(this, connector.as_ref(), http.as_ref(), &endpoint, cx).await?;
                fetch_snapshot(http.as_ref(), &endpoint, &token).await?
            }
            result => result?,
        };
        store.update(cx, |store, cx| store.apply_snapshot(snapshot, cx));
    }

    loop {
        let after = store.read_with(cx, |store, _| store.sequence());
        let response = http.send(stream_request(&endpoint, &token, after)?).await?;
        if !response.status().is_success() {
            let (status, headers) = (response.status(), response.headers().clone());
            let mut bytes = Vec::new();
            response.into_body().read_to_end(&mut bytes).await?;
            return Err(error_from(status, &headers, &bytes).into());
        }
        set_state(this, ConnectionState::Connected, cx);
        let mut items = sse::frames(futures::io::BufReader::new(response.into_body()));
        loop {
            let next = items.next();
            let timeout = cx.background_executor().timer(PING_TIMEOUT);
            match futures::future::select(next, timeout).await {
                Either::Right(_) | Either::Left((None, _)) => return Ok(Ended::StreamDropped),
                Either::Left((Some(Err(error)), _)) => return Err(error),
                Either::Left((
                    Some(Ok(SseItem::Frame(StreamFrame::ToolProgress { id, progress }))),
                    _,
                )) => {
                    store.update(cx, |store, cx| store.tool_progress(id, progress, cx));
                }
                Either::Left((Some(Ok(SseItem::Frame(StreamFrame::Change(change)))), _)) => {
                    store.update(cx, |store, cx| store.apply_change(change, cx));
                }
                Either::Left((Some(Ok(SseItem::Frame(StreamFrame::SnapshotRequired))), _)) => {
                    let snapshot = fetch_snapshot(http.as_ref(), &endpoint, &token).await?;
                    store.update(cx, |store, cx| store.apply_snapshot(snapshot, cx));
                    // Reopen after the new sequence.
                    break;
                }
                Either::Left((Some(Ok(SseItem::Ping | SseItem::Other)), _)) => {}
            }
        }
    }
}

/// The session token kept in memory, else the one stored in the keychain by an earlier run
/// (read once per `Runner`, so a rejected token is never read back), else a new one from
/// pairing.
async fn ensure_token(
    this: &WeakEntity<Runner>,
    connector: &dyn Connector,
    http: &dyn HttpClient,
    endpoint: &Endpoint,
    cx: &mut AsyncApp,
) -> anyhow::Result<String> {
    let (token, url, first_read) = this.update(cx, |runner, _| {
        (
            runner.token.clone(),
            launcher::credential_url(runner.config.id),
            !std::mem::replace(&mut runner.keychain_read, true),
        )
    })?;
    if let Some(token) = token {
        return Ok(token);
    }
    if first_read && let Some(token) = stored_token(&url, cx).await {
        this.update(cx, |runner, _| runner.token = Some(token.clone()))?;
        return Ok(token);
    }
    let pairing = connector.pairing_token(endpoint).await?;
    let command = PairWith {
        body: Pair {
            token: pairing,
            label: pair_label(),
        },
    };
    let request = build_request(&endpoint.base_url(), None, &command)?;
    let session = execute::<protocol::PairResponse>(http, request)
        .await?
        .session_token;
    this.update(cx, |runner, _| runner.token = Some(session.clone()))?;
    // the session works without the keychain; it only spares pairing on the next start
    if let Err(error) = cx
        .update(|cx| cx.write_credentials(&url, "session", session.as_bytes()))
        .await
    {
        log::warn!(error:? = error.downcast_ref::<std::io::Error>().map(std::io::Error::kind); "failed to store session token");
    }
    Ok(session)
}

async fn stored_token(url: &str, cx: &mut AsyncApp) -> Option<String> {
    match cx.update(|cx| cx.read_credentials(url)).await {
        Ok(Some((_, bytes))) => String::from_utf8(bytes).ok(),
        Ok(None) => None,
        Err(error) => {
            log::warn!(error:? = error.downcast_ref::<std::io::Error>().map(std::io::Error::kind); "failed to read session token");
            None
        }
    }
}

/// The daemon rejected the session (a reset daemon); drop it here and in the keychain so
/// the next attempt pairs again.
async fn forget_token(this: &WeakEntity<Runner>, cx: &mut AsyncApp) -> anyhow::Result<()> {
    let url = this.update(cx, |runner, _| {
        runner.token = None;
        launcher::credential_url(runner.config.id)
    })?;
    if let Err(error) = cx.update(|cx| cx.delete_credentials(&url)).await {
        log::warn!(error:? = error.downcast_ref::<std::io::Error>().map(std::io::Error::kind); "failed to delete session token");
    }
    Ok(())
}

/// Shown wherever the daemon lists its sessions.
fn pair_label() -> String {
    match std::env::var("HOSTNAME") {
        Ok(hostname) if !hostname.is_empty() => format!("Vekktor on {hostname}"),
        _ => "Vekktor".to_string(),
    }
}

async fn fetch_snapshot(
    http: &dyn HttpClient,
    endpoint: &Endpoint,
    token: &str,
) -> Result<Snapshot, ClientError> {
    let request = build_request(&endpoint.base_url(), Some(token), &GetSnapshot)?;
    let snapshot: Snapshot = execute(http, request).await?;
    if snapshot.protocol_version != PROTOCOL_VERSION {
        return Err(ClientError::Incompatible {
            daemon: snapshot.protocol_version,
        });
    }
    Ok(snapshot)
}

fn stream_request(
    endpoint: &Endpoint,
    token: &str,
    after: i64,
) -> Result<Request<AsyncBody>, ClientError> {
    Request::builder()
        .method(Method::GET)
        .uri(format!(
            "{}/changes/stream?after={after}",
            endpoint.base_url()
        ))
        .header("accept", "text/event-stream")
        .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string())
        .header("authorization", format!("Bearer {token}"))
        .body(AsyncBody::empty())
        .map_err(|error| ClientError::Transport(error.into()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::anyhow;
    use gpui_kit::{Entity, TestAppContext};
    use protocol::{PROTOCOL_HEADER, PROTOCOL_VERSION};
    use ulid::Ulid;

    use super::*;
    use crate::test_support::{
        FakeConnector, FakeDaemon, connect, contracts_dir, sample, sample_changes, sample_value,
        sse_change, test_config,
    };

    const THREAD: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    fn state(runner: &Entity<Runner>, cx: &mut TestAppContext) -> ConnectionState {
        runner.read_with(cx, |runner, _| runner.state())
    }

    fn stream_requests(daemon: &FakeDaemon) -> Vec<String> {
        daemon
            .requests()
            .into_iter()
            .map(|request| request.0)
            .filter(|key| key.starts_with("GET /api/changes/stream"))
            .collect()
    }

    fn version_mismatch() -> serde_json::Value {
        let mut error = sample_value("command-error.json");
        error["code"] = serde_json::json!("version_mismatch");
        error
    }

    #[gpui_kit::test]
    async fn read_file_decodes_the_file_content_sample(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        daemon.respond(
            &format!("GET /api/threads/{THREAD}/file?path=src%2Fmain.rs"),
            200,
            sample_value("file-content.json"),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        let thread_id = protocol::ThreadId(THREAD.parse().unwrap());
        let file = runner
            .update(cx, |runner, cx| {
                runner.send(
                    commands::ReadFile {
                        thread_id,
                        path: "src/main.rs".into(),
                    },
                    cx,
                )
            })
            .await
            .expect("file");
        assert_eq!(file, sample::<protocol::FileContent>("file-content.json"));
    }

    #[gpui_kit::test]
    async fn send_posts_the_body_with_the_session_token(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        daemon.respond(
            &format!("POST /api/threads/{THREAD}/interrupt"),
            204,
            serde_json::Value::Null,
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        assert!(matches!(state(&runner, cx), ConnectionState::Connected));

        let thread_id = protocol::ThreadId(THREAD.parse().unwrap());
        let result = runner
            .update(cx, |runner, cx| {
                runner.send(commands::Interrupt::new(thread_id), cx)
            })
            .await;
        assert!(result.is_ok());
        let session = sample::<protocol::PairResponse>("pair-response.json").session_token;
        let (_, auth, body) = daemon
            .requests()
            .into_iter()
            .find(|request| request.0.ends_with("/interrupt"))
            .unwrap();
        assert_eq!(auth, Some(format!("Bearer {session}")));
        assert!(serde_json::from_slice::<protocol::CommandOnly>(&body).is_ok());
        let pair: protocol::Pair = serde_json::from_slice(
            &daemon
                .requests()
                .into_iter()
                .find(|request| request.0 == "POST /api/pair")
                .unwrap()
                .2,
        )
        .unwrap();
        assert_eq!(pair.token, "pairing");
    }

    #[gpui_kit::test]
    async fn fetch_attachment_returns_the_stored_bytes(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        let present = protocol::AttachmentId(Ulid::new());
        let missing = protocol::AttachmentId(Ulid::new());
        daemon.respond_bytes(
            &format!("GET /api/attachments/{}", present.0),
            200,
            "image/png",
            b"png bytes".to_vec(),
        );
        daemon.respond(
            &format!("GET /api/attachments/{}", missing.0),
            404,
            sample_value("command-error.json"),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        let bytes = runner
            .update(cx, |runner, cx| runner.fetch_attachment(present, cx))
            .await
            .unwrap();
        assert_eq!(bytes, b"png bytes");
        let session = sample::<protocol::PairResponse>("pair-response.json").session_token;
        let (_, auth, _) = daemon
            .requests()
            .into_iter()
            .find(|request| request.0.ends_with(&present.0.to_string()))
            .unwrap();
        assert_eq!(auth, Some(format!("Bearer {session}")));
        let error = runner
            .update(cx, |runner, cx| runner.fetch_attachment(missing, cx))
            .await;
        let expected: protocol::CommandError = sample("command-error.json");
        assert!(matches!(error, Err(ClientError::Api(error)) if error == expected));
    }

    #[gpui_kit::test]
    async fn upload_sends_raw_bytes_with_name_and_mime(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        let query: protocol::UploadAttachment = sample("upload-attachment.json");
        let stored = sample_value("change-attachment.json")["row"]["row"].clone();
        let name = "my notes & plan.md";
        let key = format!(
            "POST /api/attachments?thread_id={}&name=my+notes+%26+plan.md",
            query.thread_id.0
        );
        daemon.respond(&key, 201, stored.clone());
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        let attachment = runner
            .update(cx, |runner, cx| {
                runner.upload_attachment(
                    query.thread_id,
                    name.into(),
                    "text/markdown".into(),
                    b"# plan".to_vec(),
                    cx,
                )
            })
            .await
            .unwrap();
        assert_eq!(attachment, serde_json::from_value(stored).unwrap());
        let (path, _, body) = daemon
            .requests()
            .into_iter()
            .find(|request| request.0 == key)
            .expect("the upload reached the daemon with an encoded name");
        assert_eq!(body, b"# plan");
        assert!(
            daemon
                .content_types()
                .contains(&(key.clone(), Some("text/markdown".into())))
        );
        // the query decodes back to the request shape the daemon reads
        let url = Url::parse(&format!("http://runner{}", &path["POST ".len()..])).unwrap();
        let pairs: serde_json::Map<String, serde_json::Value> = url
            .query_pairs()
            .into_owned()
            .map(|(key, value)| (key, serde_json::Value::String(value)))
            .collect();
        let sent: protocol::UploadAttachment =
            serde_json::from_value(serde_json::Value::Object(pairs))
                .expect("the query decodes as the daemon's UploadAttachment");
        assert_eq!(
            sent,
            protocol::UploadAttachment {
                name: name.into(),
                ..query
            }
        );
    }

    #[gpui_kit::test]
    async fn api_errors_decode_as_command_errors(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        daemon.respond(
            &format!("POST /api/threads/{THREAD}/interrupt"),
            409,
            sample_value("command-error.json"),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        let thread_id = protocol::ThreadId(THREAD.parse().unwrap());
        let result = runner
            .update(cx, |runner, cx| {
                runner.send(commands::Interrupt::new(thread_id), cx)
            })
            .await;
        let expected: protocol::CommandError = sample("command-error.json");
        assert!(matches!(result, Err(ClientError::Api(error)) if error == expected));
    }

    #[gpui_kit::test]
    async fn commands_fail_immediately_while_not_connected(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::new();
        let runner =
            cx.new(|cx| Runner::new(test_config(), FakeConnector::never(), daemon.client(), cx));
        let result = runner
            .update(cx, |runner, cx| {
                runner.send(
                    commands::Interrupt::new(protocol::ThreadId(Ulid::nil())),
                    cx,
                )
            })
            .await;
        assert!(matches!(result, Err(ClientError::Offline)));
        assert!(daemon.requests().is_empty());
    }

    /// A daemon on another protocol version refuses with 409 and its own version in the
    /// header; the client decodes that as `Incompatible`, whatever the request.
    #[gpui_kit::test]
    async fn a_version_mismatch_on_a_command_decodes_as_incompatible(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        daemon.respond_with_header(
            &format!("POST /api/threads/{THREAD}/interrupt"),
            409,
            version_mismatch(),
            (PROTOCOL_HEADER, (PROTOCOL_VERSION + 1).to_string()),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        let thread_id = protocol::ThreadId(THREAD.parse().unwrap());
        let result = runner
            .update(cx, |runner, cx| {
                runner.send(commands::Interrupt::new(thread_id), cx)
            })
            .await;
        assert!(
            matches!(result, Err(ClientError::Incompatible { daemon }) if daemon == PROTOCOL_VERSION + 1)
        );
    }

    #[gpui_kit::test]
    async fn dropped_stream_reconnects_and_resumes_after_the_last_sequence(
        cx: &mut TestAppContext,
    ) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let first = daemon.open_stream();
        let connector = FakeConnector::with(vec![Ok(4000), Ok(4000)], vec!["pairing".into()]);
        let runner = connect(&daemon, connector.clone(), cx);
        let changes = sample_changes(snapshot.sequence);
        assert!(
            changes.len() >= 3,
            "resume needs at least three change samples"
        );
        for change in &changes[..2] {
            first.unbounded_send(sse_change(change)).unwrap();
        }
        cx.run_until_parked();

        let second = daemon.open_stream();
        drop(first);
        cx.run_until_parked();
        assert!(matches!(
            state(&runner, cx),
            ConnectionState::Reconnecting { attempt: 1 }
        ));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();

        assert_eq!(
            connector.launch_count(),
            2,
            "reconnect runs launch again; vktr launch adopts the daemon"
        );
        assert_eq!(
            stream_requests(&daemon)[1],
            format!("GET /api/changes/stream?after={}", changes[1].sequence)
        );
        assert_eq!(
            daemon
                .requests()
                .iter()
                .filter(|request| request.0 == "GET /api/snapshot")
                .count(),
            1,
            "resume does not refetch"
        );
        for change in &changes[2..] {
            second.unbounded_send(sse_change(change)).unwrap();
        }
        cx.run_until_parked();
        assert!(matches!(state(&runner, cx), ConnectionState::Connected));
        runner.read_with(cx, |runner, cx| {
            assert_eq!(
                runner.store().read(cx).sequence(),
                changes.last().unwrap().sequence
            )
        });
    }

    #[gpui_kit::test]
    async fn two_missed_pings_trigger_reconnect(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        cx.executor().advance_clock(Duration::from_secs(20));
        // A ping resets the window.
        stream.unbounded_send(":\n\n".into()).unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(29));
        cx.run_until_parked();
        assert!(matches!(state(&runner, cx), ConnectionState::Connected));
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(matches!(
            state(&runner, cx),
            ConnectionState::Reconnecting { attempt: 1 }
        ));
    }

    #[gpui_kit::test]
    async fn snapshot_required_refetches_and_reopens_after_the_new_sequence(
        cx: &mut TestAppContext,
    ) {
        let mut later = sample_value("snapshot.json");
        let later_sequence = later["sequence"].as_i64().unwrap() + 500;
        later["sequence"] = serde_json::json!(later_sequence);
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let first = daemon.open_stream();
        let _second = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        daemon.respond("GET /api/snapshot", 200, later);
        // The recorded producer body.
        first
            .unbounded_send(
                std::fs::read_to_string(contracts_dir().join("snapshot-required.sse")).unwrap(),
            )
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            daemon
                .requests()
                .iter()
                .filter(|request| request.0 == "GET /api/snapshot")
                .count(),
            2
        );
        assert_eq!(
            stream_requests(&daemon)[1],
            format!("GET /api/changes/stream?after={later_sequence}")
        );
        assert!(matches!(state(&runner, cx), ConnectionState::Connected));
    }

    #[gpui_kit::test]
    async fn repeated_failure_ends_offline(cx: &mut TestAppContext) {
        let refused = || {
            Err(anyhow!(
                "ssh: connect to host lab port 22: Connection refused"
            ))
        };
        let connector = FakeConnector::with(
            (0..=MAX_RECONNECT_ATTEMPTS).map(|_| refused()).collect(),
            Vec::new(),
        );
        let runner = connect(&FakeDaemon::new(), connector, cx);
        for attempt in 1..=MAX_RECONNECT_ATTEMPTS {
            assert!(
                matches!(state(&runner, cx), ConnectionState::Reconnecting { attempt: a } if a == attempt)
            );
            cx.executor().advance_clock(backoff(attempt));
            cx.run_until_parked();
        }
        assert!(
            matches!(state(&runner, cx), ConnectionState::Offline(message) if message.contains("Connection refused"))
        );
    }

    /// On a first attach the daemon's protocol check answers the very first request —
    /// `POST /pair` — with 409, so the refusal must come from there, not from the
    /// snapshot. After `vktr update` the banner's retry reconnects.
    #[gpui_kit::test]
    async fn a_daemon_on_another_protocol_version_is_refused_at_pairing_then_retried(
        cx: &mut TestAppContext,
    ) {
        let daemon = FakeDaemon::new();
        daemon.respond_with_header(
            "POST /api/pair",
            409,
            version_mismatch(),
            (PROTOCOL_HEADER, (PROTOCOL_VERSION + 1).to_string()),
        );
        let connector = FakeConnector::with(
            vec![Ok(4000), Ok(4000)],
            vec!["first".into(), "second".into()],
        );
        let runner = connect(&daemon, connector.clone(), cx);
        assert!(
            matches!(state(&runner, cx), ConnectionState::Incompatible { daemon } if daemon == PROTOCOL_VERSION + 1)
        );
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(
            connector.launch_count(),
            1,
            "a refusal does not retry on its own"
        );

        // The user ran `vktr update`: the daemon now pairs (an exact-key answer wins over
        // the prefix).
        daemon.respond("POST /api/pair", 200, sample_value("pair-response.json"));
        daemon.respond("GET /api/snapshot", 200, sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        runner.update(cx, |runner, cx| runner.connect(cx));
        cx.run_until_parked();
        assert!(matches!(state(&runner, cx), ConnectionState::Connected));
        assert_eq!(connector.launch_count(), 2);
    }

    /// The snapshot's own `protocol_version` is checked too (a proxy, or a daemon that
    /// skipped the header check).
    #[gpui_kit::test]
    async fn a_snapshot_on_another_protocol_version_is_refused(cx: &mut TestAppContext) {
        let mut snapshot = sample_value("snapshot.json");
        snapshot["protocol_version"] = serde_json::json!(PROTOCOL_VERSION + 1);
        let daemon = FakeDaemon::paired_with(snapshot);
        let connector = FakeConnector::with(vec![Ok(4000), Ok(4000)], vec!["pairing".into()]);
        let runner = connect(&daemon, connector.clone(), cx);
        assert!(
            matches!(state(&runner, cx), ConnectionState::Incompatible { daemon } if daemon == PROTOCOL_VERSION + 1)
        );
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(connector.launch_count(), 1, "a refusal does not retry");
    }

    #[gpui_kit::test]
    async fn version_mismatch_on_resume_is_refused(cx: &mut TestAppContext) {
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let first = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000), Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        daemon.respond_with_header(
            "GET /api/changes/stream?after=",
            409,
            version_mismatch(),
            (PROTOCOL_HEADER, (PROTOCOL_VERSION + 1).to_string()),
        );
        drop(first);
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(
            matches!(state(&runner, cx), ConnectionState::Incompatible { daemon } if daemon == PROTOCOL_VERSION + 1)
        );
    }

    fn older_page(first: protocol::MessageId) -> serde_json::Value {
        let mut page = sample_value("message-page.json");
        let timestamp = first.0.timestamp_ms() - 1_000;
        for (ix, message) in page["messages"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            message["id"] = serde_json::json!(Ulid::from_parts(timestamp, ix as u128).to_string());
        }
        for field in [
            "tool_events",
            "tasks",
            "attachments",
            "checklist_tasks",
            "checklist_agent_runs",
        ] {
            page[field] = serde_json::json!([]);
        }
        page["checklist"] = serde_json::Value::Null;
        page["has_more"] = serde_json::json!(false);
        page
    }

    #[gpui_kit::test]
    async fn load_older_prepends_and_keeps_has_more(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        let mut first_page = sample_value("message-page.json");
        first_page["has_more"] = serde_json::json!(true);
        daemon.respond(
            &format!("GET /api/threads/{thread}/messages"),
            200,
            first_page,
        );
        daemon.respond(
            &format!(
                "GET /api/threads/{thread}/messages?before={}",
                page.messages[0].id
            ),
            200,
            older_page(page.messages[0].id),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );

        runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .await
            .unwrap();
        runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .await
            .unwrap();
        runner.read_with(cx, |runner, cx| {
            let store = runner.store().read(cx);
            let transcript = store.transcript(thread).unwrap();
            assert_eq!(transcript.messages.len(), page.messages.len() * 2);
            assert!(!transcript.has_more);
            assert!(
                transcript
                    .messages
                    .windows(2)
                    .all(|pair| pair[0].id < pair[1].id)
            );
        });
    }

    #[gpui_kit::test]
    async fn a_failed_older_page_clears_loading_and_keeps_has_more(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        let mut first_page = sample_value("message-page.json");
        first_page["has_more"] = serde_json::json!(true);
        daemon.respond(
            &format!("GET /api/threads/{thread}/messages"),
            200,
            first_page,
        );
        daemon.respond(
            &format!(
                "GET /api/threads/{thread}/messages?before={}",
                page.messages[0].id
            ),
            500,
            serde_json::Value::Null,
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );

        runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .await
            .unwrap();
        let result = runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .await;
        assert!(matches!(result, Err(ClientError::Transport(_))));
        runner.read_with(cx, |runner, cx| {
            let store = runner.store().read(cx);
            let transcript = store.transcript(thread).unwrap();
            assert!(transcript.has_more);
            assert!(!transcript.loading_older);
        });
        assert_eq!(
            daemon
                .requests()
                .iter()
                .filter(|request| request.0.contains("before="))
                .count(),
            1
        );
    }

    fn upsert(sequence: i64, row: protocol::Entity) -> protocol::Change {
        protocol::Change {
            sequence,
            op: protocol::ChangeOp::Upsert,
            entity: row.kind(),
            entity_id: row.id(),
            row: Some(row),
            occurred_at: sample::<protocol::Change>("change-message.json").occurred_at,
        }
    }

    /// A change the stream applies while page one is in flight is newer than the page,
    /// so the page must not overwrite it.
    #[gpui_kit::test]
    async fn a_message_change_during_the_first_page_load_survives_the_page(
        cx: &mut TestAppContext,
    ) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        daemon.respond(
            &format!("GET /api/threads/{thread}/messages"),
            200,
            sample_value("message-page.json"),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );

        let load = runner.update(cx, |runner, cx| runner.load_older(thread, cx));
        let mut completed = page.messages.last().unwrap().clone();
        completed.content = "completed after the page was built".into();
        let store = runner.read_with(cx, |runner, _| runner.store());
        store.update(cx, |store, cx| {
            store.apply_change(
                upsert(
                    snapshot.sequence + 1,
                    protocol::Entity::Message(completed.clone()),
                ),
                cx,
            )
        });
        load.await.unwrap();

        store.read_with(cx, |store, _| {
            let transcript = store.transcript(thread).unwrap();
            assert_eq!(transcript.messages.len(), page.messages.len());
            let row = transcript
                .messages
                .iter()
                .find(|row| row.id == completed.id)
                .unwrap();
            assert_eq!(row.content, completed.content);
            assert!(!transcript.loading_older);
        });
    }

    #[gpui_kit::test]
    async fn a_checklist_change_during_the_first_page_load_keeps_the_newer_row(
        cx: &mut TestAppContext,
    ) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        daemon.respond(
            &format!("GET /api/threads/{thread}/messages"),
            200,
            sample_value("message-page.json"),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );

        let load = runner.update(cx, |runner, cx| runner.load_older(thread, cx));
        let mut checklist = page.checklist.clone().expect("sample page has a checklist");
        checklist.title = "Renamed after the page was built".into();
        let mut task = page.checklist_tasks[0].clone();
        task.title = "Retitled after the page was built".into();
        let store = runner.read_with(cx, |runner, _| runner.store());
        store.update(cx, |store, cx| {
            store.apply_change(
                upsert(
                    snapshot.sequence + 1,
                    protocol::Entity::Checklist(checklist.clone()),
                ),
                cx,
            );
            store.apply_change(
                upsert(
                    snapshot.sequence + 2,
                    protocol::Entity::ChecklistTask(task.clone()),
                ),
                cx,
            );
        });
        load.await.unwrap();

        store.read_with(cx, |store, _| {
            let (loaded, tasks, _) = store.checklist_for(thread).unwrap();
            assert_eq!(loaded.title, checklist.title);
            assert_eq!(tasks.len(), page.checklist_tasks.len());
            let row = tasks.iter().find(|row| row.id == task.id).unwrap();
            assert_eq!(row.title, task.title);
        });
    }

    /// A tool event for a page-one message, and an update to a page-one message after a
    /// newer message was inserted, arrive before the page; both are newer than it.
    #[gpui_kit::test]
    async fn child_rows_and_older_message_updates_during_the_first_page_load_survive_the_page(
        cx: &mut TestAppContext,
    ) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        daemon.respond(
            &format!("GET /api/threads/{thread}/messages"),
            200,
            sample_value("message-page.json"),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );

        let load = runner.update(cx, |runner, cx| runner.load_older(thread, cx));
        let mut completed_tool = page.tool_events[0].clone();
        completed_tool.status = protocol::ToolStatus::Complete;
        completed_tool.output = Some("finished after the page was built".into());
        let mut newer = page.messages.last().unwrap().clone();
        newer.id = protocol::MessageId(Ulid::new());
        newer.content = "the next message".into();
        let mut finalized = page.messages.last().unwrap().clone();
        finalized.content = "finalized after the next message was created".into();
        let store = runner.read_with(cx, |runner, _| runner.store());
        store.update(cx, |store, cx| {
            store.apply_change(
                upsert(
                    snapshot.sequence + 1,
                    protocol::Entity::ToolEvent(completed_tool.clone()),
                ),
                cx,
            );
            store.apply_change(
                upsert(
                    snapshot.sequence + 2,
                    protocol::Entity::Message(newer.clone()),
                ),
                cx,
            );
            store.apply_change(
                upsert(
                    snapshot.sequence + 3,
                    protocol::Entity::Message(finalized.clone()),
                ),
                cx,
            );
        });
        load.await.unwrap();

        store.read_with(cx, |store, _| {
            let transcript = store.transcript(thread).unwrap();
            assert_eq!(transcript.messages.len(), page.messages.len() + 1);
            let row = transcript
                .messages
                .iter()
                .find(|row| row.id == finalized.id)
                .unwrap();
            assert_eq!(row.content, finalized.content);
            assert_eq!(
                transcript.tool_events[&completed_tool.message_id],
                [completed_tool.clone()]
            );
        });
    }

    #[gpui_kit::test]
    async fn a_failed_first_page_is_requested_again_by_the_next_load(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        let key = format!("GET /api/threads/{thread}/messages");
        daemon.respond(&key, 500, serde_json::Value::Null);
        daemon.respond(&key, 200, sample_value("message-page.json"));
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );

        let failed = runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .await;
        assert!(failed.is_err());
        runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .await
            .unwrap();
        assert_eq!(
            daemon
                .requests()
                .iter()
                .filter(|request| request.0 == key)
                .count(),
            2
        );
        runner.read_with(cx, |runner, cx| {
            let store = runner.store().read(cx);
            assert_eq!(
                store.transcript(thread).unwrap().messages.len(),
                page.messages.len()
            );
        });
    }

    #[gpui_kit::test]
    async fn an_older_page_answered_after_a_refetch_is_dropped(cx: &mut TestAppContext) {
        let page: protocol::MessagePage = sample("message-page.json");
        let thread = page.messages[0].thread_id;
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        let mut first_page = sample_value("message-page.json");
        first_page["has_more"] = serde_json::json!(true);
        daemon.respond(
            &format!("GET /api/threads/{thread}/messages"),
            200,
            first_page,
        );
        daemon.respond(
            &format!(
                "GET /api/threads/{thread}/messages?before={}",
                page.messages[0].id
            ),
            200,
            older_page(page.messages[0].id),
        );
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["pairing".into()]),
            cx,
        );
        runner
            .update(cx, |runner, cx| runner.load_older(thread, cx))
            .await
            .unwrap();

        let older = runner.update(cx, |runner, cx| runner.load_older(thread, cx));
        let mut refetched = sample_value("snapshot.json");
        refetched["sequence"] = serde_json::json!(refetched["sequence"].as_i64().unwrap() + 500);
        runner.update(cx, |runner, cx| {
            runner.store().update(cx, |store, cx| {
                store.apply_snapshot(serde_json::from_value(refetched).unwrap(), cx)
            })
        });
        let reloaded = runner.update(cx, |runner, cx| runner.load_older(thread, cx));
        older.await.unwrap();
        reloaded.await.unwrap();

        runner.read_with(cx, |runner, cx| {
            let store = runner.store().read(cx);
            let transcript = store.transcript(thread).unwrap();
            let ids: Vec<_> = transcript.messages.iter().map(|row| row.id).collect();
            let page_ids: Vec<_> = page.messages.iter().map(|row| row.id).collect();
            assert_eq!(ids, page_ids);
            assert!(transcript.has_more);
            assert!(!transcript.loading_older);
        });
    }

    /// A session refused on the resume stream (not only on the snapshot) is dropped, so
    /// the next attempt pairs again instead of retrying the dead token forever.
    #[gpui_kit::test]
    async fn a_401_on_the_stream_re_pairs_and_resumes_with_the_new_token(cx: &mut TestAppContext) {
        let snapshot: protocol::Snapshot = sample("snapshot.json");
        let first_session = sample::<protocol::PairResponse>("pair-response.json").session_token;
        let mut second_pair = sample_value("pair-response.json");
        second_pair["session_token"] = serde_json::json!("second-session");
        let daemon = FakeDaemon::paired_with(sample_value("snapshot.json"));
        daemon.respond("POST /api/pair", 200, second_pair);
        let stream_key = format!("GET /api/changes/stream?after={}", snapshot.sequence);
        daemon.respond_once(
            &stream_key,
            401,
            sample_value("command-error-unauthorized.json"),
        );
        let _stream = daemon.open_stream();
        let connector = FakeConnector::with(
            vec![Ok(4000), Ok(4000)],
            vec!["first".into(), "second".into()],
        );
        let runner = connect(&daemon, connector, cx);
        assert!(matches!(
            state(&runner, cx),
            ConnectionState::Reconnecting { attempt: 1 }
        ));

        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();

        let pairs: Vec<protocol::Pair> = daemon
            .requests()
            .into_iter()
            .filter(|request| request.0 == "POST /api/pair")
            .map(|request| serde_json::from_slice(&request.2).unwrap())
            .collect();
        assert_eq!(
            pairs
                .iter()
                .map(|pair| pair.token.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        let streams: Vec<Option<String>> = daemon
            .requests()
            .into_iter()
            .filter(|request| request.0 == stream_key)
            .map(|request| request.1)
            .collect();
        assert_eq!(
            streams,
            [
                Some(format!("Bearer {first_session}")),
                Some("Bearer second-session".to_string())
            ]
        );
        assert!(matches!(state(&runner, cx), ConnectionState::Connected));
    }

    #[gpui_kit::test]
    async fn a_401_on_the_snapshot_re_pairs_once(cx: &mut TestAppContext) {
        // scripted by hand: `paired_with` would queue a 200 snapshot ahead of the 401
        let daemon = FakeDaemon::new();
        daemon.respond("POST /api/pair", 200, sample_value("pair-response.json"));
        let mut unauthorized = sample_value("command-error.json");
        unauthorized["code"] = serde_json::json!("unauthorized");
        daemon.respond("GET /api/snapshot", 401, unauthorized);
        daemon.respond("GET /api/snapshot", 200, sample_value("snapshot.json"));
        let _stream = daemon.open_stream();
        let connector = FakeConnector::with(vec![Ok(4000)], vec!["first".into(), "second".into()]);
        let runner = connect(&daemon, connector, cx);
        let pairs: Vec<protocol::Pair> = daemon
            .requests()
            .into_iter()
            .filter(|request| request.0 == "POST /api/pair")
            .map(|request| serde_json::from_slice(&request.2).unwrap())
            .collect();
        assert_eq!(
            pairs
                .iter()
                .map(|pair| pair.token.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert!(matches!(state(&runner, cx), ConnectionState::Connected));
    }
}
