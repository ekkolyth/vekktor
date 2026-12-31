//! A `claude` CLI stand-in: answers control requests and replays recorded stream files, so tests
//! exercise a real child process without Claude Code.
//!
//! Usage: `claude_replay_stub <turn file> <interrupt file> [--next-turn <file>] [--usage <file>] [stub flags] [cli args]`.
use serde_json::{Value, json};
use std::{collections::VecDeque, io::BufRead as _, path::Path};

/// Removes `flag` and its value from `args` and returns the value.
fn take_flag(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == flag)?;
    let value = args.get(index + 1)?.clone();
    args.drain(index..=index + 1);
    Some(value)
}

/// The lines of `file` to print, with the session id the runner chose substituted; the real CLI
/// reports it up front.
fn replay(file: &Path, session_id: Option<&str>) -> VecDeque<String> {
    let text = std::fs::read_to_string(file)
        .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut frame = match (session_id, serde_json::from_str::<Value>(line)) {
                (Some(_), Ok(frame)) => frame,
                _ => return line.to_owned(),
            };
            if let (Some(id), Some(slot)) = (session_id, frame.get_mut("session_id")) {
                if slot.is_string() {
                    *slot = json!(id);
                }
            }
            frame.to_string()
        })
        .collect()
}

/// Prints lines until one is a `control_request`, then stops: the rest waits for the reply, as
/// the real CLI does.
fn play(lines: &mut VecDeque<String>) {
    while let Some(line) = lines.pop_front() {
        println!("{line}");
        let is_request = serde_json::from_str::<Value>(&line)
            .is_ok_and(|frame| frame["type"] == "control_request");
        if is_request {
            return;
        }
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
    if args.iter().any(|a| a == "--reject-bypass")
        && args
            .iter()
            .any(|a| a == "--permission-mode=bypassPermissions")
    {
        eprintln!("bypassPermissions disabled by policy");
        std::process::exit(1);
    }
    args.retain(|a| a != "--reject-bypass");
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
    let mut held = VecDeque::new();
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
                    held = replay(Path::new(file), session_id.as_deref());
                    play(&mut held);
                }
            }
            "control_response" => play(&mut held),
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
                    held = replay(Path::new(&interrupt), session_id.as_deref());
                    play(&mut held);
                }
            }
            _ => {}
        }
    }
}
