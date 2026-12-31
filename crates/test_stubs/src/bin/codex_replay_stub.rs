//! A Codex app-server stand-in: answers requests from `responses.json` and replays recorded
//! notification files, so tests exercise a real child process without Codex.
use serde_json::{Value, json};
use std::{
    io::BufRead as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

const STUB_FLAGS: [&str; 3] = [
    "--honor-exclude-turns",
    "--preserve-ids",
    "--exit-after-replay",
];

struct Stub {
    directory: PathBuf,
    hang: bool,
    preserve_ids: bool,
    exit_after_replay: bool,
    thread_id: Mutex<String>,
    turn_id: String,
    playback: AtomicU64,
}

impl Stub {
    /// The recordings came from separate turns. Keep every replayed event on the thread and turn
    /// that the responses of this process returned.
    fn bind_turn(&self, line: &str) -> String {
        let Ok(mut frame) = serde_json::from_str::<Value>(line) else {
            return line.to_owned();
        };
        let thread_id = self.thread_id.lock().expect("thread id lock").clone();
        if let Some(params) = frame.get_mut("params") {
            if let Some(id) = params.pointer_mut("/thread/id").filter(|id| is_set(id)) {
                *id = json!(thread_id);
            }
            if let Some(id) = params.get_mut("threadId").filter(|id| is_set(id)) {
                *id = json!(thread_id);
            }
            if let Some(id) = params.get_mut("turnId").filter(|id| is_set(id)) {
                *id = json!(self.turn_id);
            }
            if let Some(id) = params.pointer_mut("/turn/id").filter(|id| is_set(id)) {
                *id = json!(self.turn_id);
            }
        }
        frame.to_string()
    }

    /// Prints each line of `file` 10 ms apart. A later replay supersedes this one. Returns false
    /// when it was superseded before the end.
    fn replay(&self, file: &Path, bind: bool) -> bool {
        let current = self.playback.fetch_add(1, Ordering::SeqCst) + 1;
        if self.hang {
            return true;
        }
        let text = std::fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        for line in text.trim_end().split('\n') {
            thread::sleep(Duration::from_millis(10));
            if self.playback.load(Ordering::SeqCst) != current {
                return false;
            }
            if bind {
                println!("{}", self.bind_turn(line));
            } else {
                println!("{line}");
            }
        }
        true
    }

    /// With `--exit-after-replay`, exits once the turn's replay, or the interrupt replay that
    /// superseded it, has printed its last line.
    fn finish_replay(&self, finished: bool) {
        if finished && self.exit_after_replay {
            std::process::exit(0);
        }
    }
}

fn replay_in_background(stub: &Arc<Stub>, file: PathBuf) {
    let stub = Arc::clone(stub);
    thread::spawn(move || {
        let finished = stub.replay(&file, !stub.preserve_ids);
        stub.finish_replay(finished);
    });
}

/// Whether a line of `file` is a server request, which the client has to answer.
fn holds_server_request(file: &Path) -> bool {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|frame| frame.get("id").is_some() && frame.get("method").is_some())
}

fn is_set(id: &Value) -> bool {
    !matches!(id, Value::Null | Value::Bool(false)) && id != ""
}

/// Forks a long-lived child that stays in this process group, records its pid, and exits without it.
#[cfg(unix)]
fn leave_grandchild_and_exit(pid_file: &str) -> ! {
    // SAFETY: the stub is single-threaded here. The child only closes its standard streams, so it
    // does not hold the parent's pipes open, then sleeps and exits without running destructors.
    let grandchild = unsafe { libc::fork() };
    assert!(grandchild >= 0, "fork grandchild");
    if grandchild == 0 {
        unsafe {
            libc::close(0);
            libc::close(1);
            libc::close(2);
            libc::sleep(300);
            libc::_exit(0);
        }
    }
    std::fs::write(pid_file, grandchild.to_string()).expect("write grandchild pid");
    std::process::exit(0);
}

/// Starts a long-lived copy of this stub that only sleeps, records its pid, and exits without it.
/// The copy's parent pid stays this process's, which is how a Windows group kill finds it.
#[cfg(windows)]
#[allow(clippy::disallowed_methods)]
fn leave_grandchild_and_exit(pid_file: &str) -> ! {
    use std::process::{Command, Stdio};
    let grandchild = Command::new(std::env::current_exe().expect("own path"))
        .arg(SLEEP_FLAG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn grandchild");
    std::fs::write(pid_file, grandchild.id().to_string()).expect("write grandchild pid");
    std::process::exit(0);
}

/// Makes the stub sleep instead of replaying; see `leave_grandchild_and_exit`.
#[cfg(windows)]
const SLEEP_FLAG: &str = "--sleep-as-grandchild";

fn main() {
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some(SLEEP_FLAG) {
        std::thread::sleep(std::time::Duration::from_secs(300));
        return;
    }
    let mut args = std::env::args().skip(1);
    let directory = PathBuf::from(
        args.next()
            .expect("usage: codex_replay_stub <directory> [flags]"),
    );
    let args: Vec<String> = args.collect();
    if let Some(index) = args.iter().position(|arg| arg == "--grandchild-pid-file") {
        let pid_file = args
            .get(index + 1)
            .expect("--grandchild-pid-file needs a path")
            .clone();
        leave_grandchild_and_exit(&pid_file);
    }
    let honor_exclude_turns = args.iter().any(|arg| arg == "--honor-exclude-turns");
    let exit_after_replay = args.iter().any(|arg| arg == "--exit-after-replay");
    let preserve_ids = args.iter().any(|arg| arg == "--preserve-ids");
    let cli = test_stubs::parse_stub_args(
        args.into_iter()
            .filter(|arg| !STUB_FLAGS.contains(&arg.as_str())),
    );
    test_stubs::report(&cli.report, &test_stubs::startup_report(&cli.cli_args));
    if let Some(code) = cli.exit_code {
        std::process::exit(code);
    }

    let responses: Value = serde_json::from_str(
        &std::fs::read_to_string(directory.join("responses.json")).expect("read responses.json"),
    )
    .expect("parse responses.json");
    let stub = Arc::new(Stub {
        turn_id: responses["turn/start"]["turn"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        directory,
        hang: cli.hang,
        preserve_ids,
        exit_after_replay,
        thread_id: Mutex::new(String::new()),
        playback: AtomicU64::new(0),
    });
    let mut initialized = false;
    let mut resume = false;
    // the turn replay that waits for the reply to a replayed server request
    let mut deferred_turn: Option<PathBuf> = None;

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        test_stubs::report(&cli.report, &request);
        // an answer to one of the replayed server requests; the report keeps it for the test
        if request.get("method").is_none() {
            if let Some(file) = deferred_turn.take() {
                replay_in_background(&stub, file);
            }
            continue;
        }
        let method = request["method"].as_str().unwrap_or_default();
        if method == "initialized" {
            initialized = true;
            continue;
        }
        if !initialized && method != "initialize" {
            std::process::exit(2);
        }
        if method == "thread/backgroundTerminals/list" && responses.get(method).is_none() {
            println!("{}", json!({"id":request["id"],"result":{"data":[]}}));
            continue;
        }
        let Some(response) = responses.get(method) else {
            std::process::exit(2)
        };
        if method == "thread/start" || method == "thread/resume" {
            *stub.thread_id.lock().expect("thread id lock") = response["thread"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            resume = method == "thread/resume";
        }
        let mut waits_for_reply = false;
        if method == "turn/start" {
            let before_turn_response = stub.directory.join("before-turn-response.jsonl");
            if before_turn_response.exists() {
                stub.replay(&before_turn_response, !stub.preserve_ids);
                waits_for_reply = holds_server_request(&before_turn_response);
            }
        }
        if response.get("error").is_some_and(|error| !error.is_null()) {
            println!(
                "{}",
                json!({ "id": request["id"], "error": response["error"] })
            );
            continue;
        }
        let mut response = response.clone();
        if honor_exclude_turns
            && method == "thread/resume"
            && request["params"]["excludeTurns"] == json!(true)
        {
            if let Some(thread) = response.get_mut("thread").and_then(Value::as_object_mut) {
                thread.remove("turns");
            }
        }
        println!("{}", json!({ "id": request["id"], "result": response }));
        if method == "turn/start" {
            let file = stub
                .directory
                .join(if resume { "resume.jsonl" } else { "turn.jsonl" });
            if waits_for_reply {
                deferred_turn = Some(file);
            } else {
                replay_in_background(&stub, file);
            }
        }
        if method == "turn/interrupt" {
            let stub = Arc::clone(&stub);
            let file = stub.directory.join("interrupt.jsonl");
            thread::spawn(move || {
                let finished = stub.replay(&file, true);
                stub.finish_replay(finished);
            });
        }
    }
}
