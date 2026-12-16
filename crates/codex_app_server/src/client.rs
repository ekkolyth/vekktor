use crate::generated::servernotification::ServerNotification;
use anyhow::Context as _;
use futures::{Stream, channel::mpsc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering},
    },
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, ChildStdout},
    sync::{Notify, oneshot, watch},
};

pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const MAX_STDERR_LINE_BYTES: usize = 16 * 1024;
const STDERR_LINES_KEPT: usize = 20;
const STDERR_TAIL_CHARS: usize = 2_000;
/// JSON-RPC's code for a method the receiver doesn't implement.
const METHOD_NOT_FOUND: i64 = -32601;
/// The server request the caller answers; every other one is refused.
pub const REQUEST_USER_INPUT: &str = "item/tool/requestUserInput";

/// A request Codex sends and waits on.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerRequest {
    pub id: Value,
    pub method: String,
    pub params: Value,
}

/// A JSON-RPC error reply.
#[derive(Debug, thiserror::Error)]
#[error("Codex {method} failed ({code}): {message}")]
pub struct RpcError {
    pub method: String,
    pub code: i64,
    pub message: String,
}

/// Why [`CodexClient::request`] failed.
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error("Codex exited before answering {method}.")]
    Exited { method: String },
    #[error("Codex {method} returned an unexpected result.")]
    UnexpectedResult {
        method: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("The Codex {method} request could not be encoded.")]
    Encode {
        method: String,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub oversized_frame: bool,
}

type Reply = Result<Value, RequestError>;

/// `None` once the child's stdout has closed, so a request made after that fails at once.
type Pending = Mutex<Option<HashMap<i64, (String, oneshot::Sender<Reply>)>>>;

struct Shared {
    pending: Pending,
    oversized_frame: AtomicBool,
    pid: AtomicU32,
    /// The child's process group id. Set at spawn and kept after the leader exits, so the group
    /// can be killed when the leader has left descendants behind. Cleared by the first kill.
    process_group: AtomicU32,
    kill: Notify,
    stderr_lines: Mutex<VecDeque<String>>,
    /// The writer's queue; `None` once stdin is closed. Replies to Codex's own requests use it too.
    lines: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// Set by `server_requests`; until then, and once its stream is dropped, requests are refused.
    requests: Mutex<Option<mpsc::UnboundedSender<ServerRequest>>>,
}

impl Shared {
    fn send_line(&self, line: String) -> anyhow::Result<()> {
        let lines = self.lines.lock().expect("lines lock");
        let sender = lines.as_ref().context("Codex stdin is closed.")?;
        sender
            .unbounded_send(line)
            .map_err(|_| anyhow::anyhow!("Codex stdin is closed."))
    }

    /// Kills the group once. Later calls do nothing, because after the first kill
    /// every member dies and the number is free for the kernel to reuse.
    fn kill_process_group(&self) {
        let process_group = self.process_group.swap(0, Ordering::SeqCst);
        if process_group == 0 {
            return;
        }
        // The group id is the child's pid (see `platform::own_group`). On Unix the kernel keeps that
        // number reserved while any member is alive; once every member is gone it can be reused, so a
        // kill after the whole group exited on its own can reach an unrelated group until pid
        // wraparound. A group that is already gone is not an error.
        platform::kill_group(process_group).ok();
    }
}

pub struct CodexClient {
    shared: Arc<Shared>,
    next_id: AtomicI64,
    notifications: Mutex<Option<mpsc::UnboundedReceiver<ServerNotification>>>,
    exit: watch::Receiver<Option<Exit>>,
    temp_dir: Option<PathBuf>,
}

impl CodexClient {
    pub fn spawn(
        command: &sandbox::WrappedCommand,
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> anyhow::Result<Self> {
        let mut process = tokio::process::Command::new(&command.program);
        process
            .args(&command.args)
            .current_dir(cwd)
            .envs(env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        platform::own_group(process.as_std_mut());
        for name in &command.env_remove {
            process.env_remove(name);
        }
        let mut child = process
            .spawn()
            .with_context(|| format!("Could not start {}.", command.program.display()))?;
        let stdin = child
            .stdin
            .take()
            .context("The Codex process has no stdin.")?;
        let stdout = child
            .stdout
            .take()
            .context("The Codex process has no stdout.")?;
        let stderr = child
            .stderr
            .take()
            .context("The Codex process has no stderr.")?;

        let (lines_sender, lines_receiver) = mpsc::unbounded();
        let shared = Arc::new(Shared {
            pending: Mutex::new(Some(HashMap::new())),
            oversized_frame: AtomicBool::new(false),
            pid: AtomicU32::new(child.id().unwrap_or(0)),
            process_group: AtomicU32::new(child.id().unwrap_or(0)),
            kill: Notify::new(),
            stderr_lines: Mutex::new(VecDeque::new()),
            lines: Mutex::new(Some(lines_sender)),
            requests: Mutex::new(None),
        });
        let (notification_sender, notification_receiver) = mpsc::unbounded();
        let (exit_sender, exit_receiver) = watch::channel(None);

        tokio::spawn(write_lines(stdin, lines_receiver));
        tokio::spawn(read_frames(
            stdout,
            Arc::clone(&shared),
            notification_sender,
        ));
        tokio::spawn(read_stderr(stderr, Arc::clone(&shared)));
        let waiter_shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let status = tokio::select! {
                status = child.wait() => status,
                () = waiter_shared.kill.notified() => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            };
            waiter_shared.pid.store(0, Ordering::SeqCst);
            let _ = exit_sender.send(Some(Exit {
                code: status.ok().and_then(|status| status.code()),
                oversized_frame: waiter_shared.oversized_frame.load(Ordering::SeqCst),
            }));
        });

        Ok(Self {
            shared,
            next_id: AtomicI64::new(0),
            notifications: Mutex::new(Some(notification_receiver)),
            exit: exit_receiver,
            temp_dir: command.temp_dir.clone(),
        })
    }

    pub async fn request<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R, RequestError> {
        let exited = || RequestError::Exited {
            method: method.to_owned(),
        };
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let line = serde_json::to_string(&json!({ "id": id, "method": method, "params": params }))
            .map_err(|source| RequestError::Encode {
                method: method.to_owned(),
                source,
            })?;
        let (sender, receiver) = oneshot::channel();
        match self.shared.pending.lock().expect("pending lock").as_mut() {
            Some(pending) => pending.insert(id, (method.to_owned(), sender)),
            None => return Err(exited()),
        };
        if self.send_line(line).is_err() {
            if let Some(pending) = self.shared.pending.lock().expect("pending lock").as_mut() {
                pending.remove(&id);
            }
            return Err(exited());
        }
        let result = receiver.await.map_err(|_| exited())??;
        serde_json::from_value(result).map_err(|source| RequestError::UnexpectedResult {
            method: method.to_owned(),
            source,
        })
    }

    pub fn notify(&self, method: &str, params: Option<Value>) -> anyhow::Result<()> {
        let frame = match params {
            Some(params) => json!({ "method": method, "params": params }),
            None => json!({ "method": method }),
        };
        self.send_line(serde_json::to_string(&frame)?)
    }

    /// The notification stream. Only the first call gets frames; later calls get an empty stream.
    pub fn notifications(&self) -> impl Stream<Item = ServerNotification> + use<> {
        self.notifications
            .lock()
            .expect("notifications lock")
            .take()
            .unwrap_or_else(|| mpsc::unbounded().1)
    }

    /// Requests Codex waits on. Only the first call gets them; later calls get an empty stream.
    pub fn server_requests(&self) -> impl Stream<Item = ServerRequest> + use<> {
        let mut requests = self.shared.requests.lock().expect("requests lock");
        if requests.is_some() {
            return mpsc::unbounded().1;
        }
        let (sender, receiver) = mpsc::unbounded();
        *requests = Some(sender);
        receiver
    }

    pub fn respond(&self, id: &Value, result: Value) -> anyhow::Result<()> {
        self.send_line(json!({ "id": id, "result": result }).to_string())
    }

    pub fn respond_error(&self, id: &Value, code: i64, message: &str) -> anyhow::Result<()> {
        let error = json!({ "code": code, "message": message });
        self.send_line(json!({ "id": id, "error": error }).to_string())
    }

    pub fn stderr_tail(&self) -> String {
        let lines = self.shared.stderr_lines.lock().expect("stderr lock");
        let joined = lines
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        protocol::text::last_chars(joined.trim_end(), STDERR_TAIL_CHARS)
    }

    /// The child's pid, which is also its process group id. `None` once it has been reaped.
    pub fn pid(&self) -> Option<u32> {
        match self.shared.pid.load(Ordering::SeqCst) {
            0 => None,
            pid => Some(pid),
        }
    }

    pub async fn exit(&self) -> Exit {
        let mut exit = self.exit.clone();
        let reached = exit
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|exit| exit.clone());
        reached.unwrap_or(Exit {
            code: None,
            oversized_frame: self.shared.oversized_frame.load(Ordering::SeqCst),
        })
    }

    pub async fn shutdown(self) {
        self.shared.lines.lock().expect("lines lock").take();
        self.shared.kill_process_group();
        self.exit().await;
        self.remove_temp_dir();
    }

    fn send_line(&self, line: String) -> anyhow::Result<()> {
        self.shared.send_line(line)
    }

    fn remove_temp_dir(&self) {
        if let Some(dir) = &self.temp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for CodexClient {
    fn drop(&mut self) {
        self.shared.kill.notify_one();
        self.shared.kill_process_group();
        self.remove_temp_dir();
    }
}

async fn write_lines(
    mut stdin: tokio::process::ChildStdin,
    mut lines: mpsc::UnboundedReceiver<String>,
) {
    use futures::StreamExt as _;
    while let Some(line) = lines.next().await {
        if stdin.write_all(line.as_bytes()).await.is_err()
            || stdin.write_all(b"\n").await.is_err()
            || stdin.flush().await.is_err()
        {
            break;
        }
    }
}

async fn read_frames(
    stdout: ChildStdout,
    shared: Arc<Shared>,
    notifications: mpsc::UnboundedSender<ServerNotification>,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match read_line(&mut reader, &mut line, MAX_FRAME_BYTES).await {
            Ok(Line::Complete) => handle_frame(&line, &shared, &notifications),
            Ok(Line::TooLong) => {
                tracing::warn!(limit = MAX_FRAME_BYTES, "frame too large");
                shared.oversized_frame.store(true, Ordering::SeqCst);
                shared.kill.notify_one();
                break;
            }
            Ok(Line::EndOfStream) => break,
            Err(error) => {
                tracing::warn!(%error, "failed to read codex output");
                break;
            }
        }
    }
    let pending = shared
        .pending
        .lock()
        .expect("pending lock")
        .take()
        .unwrap_or_default();
    for (method, sender) in pending.into_values() {
        let _ = sender.send(Err(RequestError::Exited { method }));
    }
}

fn handle_frame(
    line: &[u8],
    shared: &Shared,
    notifications: &mpsc::UnboundedSender<ServerNotification>,
) {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.is_empty() {
        return;
    }
    let Ok(frame) = serde_json::from_slice::<Value>(line) else {
        tracing::warn!("invalid frame");
        return;
    };
    let method = frame.get("method").and_then(Value::as_str);
    match (frame.get("id"), method) {
        (Some(id), Some(method)) => {
            if method == REQUEST_USER_INPUT {
                let request = ServerRequest {
                    id: id.clone(),
                    method: method.to_owned(),
                    params: frame.get("params").cloned().unwrap_or(Value::Null),
                };
                let forwarded = shared
                    .requests
                    .lock()
                    .expect("requests lock")
                    .as_ref()
                    .is_some_and(|sender| sender.unbounded_send(request).is_ok());
                if forwarded {
                    return;
                }
            }
            // Codex waits for an answer, so refuse at once rather than leave the turn to stall
            tracing::warn!(method, "codex server request refused");
            let reply = json!({
                "id": id,
                "error": { "code": METHOD_NOT_FOUND, "message": format!("{method} is not supported") },
            });
            let _ = shared.send_line(reply.to_string());
        }
        (Some(id), None) => {
            let Some(id) = id.as_i64() else {
                tracing::warn!("invalid frame");
                return;
            };
            let waiting = shared
                .pending
                .lock()
                .expect("pending lock")
                .as_mut()
                .and_then(|pending| pending.remove(&id));
            // Unknown ids are ignored: replayed recordings carry stale responses.
            let Some((method, sender)) = waiting else {
                return;
            };
            let reply = match frame.get("error") {
                Some(error) => Err(RequestError::Rpc(RpcError {
                    method,
                    code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                })),
                None => Ok(frame.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = sender.send(reply);
        }
        (None, Some(method)) => match serde_json::from_value::<ServerNotification>(frame.clone()) {
            Ok(notification) => {
                let _ = notifications.unbounded_send(notification);
            }
            Err(error) => tracing::warn!(method, %error, "invalid frame"),
        },
        (None, None) => tracing::warn!("invalid frame"),
    }
}

async fn read_stderr(stderr: ChildStderr, shared: Arc<Shared>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        let text = match read_line(&mut reader, &mut line, MAX_STDERR_LINE_BYTES).await {
            Ok(Line::Complete) => {
                String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(&line)).into_owned()
            }
            Ok(Line::TooLong) => {
                if let Err(error) = skip_rest_of_line(&mut reader).await {
                    tracing::warn!(%error, "failed to read codex stderr");
                    break;
                }
                "[oversized stderr line omitted]".to_owned()
            }
            Ok(Line::EndOfStream) => break,
            Err(error) => {
                tracing::warn!(%error, "failed to read codex stderr");
                break;
            }
        };
        let mut lines = shared.stderr_lines.lock().expect("stderr lock");
        if lines.len() == STDERR_LINES_KEPT {
            lines.pop_front();
        }
        lines.push_back(text);
    }
}

enum Line {
    Complete,
    TooLong,
    EndOfStream,
}

/// Reads up to the next newline into `line`, without the newline. Stops as soon as the line passes
/// `limit` bytes, so a runaway line is never held in memory.
async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<Line> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                Line::EndOfStream
            } else {
                Line::Complete
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let taken = newline.unwrap_or(available.len());
        if line.len() + taken > limit {
            return Ok(Line::TooLong);
        }
        line.extend_from_slice(&available[..taken]);
        reader.consume(taken + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Line::Complete);
        }
    }
}

async fn skip_rest_of_line(reader: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<()> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |position| position + 1);
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn drop_after_shutdown_does_not_signal_the_group_again() {
        let command = sandbox::WrappedCommand {
            program: "sleep".into(),
            args: vec!["30".into()],
            ..Default::default()
        };
        let client = CodexClient::spawn(&command, Path::new("."), &[]).unwrap();
        let shared = Arc::clone(&client.shared);
        assert_ne!(shared.process_group.load(Ordering::SeqCst), 0);
        client.shutdown().await;
        // Drop has run by now; a group number still held here would be signalled by any later kill
        assert_eq!(shared.process_group.load(Ordering::SeqCst), 0);
    }
}
