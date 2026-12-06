use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use anyhow::anyhow;
use futures::channel::mpsc;
use futures::future::{self, BoxFuture};
use futures::{AsyncReadExt as _, FutureExt as _, StreamExt as _, TryStreamExt as _};
use gpui_kit::{AppContext as _, Entity, TestAppContext};
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Request, Response};
use ulid::Ulid;

use crate::{Connector, Endpoint, Runner, RunnerConfig, RunnerKind};

pub fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../protocol/testdata/contracts")
}

pub fn sample<T: serde::de::DeserializeOwned>(name: &str) -> T {
    let bytes =
        std::fs::read(contracts_dir().join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{name} does not decode: {error}"))
}

pub fn sample_value(name: &str) -> serde_json::Value {
    sample(name)
}

/// One frame in the producer's framing, line for line as `change-stream.sse`: `event:`
/// name, `data:` = the whole `StreamFrame`, `id:` = sequence.
pub fn sse_change(change: &protocol::Change) -> String {
    let frame = protocol::StreamFrame::Change(change.clone());
    format!(
        "event: {}\ndata: {}\nid: {}\n\n",
        frame.event_name(),
        serde_json::to_string(&frame).unwrap(),
        change.sequence
    )
}

/// Every `change-*.json` sample in its frozen sequence order (so `change-delete.json`
/// follows the upsert it deletes), renumbered `after + 1, after + 2, …` so they apply on
/// top of `snapshot.json`; rows stay exactly as frozen.
pub fn sample_changes(after: i64) -> Vec<protocol::Change> {
    let mut changes: Vec<protocol::Change> = std::fs::read_dir(contracts_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("change-") && name.ends_with(".json"))
        .map(|name| sample(&name))
        .collect();
    changes.sort_by_key(|change| change.sequence);
    for (offset, change) in (1..).zip(changes.iter_mut()) {
        change.sequence = after + offset;
    }
    changes
}

pub struct FakeConnector {
    launches: Mutex<VecDeque<anyhow::Result<u16>>>,
    tokens: Mutex<VecDeque<String>>,
    launch_count: AtomicUsize,
}

impl FakeConnector {
    pub fn with(launches: Vec<anyhow::Result<u16>>, tokens: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            launches: Mutex::new(launches.into()),
            tokens: Mutex::new(tokens.into()),
            launch_count: AtomicUsize::new(0),
        })
    }

    pub fn never() -> Arc<Self> {
        Self::with(Vec::new(), Vec::new())
    }

    pub fn launch_count(&self) -> usize {
        self.launch_count.load(SeqCst)
    }
}

impl Connector for FakeConnector {
    fn launch(&self) -> BoxFuture<'static, anyhow::Result<Endpoint>> {
        self.launch_count.fetch_add(1, SeqCst);
        match self.launches.lock().unwrap().pop_front() {
            Some(result) => {
                future::ready(result.map(|port| Endpoint { port, tunnel: None })).boxed()
            }
            // An exhausted script parks the connection loop.
            None => future::pending().boxed(),
        }
    }

    fn pairing_token(&self, _: &Endpoint) -> BoxFuture<'static, anyhow::Result<String>> {
        let token = self.tokens.lock().unwrap().pop_front();
        future::ready(token.ok_or_else(|| anyhow!("no pairing token scripted"))).boxed()
    }
}

#[derive(Clone)]
enum Body {
    /// `Value::Null` is an empty body.
    Json(serde_json::Value),
    Bytes(Vec<u8>),
}

type Answer = (u16, Body, Option<(String, String)>);

#[derive(Default)]
struct Script {
    once: VecDeque<Answer>,
    queue: VecDeque<Answer>,
    last: Option<Answer>,
}

#[derive(Default)]
pub struct FakeDaemon {
    /// Keyed by `"METHOD /api/path?query"`.
    responses: Mutex<HashMap<String, Script>>,
    prefixed: Mutex<Vec<(String, Answer)>>,
    streams: Mutex<VecDeque<mpsc::UnboundedReceiver<String>>>,
    /// `(key, authorization, body)` per request, in arrival order.
    requests: Mutex<Vec<(String, Option<String>, Vec<u8>)>>,
    /// `(key, content-type)` per request, in arrival order.
    content_types: Mutex<Vec<(String, Option<String>)>>,
}

impl FakeDaemon {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Answers the next request for `key`; the last answer served repeats until another
    /// is scripted. `Value::Null` answers with an empty body (the daemon's
    /// `204 No Content`).
    pub fn respond(&self, key: &str, status: u16, body: serde_json::Value) {
        self.responses
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default()
            .queue
            .push_back((status, Body::Json(body), None));
    }

    /// Like `respond`, with a raw body served as `content_type`.
    pub fn respond_bytes(&self, key: &str, status: u16, content_type: &str, bytes: Vec<u8>) {
        self.responses
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default()
            .queue
            .push_back((
                status,
                Body::Bytes(bytes),
                Some(("content-type".to_string(), content_type.to_string())),
            ));
    }

    /// Answers the next request for `key` ahead of any `respond` answer, and is never
    /// repeated: the request after it falls through to the other answers or a stream.
    pub fn respond_once(&self, key: &str, status: u16, body: serde_json::Value) {
        self.responses
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default()
            .once
            .push_back((status, Body::Json(body), None));
    }

    /// Answers every request whose key starts with `key_prefix` with `status`, `body`,
    /// and one extra response header; exact-key answers win over it.
    pub fn respond_with_header(
        &self,
        key_prefix: &str,
        status: u16,
        body: serde_json::Value,
        header: (&str, String),
    ) {
        self.prefixed.lock().unwrap().push((
            key_prefix.to_string(),
            (
                status,
                Body::Json(body),
                Some((header.0.to_string(), header.1)),
            ),
        ));
    }

    /// The next `GET /api/changes/stream?…` gets this stream; push raw SSE text into it.
    pub fn open_stream(&self) -> mpsc::UnboundedSender<String> {
        let (sender, receiver) = mpsc::unbounded();
        self.streams.lock().unwrap().push_back(receiver);
        sender
    }

    pub fn requests(&self) -> Vec<(String, Option<String>, Vec<u8>)> {
        self.requests.lock().unwrap().clone()
    }

    pub fn content_types(&self) -> Vec<(String, Option<String>)> {
        self.content_types.lock().unwrap().clone()
    }

    pub fn client(self: &Arc<Self>) -> Arc<dyn HttpClient> {
        let daemon = self.clone();
        FakeHttpClient::create(move |request| {
            let daemon = daemon.clone();
            async move { daemon.handle(request).await }
        })
    }

    /// Scripts `POST /api/pair` (`pair-response.json`) and `GET /api/snapshot`. Answers
    /// queue per key, so a test whose first pair or snapshot answer must differ starts
    /// from `FakeDaemon::new()` and scripts both by hand.
    pub fn paired_with(snapshot: serde_json::Value) -> Arc<Self> {
        let daemon = Self::new();
        daemon.respond("POST /api/pair", 200, sample_value("pair-response.json"));
        daemon.respond("GET /api/snapshot", 200, snapshot);
        daemon
    }

    async fn handle(&self, request: Request<AsyncBody>) -> anyhow::Result<Response<AsyncBody>> {
        let key = format!(
            "{} {}",
            request.method(),
            request
                .uri()
                .path_and_query()
                .map_or("", |path| path.as_str())
        );
        let authorization = request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let content_type = request
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        self.content_types
            .lock()
            .unwrap()
            .push((key.clone(), content_type));
        let mut body = Vec::new();
        request.into_body().read_to_end(&mut body).await?;
        self.requests
            .lock()
            .unwrap()
            .push((key.clone(), authorization, body));

        if let Some(answer) = self.scripted(&key) {
            return Ok(answer_response(answer));
        }
        if key.starts_with("GET /api/changes/stream")
            && let Some(receiver) = self.streams.lock().unwrap().pop_front()
        {
            let reader = receiver
                .map(|text| Ok::<_, std::io::Error>(text.into_bytes()))
                .into_async_read();
            return Ok(Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(AsyncBody::from_reader(reader))?);
        }
        Ok(Response::builder().status(404).body(AsyncBody::empty())?)
    }

    fn scripted(&self, key: &str) -> Option<Answer> {
        if let Some(script) = self.responses.lock().unwrap().get_mut(key) {
            if let Some(answer) = script.once.pop_front() {
                return Some(answer);
            }
            if let Some(answer) = script.queue.pop_front() {
                script.last = Some(answer.clone());
                return Some(answer);
            }
            if let Some(answer) = &script.last {
                return Some(answer.clone());
            }
        }
        self.prefixed
            .lock()
            .unwrap()
            .iter()
            .find(|(prefix, _)| key.starts_with(prefix.as_str()))
            .map(|(_, answer)| answer.clone())
    }
}

fn answer_response((status, body, header): Answer) -> Response<AsyncBody> {
    let mut builder = Response::builder().status(status);
    if let Some((name, value)) = header {
        builder = builder.header(name, value);
    }
    let body = match body {
        Body::Json(serde_json::Value::Null) => AsyncBody::empty(),
        Body::Json(body) => AsyncBody::from(serde_json::to_vec(&body).unwrap()),
        Body::Bytes(bytes) => AsyncBody::from(bytes),
    };
    builder.body(body).unwrap()
}

pub fn test_config() -> RunnerConfig {
    RunnerConfig {
        id: Ulid::nil(),
        name: "lab".into(),
        kind: RunnerKind::Local,
    }
}

pub fn connect(
    daemon: &Arc<FakeDaemon>,
    connector: Arc<FakeConnector>,
    cx: &mut TestAppContext,
) -> Entity<Runner> {
    let runner = cx.new(|cx| Runner::new(test_config(), connector, daemon.client(), cx));
    runner.update(cx, |runner, cx| runner.connect(cx));
    cx.run_until_parked();
    runner
}
