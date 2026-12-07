//! The `claude` child process: its command line, its environment and its bounded stdout reader.
use crate::{Error, Options, WrappedCli};
use std::{ffi::OsString, process::Stdio};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt as _},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
};

pub(crate) fn build_args(options: &Options) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["--output-format", "stream-json", "--verbose"]
        .map(OsString::from)
        .into();
    if let Some(prompt) = &options.append_system_prompt {
        args.push(format!("--append-system-prompt={prompt}").into());
    }
    if let Some(model) = &options.model {
        args.push(format!("--model={model}").into());
    }
    if options.can_use_tool.is_some() {
        args.push("--permission-prompt-tool=stdio".into());
    }
    if let Some(mode) = options.permission_mode {
        args.push(format!("--permission-mode={}", mode.as_arg()).into());
    }
    if let Some(session) = &options.resume {
        args.push(format!("--resume={session}").into());
    }
    if let Some(config) = &options.mcp_config {
        args.push("--mcp-config".into());
        args.push(config.to_string().into());
    }
    args.push("--input-format".into());
    args.push("stream-json".into());
    args
}

pub(crate) struct Spawned {
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub stderr: Option<ChildStderr>,
}

pub(crate) fn spawn(options: &Options) -> Result<Spawned, Error> {
    let args = build_args(options);
    let WrappedCli {
        program,
        args,
        env_remove,
    } = match &options.wrap {
        Some(wrap) => wrap(options.cli_path.clone(), args).map_err(Error::Wrap)?,
        None => WrappedCli {
            program: options.cli_path.clone(),
            args,
            env_remove: Vec::new(),
        },
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&options.cwd)
        .env_remove("CLAUDECODE")
        .env("CLAUDE_CODE_ENTRYPOINT", "sdk-rs")
        .envs(options.env.iter().map(|(key, value)| (key, value)))
        .env("CLAUDE_AGENT_SDK_VERSION", env!("CARGO_PKG_VERSION"))
        .env("PWD", &options.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    platform::own_group(command.as_std_mut());
    for name in env_remove {
        command.env_remove(name);
    }
    if options.stderr.is_some() {
        command.stderr(Stdio::piped());
    }
    let mut child = command.spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Error::CliNotFound(options.cli_path.clone()),
        _ => Error::Spawn(error),
    })?;
    let missing_pipe = |name: &str| {
        Error::Spawn(std::io::Error::other(format!(
            "the Claude Code process has no {name}"
        )))
    };
    Ok(Spawned {
        stdin: child.stdin.take().ok_or_else(|| missing_pipe("stdin"))?,
        stdout: child.stdout.take().ok_or_else(|| missing_pipe("stdout"))?,
        stderr: child.stderr.take(),
        child,
    })
}

pub(crate) enum Line {
    Complete,
    TooLong,
    EndOfStream,
}

/// Reads up to the next `\n` into `line` (without the `\n` or a trailing `\r`), never holding more
/// than `limit` bytes. A last line with no `\n` counts as complete.
pub(crate) async fn read_line(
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
        let chunk = newline.unwrap_or(available.len());
        if line.len() + chunk > limit {
            return Ok(Line::TooLong);
        }
        line.extend_from_slice(&available[..chunk]);
        reader.consume(chunk + usize::from(newline.is_some()));
        if newline.is_some() {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Line::Complete);
        }
    }
}

/// Discards the rest of a line that [`read_line`] found too long, up to and including its `\n`.
pub(crate) async fn skip_rest_of_line(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> std::io::Result<()> {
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

    #[test]
    fn resume_and_mcp_config_reach_the_command_line() {
        let options = Options {
            cli_path: "claude".into(),
            cwd: "/".into(),
            model: None,
            resume: Some("session-1".into()),
            append_system_prompt: None,
            mcp_config: Some(serde_json::json!({"mcpServers": {}})),
            hooks: Vec::new(),
            can_use_tool: None,
            env: Vec::new(),
            wrap: None,
            permission_mode: None,
            forward_subagent_text: false,
            max_buffer_size: 1024,
            stderr: None,
        };
        let args: Vec<String> = build_args(&options)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "--output-format",
                "stream-json",
                "--verbose",
                "--resume=session-1",
                "--mcp-config",
                r#"{"mcpServers":{}}"#,
                "--input-format",
                "stream-json",
            ]
        );
    }
}
