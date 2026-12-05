//! A `claude` CLI stand-in: answers control requests and replays recorded stream files, so tests
//! exercise a real child process without Claude Code.
//!
//! Usage: `claude_replay_stub <turn file> <interrupt file> [--next-turn <file>] [--usage <file>] [stub flags] [cli args]`.
use serde_json::{Value, json};
use std::{io::BufRead as _, path::Path};

/// Removes `flag` and its value from `args` and returns the value.
fn take_flag(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == flag)?;
    let value = args.get(index + 1)?.clone();
    args.drain(index..=index + 1);
    Some(value)
}

/// Prints each line of `file`; the real CLI reports the session the runner chose up front.
fn replay(file: &Path, session_id: Option<&str>) {
    let text = std::fs::read_to_string(file)
        .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut frame = match (session_id, serde_json::from_str::<Value>(line)) {
            (Some(_), Ok(frame)) => frame,
            _ => {
                println!("{line}");
                continue;
            }
        };
        if let (Some(id), Some(slot)) = (session_id, frame.get_mut("session_id")) {
            if slot.is_string() {
                *slot = json!(id);
            }
        }
        println!("{frame}");
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    assert!(
        args.len() >= 2,
        "usage: claude_replay_stub <turn file> <interrupt file> [flags]"
    );
    let turn = args.remove(0);
    let interrupt = args.remove(0);
    let next_turn = take_flag(&mut args, "--next-turn");
    let usage: Option<Value> = take_flag(&mut args, "--usage").map(|path| {
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read usage file"))
            .expect("parse usage file")
    });
    let cli = test_stubs::parse_stub_args(args);
    let session_id = cli
        .cli_args
        .iter()
        .find_map(|arg| arg.strip_prefix("--session-id="))
        .map(str::to_owned);
    test_stubs::report(&cli.report, &test_stubs::startup_report(&cli.cli_args));
    if let Some(code) = cli.exit_code {
        std::process::exit(code);
    }

    let mut prompts = 0;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        test_stubs::report(&cli.report, &request);
        match request["type"].as_str().unwrap_or_default() {
            "user" => {
                let file = match &next_turn {
                    Some(next) if prompts > 0 => next,
                    _ => &turn,
                };
                prompts += 1;
                if !cli.hang {
                    replay(Path::new(file), session_id.as_deref());
                }
            }
            "control_request" => {
                let subtype = request["request"]["subtype"].as_str().unwrap_or_default();
                let response = match (&usage, subtype) {
                    (Some(usage), "get_usage") => usage.clone(),
                    _ => json!({}),
                };
                println!(
                    "{}",
                    json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "success",
                            "request_id": request["request_id"],
                            "response": response,
                        },
                    })
                );
                if subtype == "interrupt" && !cli.hang {
                    replay(Path::new(&interrupt), session_id.as_deref());
                }
            }
            _ => {}
        }
    }
}
