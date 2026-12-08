use std::{io::Write as _, path::PathBuf};

/// Where `cargo build -p test_stubs` put the stub binary `name`. The repo's `build.build-dir` keeps
/// test executables away from the target folder, so the folder is found from the workspace layout
/// (or `CARGO_TARGET_DIR`) as well as from the test executable's own location.
pub fn bin_path(name: &str) -> PathBuf {
    let name = &format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let mut candidates = Vec::new();
    let exe = std::env::current_exe().expect("test executable path");
    if let Some(profile_dir) = exe.parent().and_then(|deps| deps.parent()) {
        candidates.push(profile_dir.join(name));
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    candidates.push(target_dir.join(profile).join(name));
    match candidates.iter().find(|path| path.exists()) {
        Some(path) => path.clone(),
        None => panic!(
            "{name} is missing (looked in {candidates:?}); run `cargo build -p test_stubs` first"
        ),
    }
}

pub struct StubArgs {
    pub cli_args: Vec<String>,
    pub exit_code: Option<i32>,
    pub hang: bool,
    pub report: Option<PathBuf>,
}

/// Strips `--exit-code N`, `--stderr MSG` (printed at once), `--hang` and `--echo-args PATH`; the rest are `cli_args`.
pub fn parse_stub_args(args: impl IntoIterator<Item = String>) -> StubArgs {
    let mut parsed = StubArgs {
        cli_args: Vec::new(),
        exit_code: None,
        hang: false,
        report: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--exit-code" => parsed.exit_code = args.next().and_then(|value| value.parse().ok()),
            "--stderr" => eprintln!("{}", args.next().unwrap_or_default()),
            "--hang" => parsed.hang = true,
            "--echo-args" => parsed.report = args.next().map(PathBuf::from),
            _ => parsed.cli_args.push(arg),
        }
    }
    parsed
}

/// Appends `value` as one JSON line when `path` is set.
pub fn report(path: &Option<PathBuf>, value: &serde_json::Value) {
    let Some(path) = path else { return };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open report file");
    writeln!(file, "{value}").expect("write report line");
}

/// The first report line of a stub: its arguments, its pid and the environment variables tests check.
pub fn startup_report(cli_args: &[String]) -> serde_json::Value {
    let env = |name: &str| std::env::var(name).ok();
    serde_json::json!({
        "args": cli_args,
        "pid": std::process::id(),
        "env": {
            "agentKey": env("AGENT_KEY"),
            "claudeToken": env("CLAUDE_CODE_OAUTH_TOKEN"),
            "mcpNonblocking": env("MCP_CONNECTION_NONBLOCKING"),
            "openaiKey": env("OPENAI_API_KEY"),
            "openaiUrl": env("OPENAI_BASE_URL"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stub_flags_and_keeps_the_rest() {
        let parsed = parse_stub_args(
            ["a", "--exit-code", "3", "--hang", "--echo-args", "/r", "b"].map(String::from),
        );
        assert_eq!(parsed.cli_args, ["a", "b"]);
        assert_eq!(parsed.exit_code, Some(3));
        assert!(parsed.hang);
        assert_eq!(parsed.report, Some(PathBuf::from("/r")));
    }
}
