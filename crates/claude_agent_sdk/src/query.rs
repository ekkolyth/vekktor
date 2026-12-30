//! A running `claude` process: the message stream, the user messages and the control requests.
use crate::{
    Error, Message, Options, Result, UserMessage,
    control::{CONTROL_TIMEOUT, Callbacks, Reply, request_frame, request_id, response_frame},
    message::{Frame, parse_line},
    transport,
};
use futures::{Stream, channel::mpsc};
use platform::lines::{self, Line};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWriteExt as _, BufReader},
    process::{ChildStdin, ChildStdout},
    sync::{Notify, oneshot, watch},
    task::{AbortHandle, JoinHandle},
    time::timeout,
};

const CLOSE_STEP: Duration = Duration::from_secs(5);
const STDERR_DRAIN: Duration = Duration::from_secs(1);
const MAX_STDERR_LINE_BYTES: usize = 16 * 1024;

type Pending = Mutex<Option<HashMap<String, oneshot::Sender<Reply>>>>;
type Messages = mpsc::UnboundedSender<Result<Message>>;

struct Inner {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    /// `None` once the process is gone, so a request made after that fails at once.
    pending: Pending,
    handlers: Mutex<HashMap<String, AbortHandle>>,
    callbacks: Callbacks,
    next_request: AtomicU64,
    pid: AtomicU32,
    process_group: Arc<platform::ProcessGroup>,
    kill: Notify,
    /// `Some(code)` once the child has been reaped; the code is `None` when a signal ended it.
    exit: watch::Receiver<Option<Option<i32>>>,
    stderr_task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    max_buffer_size: usize,
}

impl Inner {
    fn kill_process_group(&self) {
        self.process_group.kill().ok();
    }

    fn terminate(&self) {
        let pid = self.pid.load(Ordering::SeqCst);
        if pid == 0 {
            return;
        }
        // The waiter task clears `pid` as soon as it has reaped
        // the child, so the number still names our child unless it exited a moment ago.
        platform::terminate(pid).ok();
    }

    /// Waits for the child to be reaped. `None` when it is still running after `limit`.
    async fn wait_exit(&self, limit: Duration) -> Option<Option<i32>> {
        let mut exit = self.exit.clone();
        match timeout(limit, exit.wait_for(Option::is_some)).await {
            Ok(Ok(code)) => *code,
            _ => None,
        }
    }

    /// Waits for the stderr task to see the end of the stream, so the `stderr` callback has been
    /// called for every line. A grandchild can hold the stream open, so the wait is bounded.
    async fn drain_stderr(&self) {
        if let Some(task) = self.stderr_task.lock().await.take() {
            let _ = timeout(STDERR_DRAIN, task).await;
        }
    }

    async fn process_exited(&self) -> Error {
        let code = self.wait_exit(CLOSE_STEP).await.flatten();
        self.drain_stderr().await;
        Error::ProcessExited { code }
    }

    fn fail_pending(&self, code: Option<i32>) {
        let pending = self.pending.lock().expect("pending lock").take();
        for (_, sender) in pending.into_iter().flatten() {
            let _ = sender.send(Reply::Exited(code));
        }
    }

    async fn write_frame(&self, frame: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(frame).expect("a JSON value serializes");
        line.push(b'\n');
        let written = {
            let mut stdin = self.stdin.lock().await;
            match stdin.as_mut() {
                Some(stdin) => stdin.write_all(&line).await.is_ok() && stdin.flush().await.is_ok(),
                None => false,
            }
        };
        if written {
            Ok(())
        } else {
            Err(self.process_exited().await)
        }
    }

    async fn control_request(&self, subtype: &str, request: Value) -> Result<Value> {
        let id = request_id(self.next_request.fetch_add(1, Ordering::SeqCst) + 1);
        let (sender, receiver) = oneshot::channel();
        match self.pending.lock().expect("pending lock").as_mut() {
            Some(pending) => pending.insert(id.clone(), sender),
            None => {
                let code = self.exit.borrow().flatten();
                return Err(Error::ProcessExited { code });
            }
        };
        if let Err(error) = self.write_frame(&request_frame(&id, request)).await {
            self.forget(&id);
            return Err(error);
        }
        match timeout(CONTROL_TIMEOUT, receiver).await {
            Ok(Ok(Reply::Success(response))) => Ok(response),
            Ok(Ok(Reply::Failure(message))) => Err(Error::Control {
                subtype: subtype.to_owned(),
                message,
            }),
            Ok(Ok(Reply::Exited(code))) => Err(Error::ProcessExited { code }),
            Ok(Err(_)) => Err(Error::ProcessExited { code: None }),
            Err(_) => {
                self.forget(&id);
                Err(Error::ControlTimeout(subtype.to_owned()))
            }
        }
    }

    fn forget(&self, request_id: &str) {
        if let Some(pending) = self.pending.lock().expect("pending lock").as_mut() {
            pending.remove(request_id);
        }
    }

    fn resolve(&self, request_id: &str, reply: Reply) {
        let sender = self
            .pending
            .lock()
            .expect("pending lock")
            .as_mut()
            .and_then(|pending| pending.remove(request_id));
        if let Some(sender) = sender {
            let _ = sender.send(reply);
        }
    }

    fn handle_frame(self: &Arc<Self>, line: &str, messages: &Messages) {
        let frame = match parse_line(line) {
            Ok(Some(frame)) => frame,
            Ok(None) => return,
            Err(error) => {
                let _ = messages.unbounded_send(Err(error));
                return;
            }
        };
        match frame {
            Frame::Message(message) => {
                let _ = messages.unbounded_send(Ok(message));
            }
            Frame::ControlResponse(frame) => {
                let body = frame.response;
                let reply = if body.subtype == "error" {
                    Reply::Failure(body.error.unwrap_or_default())
                } else {
                    Reply::Success(body.response.unwrap_or_else(|| Value::Object(Map::new())))
                };
                self.resolve(&body.request_id, reply);
            }
            Frame::ControlRequest(frame) => {
                let inner = Arc::clone(self);
                let mut handlers = self.handlers.lock().expect("handlers lock");
                let request_id = frame.request_id.clone();
                let task = tokio::spawn(async move {
                    let answer = inner.callbacks.answer(&frame.request).await;
                    let _ = inner
                        .write_frame(&response_frame(&frame.request_id, answer))
                        .await;
                    inner
                        .handlers
                        .lock()
                        .expect("handlers lock")
                        .remove(&frame.request_id);
                });
                handlers.insert(request_id, task.abort_handle());
            }
            Frame::ControlCancel { request_id } => {
                if let Some(handler) = self
                    .handlers
                    .lock()
                    .expect("handlers lock")
                    .remove(&request_id)
                {
                    handler.abort();
                }
            }
        }
    }
}

pub struct Query {
    commands: Value,
    models: Value,
    inner: Arc<Inner>,
    messages: Mutex<Option<mpsc::UnboundedReceiver<Result<Message>>>>,
}

impl Query {
    /// Starts the CLI and completes the `initialize` handshake.
    pub async fn start(options: Options) -> Result<Query> {
        let transport::Spawned {
            mut child,
            stdin,
            stdout,
            stderr,
        } = transport::spawn(&options)?;
        let process_group = child.id().unwrap_or(0);
        let (callbacks, hooks_config) = Callbacks::new(options.hooks, options.can_use_tool);
        let (exit_sender, exit) = watch::channel(None);
        let (message_sender, message_receiver) = mpsc::unbounded();
        let inner = Arc::new(Inner {
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            pending: Mutex::new(Some(HashMap::new())),
            handlers: Mutex::new(HashMap::new()),
            callbacks,
            next_request: AtomicU64::new(0),
            pid: AtomicU32::new(process_group),
            process_group: Arc::new(platform::ProcessGroup::new(process_group)),
            kill: Notify::new(),
            exit,
            stderr_task: tokio::sync::Mutex::new(None),
            max_buffer_size: options.max_buffer_size,
        });
        let mut query = Query {
            commands: Value::Null,
            models: Value::Null,
            inner: Arc::clone(&inner),
            messages: Mutex::new(Some(message_receiver)),
        };

        if let (Some(stderr), Some(callback)) = (stderr, options.stderr) {
            let task = tokio::spawn(read_stderr(stderr, callback));
            *inner.stderr_task.lock().await = Some(task);
        }
        let waiter = Arc::clone(&inner);
        tokio::spawn(async move {
            let status = tokio::select! {
                status = child.wait() => status,
                () = waiter.kill.notified() => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            };
            waiter.pid.store(0, Ordering::SeqCst);
            let _ = exit_sender.send(Some(status.ok().and_then(|status| status.code())));
        });
        tokio::spawn(read_frames(stdout, Arc::clone(&inner), message_sender));

        let mut request = json!({ "subtype": "initialize", "hooks": hooks_config });
        if options.forward_subagent_text {
            request["forwardSubagentText"] = Value::Bool(true);
        }
        let mut init = inner.control_request("initialize", request).await?;
        query.commands = init
            .get_mut("commands")
            .map(Value::take)
            .unwrap_or_default();
        query.models = init.get_mut("models").map(Value::take).unwrap_or_default();
        Ok(query)
    }

    pub fn commands(&self) -> &Value {
        &self.commands
    }
    pub fn models(&self) -> &Value {
        &self.models
    }

    pub async fn send(&self, message: UserMessage) -> Result<()> {
        self.inner.write_frame(&message.to_frame()).await
    }

    /// The message stream. Only the first call gets messages; later calls get an empty stream.
    pub fn messages(&self) -> impl Stream<Item = Result<Message>> + use<> {
        self.messages
            .lock()
            .expect("messages lock")
            .take()
            .unwrap_or_else(|| mpsc::unbounded().1)
    }

    pub async fn stop_task(&self, task_id: &str) -> Result<()> {
        self.task_stopper()(task_id.to_owned()).await
    }

    pub fn task_stopper(
        &self,
    ) -> impl Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
    + Send
    + Sync
    + use<> {
        let inner = Arc::downgrade(&self.inner);
        move |task_id| {
            let inner = inner.clone();
            Box::pin(async move {
                inner
                    .upgrade()
                    .ok_or(Error::ProcessExited { code: None })?
                    .control_request(
                        "stop_task",
                        json!({"subtype":"stop_task","task_id":task_id}),
                    )
                    .await
                    .map(|_| ())
            })
        }
    }

    pub async fn interrupt(&self) -> Result<()> {
        self.inner
            .control_request("interrupt", json!({ "subtype": "interrupt" }))
            .await
            .map(|_| ())
    }

    /// Sends the control request `subtype` with the fields of `body`, and returns the `response`
    /// object of the CLI's success reply.
    pub async fn control(&self, subtype: &str, body: Map<String, Value>) -> Result<Value> {
        let mut request = body;
        request.insert("subtype".to_owned(), Value::String(subtype.to_owned()));
        self.inner
            .control_request(subtype, Value::Object(request))
            .await
    }

    pub fn process_group(&self) -> Arc<platform::ProcessGroup> {
        Arc::clone(&self.inner.process_group)
    }

    /// The child's pid, which is also its process group id. `None` once it has been reaped.
    pub fn pid(&self) -> Option<u32> {
        match self.inner.pid.load(Ordering::SeqCst) {
            0 => None,
            pid => Some(pid),
        }
    }

    /// Ends stdin and waits for the CLI to exit. A CLI still running after 5 s gets SIGTERM, then
    /// after another 5 s SIGKILL. Its process group is killed last.
    pub async fn close(self) {
        let inner = &self.inner;
        if let Some(task) = inner.stderr_task.lock().await.take() {
            task.abort();
        }
        if let Ok(mut stdin) = timeout(CLOSE_STEP, inner.stdin.lock()).await {
            stdin.take();
        }
        if inner.wait_exit(CLOSE_STEP).await.is_none() {
            inner.terminate();
            if inner.wait_exit(CLOSE_STEP).await.is_none() {
                inner.kill.notify_one();
                inner.wait_exit(CLOSE_STEP).await;
            }
        }
        for (_, handler) in inner.handlers.lock().expect("handlers lock").drain() {
            handler.abort();
        }
        inner.kill_process_group();
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        self.inner.kill.notify_one();
        self.inner.kill_process_group();
    }
}

/// Hands each stderr line to `callback` until the stream ends. Bytes that aren't UTF-8 are
/// replaced, and a line past the cap is cut there, so the pipe is always drained.
async fn read_stderr(stderr: impl AsyncRead + Unpin, callback: Arc<dyn Fn(&str) + Send + Sync>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        match lines::read_line(&mut reader, &mut line, MAX_STDERR_LINE_BYTES).await {
            Ok(Line::Complete) => {}
            Ok(Line::TooLong) => {
                if lines::skip_rest_of_line(&mut reader).await.is_err() {
                    break;
                }
            }
            Ok(Line::EndOfStream) | Err(_) => break,
        }
        callback(&String::from_utf8_lossy(&line));
    }
}

async fn read_frames(stdout: ChildStdout, inner: Arc<Inner>, messages: Messages) {
    let limit = inner.max_buffer_size;
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match lines::read_line(&mut reader, &mut line, limit).await {
            Ok(Line::Complete) => inner.handle_frame(&String::from_utf8_lossy(&line), &messages),
            Ok(Line::TooLong) => {
                let _ = messages.unbounded_send(Err(Error::OversizedFrame { limit }));
                inner.kill.notify_one();
                inner.kill_process_group();
                inner.fail_pending(None);
                return;
            }
            Ok(Line::EndOfStream) | Err(_) => break,
        }
    }
    let code = inner.wait_exit(Duration::MAX).await.flatten();
    inner.drain_stderr().await;
    inner.fail_pending(code);
    if code != Some(0) {
        let _ = messages.unbounded_send(Err(Error::ProcessExited { code }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PermissionMode;
    use std::{ffi::OsString, path::PathBuf};

    #[tokio::test]
    async fn stderr_lines_survive_bad_bytes_and_long_lines() {
        let mut input = b"ok\n\xff\xfebad\n".to_vec();
        input.extend(vec![b'x'; MAX_STDERR_LINE_BYTES * 2]);
        input.extend(b"\nafter\n");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        read_stderr(
            input.as_slice(),
            Arc::new(move |line: &str| sink.lock().unwrap().push(line.to_owned())),
        )
        .await;
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            4,
            "{:?}",
            seen.iter().map(String::len).collect::<Vec<_>>()
        );
        assert_eq!(seen[0], "ok");
        assert_eq!(seen[1], "\u{fffd}\u{fffd}bad");
        assert!(seen[2].len() <= MAX_STDERR_LINE_BYTES && seen[2].starts_with('x'));
        assert_eq!(seen[3], "after");
    }

    #[tokio::test]
    async fn drop_after_close_does_not_signal_the_group_again() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/contracts");
        let prefix: Vec<OsString> = vec![
            format!("{dir}/turn.jsonl").into(),
            format!("{dir}/interrupt.jsonl").into(),
            "--hang".into(),
        ];
        let options = Options {
            cli_path: test_stubs::bin_path("claude_replay_stub"),
            cwd: std::env::temp_dir(),
            model: None,
            resume: None,
            fork: None,
            append_system_prompt: None,
            mcp_config: None,
            hooks: vec![],
            can_use_tool: None,
            env: vec![],
            permission_mode: Some(PermissionMode::BypassPermissions),
            forward_subagent_text: false,
            max_buffer_size: 2 * 1024 * 1024,
            stderr: None,
            wrap: Some(Box::new(move |program: PathBuf, args: Vec<OsString>| {
                Ok(crate::WrappedCli {
                    program,
                    args: prefix.iter().cloned().chain(args).collect(),
                    env_remove: Vec::new(),
                })
            })),
        };
        let query = Query::start(options).await.unwrap();
        let inner = Arc::clone(&query.inner);
        assert!(inner.process_group.identity().is_some());
        query.close().await;
        // Drop has run by now; a group number still held here would be signalled by any later kill
        assert!(inner.process_group.identity().is_none());
    }
}
