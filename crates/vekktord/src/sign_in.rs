use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use codex_app_server::CodexClient;
use codex_app_server::generated::clientrequest::LoginAccountParams;
use codex_app_server::generated::loginaccountresponse::LoginAccountResponse;
use codex_app_server::generated::servernotification::AccountLoginCompletedNotification;
use futures::StreamExt as _;
use laravel::http::client;
use laravel::str::Ulid;
use laravel::time::ToSpan;
use protocol::ProviderTaskStatus;
use protocol::cli::last_error_line;
use protocol::text::strip_terminal_codes;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::diagnostics::{self, DIAGNOSTIC_LIMIT};
use crate::provider_sandbox;
use crate::provider_status;
use crate::provider_tasks;
use crate::usage;

pub const CLAUDE_SIGN_IN_FAILED: &str = "Claude sign-in didn't finish. Start again.";
pub const CODEX_SIGN_IN_FAILED: &str =
    "Codex sign-in failed. Check the managed installation and try again.";
const CODEX_LINK_ERROR: &str = "That isn't the link from this sign-in. Start again.";

const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const URL_TIMEOUT: Duration = Duration::from_secs(60);
const POLL_EVERY: Duration = Duration::from_secs(1);
const LOGIN_COMPLETED_SECONDS: i64 = 60;
const CODEX_START_TIMEOUT_SECONDS: i64 = 20;
const OUTPUT_KEEP_BYTES: usize = 64 * 1024;
const MAX_CODE_LENGTH: usize = 2_048;
const AUTH_LINK: &str = "https://claude.ai/oauth/authorize?";

/// Unix uses a pseudo-terminal. Windows sends the pasted code over the native CLI pipe.
pub async fn claude(task_id: Ulid, bin: &Path) -> laravel::Result<()> {
    let home = crate::home::user_home();
    let (program, arguments) = if cfg!(windows) {
        (
            bin,
            vec![OsString::from("auth"), "login".into(), "--claudeai".into()],
        )
    } else {
        (
            Path::new("script"),
            script_arguments(bin).into_iter().map(Into::into).collect(),
        )
    };
    let wrapped =
        match provider_sandbox::wrap(protocol::Provider::Claude, program, &arguments, &home) {
            Ok(wrapped) => wrapped,
            Err(error) => {
                tracing::warn!(error = %error, "failed to sandbox claude sign-in");
                return fail(task_id, CLAUDE_SIGN_IN_FAILED).await;
            }
        };
    let outcome = claude_flow(task_id, &wrapped, &home).await;
    if let Some(dir) = wrapped.temp_dir {
        tokio::fs::remove_dir_all(dir).await.ok();
    }
    outcome
}

async fn claude_flow(
    task_id: Ulid,
    wrapped: &sandbox::WrappedCommand,
    home: &Path,
) -> laravel::Result<()> {
    let started = Instant::now();
    let mut command = tokio::process::Command::new(&wrapped.program);
    for name in &wrapped.env_remove {
        command.env_remove(name);
    }
    command
        .args(&wrapped.args)
        .current_dir(home)
        .envs(provider_sandbox::env(protocol::Provider::Claude))
        .env("TERM", "xterm-256color")
        .env("COLUMNS", "400")
        .env("LINES", "60")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    platform::own_group(command.as_std_mut());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::warn!(error = %error, "failed to start claude sign-in");
            return fail(task_id, CLAUDE_SIGN_IN_FAILED).await;
        }
    };
    let group = child.id();
    let mut stdin = child.stdin.take();
    let (sender, mut chunks) = mpsc::unbounded_channel();
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(forward(stdout, sender.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(forward(stderr, sender));
    }
    let mut output = String::new();

    let url_deadline = started + URL_TIMEOUT;
    let url = loop {
        if let Some(url) = authorize_url(&output) {
            break url;
        }
        match tokio::time::timeout_at(url_deadline, chunks.recv()).await {
            Ok(Some(chunk)) => append(&mut output, &chunk),
            Ok(None) | Err(_) => {
                terminate(group);
                return fail(task_id, CLAUDE_SIGN_IN_FAILED).await;
            }
        }
    };
    provider_tasks::set(task_id, ProviderTaskStatus::Running, None, None).await?;
    provider_tasks::set(task_id, ProviderTaskStatus::Waiting, Some(url), None).await?;

    let deadline = started + SIGN_IN_TIMEOUT;
    let mut exited = false;
    let mut poll = tokio::time::interval(POLL_EVERY);
    let code = loop {
        tokio::select! {
            chunk = chunks.recv(), if !exited => match chunk {
                Some(chunk) => append(&mut output, &chunk),
                None => exited = true,
            },
            _ = poll.tick() => {
                if Instant::now() >= deadline {
                    terminate(group);
                    return fail(task_id, CLAUDE_SIGN_IN_FAILED).await;
                }
                if provider_tasks::is_canceled(task_id).await? {
                    // script receives SIGTERM and closes its PTY, which hangs up the CLI
                    terminate(group);
                    return Ok(());
                }
                if let Some(code) = provider_tasks::take_response(task_id).await? {
                    break code;
                }
            }
        }
    };
    let enter = if cfg!(windows) { "\r\n" } else { "\r" };
    let typed = match stdin.as_mut() {
        Some(stdin) if !exited && is_valid_code(&code) => stdin
            .write_all(format!("{code}{enter}").as_bytes())
            .await
            .and(stdin.flush().await)
            .is_ok(),
        _ => false,
    };
    if !typed {
        terminate(group);
        return fail(task_id, CLAUDE_SIGN_IN_FAILED).await;
    }

    let drained = tokio::time::timeout_at(deadline, async {
        while let Some(chunk) = chunks.recv().await {
            append(&mut output, &chunk);
        }
        child.wait().await
    })
    .await;
    let status = match drained {
        Ok(Ok(status)) => status,
        Ok(Err(_)) | Err(_) => {
            terminate(group);
            return fail(task_id, CLAUDE_SIGN_IN_FAILED).await;
        }
    };
    if status.success() {
        provider_tasks::set(task_id, ProviderTaskStatus::Completed, None, None).await?;
        refresh_status().await;
        return Ok(());
    }
    let error = claude_error(&output, &code);
    fail(task_id, error.as_deref().unwrap_or(CLAUDE_SIGN_IN_FAILED)).await
}

/// util-linux `script` takes the command as one shell string; BSD `script` takes it as words.
fn script_arguments(bin: &Path) -> Vec<String> {
    let words = [bin.to_string_lossy().into_owned()]
        .into_iter()
        .chain(["auth", "login", "--claudeai"].map(str::to_owned));
    if cfg!(target_os = "macos") {
        ["-q".to_owned(), "/dev/null".to_owned()]
            .into_iter()
            .chain(words)
            .collect()
    } else {
        let command = words.map(|word| shell_word(&word)).collect::<Vec<_>>();
        vec![
            "-q".to_owned(),
            "-e".to_owned(),
            "-c".to_owned(),
            format!("exec {}", command.join(" ")),
            "/dev/null".to_owned(),
        ]
    }
}

fn shell_word(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

async fn forward(mut stream: impl AsyncRead + Unpin, sender: mpsc::UnboundedSender<Vec<u8>>) {
    let mut buffer = vec![0u8; 8192];
    while let Ok(read) = stream.read(&mut buffer).await {
        if read == 0 || sender.send(buffer[..read].to_vec()).is_err() {
            break;
        }
    }
}

/// Keeps the last 64 KiB of output.
fn append(output: &mut String, chunk: &[u8]) {
    output.push_str(&String::from_utf8_lossy(chunk));
    if output.len() > OUTPUT_KEEP_BYTES {
        let mut cut = output.len() - OUTPUT_KEEP_BYTES;
        while !output.is_char_boundary(cut) {
            cut += 1;
        }
        output.drain(..cut);
    }
}

/// The first OSC 8 hyperlink that is exactly an authorize link, else a plain-text link followed
/// by whitespace (a link still being written has nothing after it yet).
fn authorize_url(output: &str) -> Option<String> {
    for link in output.split("\u{1b}]8;").skip(1) {
        let end = [link.find('\u{7}'), link.find("\u{1b}\\")]
            .into_iter()
            .flatten()
            .min();
        let (Some(end), Some(params_end)) = (end, link.find(';')) else {
            continue;
        };
        if end < params_end {
            continue;
        }
        let value = &link[params_end + 1..end];
        if auth_link_at(value, 0).is_some_and(|length| length == value.len()) {
            return Some(value.to_owned());
        }
    }
    let plain = strip_terminal_codes(output);
    let start = plain.find(AUTH_LINK)?;
    let length = auth_link_at(&plain, start)?;
    plain[start + length..]
        .chars()
        .next()
        .filter(|next| next.is_whitespace())
        .map(|_| plain[start..start + length].to_owned())
}

/// The length of the authorize link starting at `start`: the prefix and at least one
/// non-space character.
fn auth_link_at(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix(AUTH_LINK)?;
    let query = rest.find(char::is_whitespace).unwrap_or(rest.len());
    (query > 0).then_some(AUTH_LINK.len() + query)
}

/// 1–2,048 printable ASCII characters, no spaces.
fn is_valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_CODE_LENGTH
        && code.bytes().all(|byte| (b'!'..=b'~').contains(&byte))
}

/// The CLI's last error line, links left out, with the code and any token redacted.
fn claude_error(output: &str, code: &str) -> Option<String> {
    let plain = strip_terminal_codes(output);
    let lines: Vec<&str> = plain
        .split(['\r', '\n'])
        .filter(|line| !line.contains("://"))
        .collect();
    let line = last_error_line(&lines.join("\n"))?;
    Some(
        diagnostics::redact(&line, &[code.to_owned()])
            .chars()
            .take(DIAGNOSTIC_LIMIT)
            .collect(),
    )
}

/// Ends the group the sign-in child leads (`platform::own_group`).
fn terminate(group: Option<u32>) {
    if let Some(group) = group {
        platform::terminate_group(group).ok();
    }
}

async fn fail(task_id: Ulid, error: &str) -> laravel::Result<()> {
    provider_tasks::set(
        task_id,
        ProviderTaskStatus::Failed,
        None,
        Some(error.to_owned()),
    )
    .await?;
    Ok(())
}

async fn refresh_status() {
    if let Err(error) = provider_status::refresh().await {
        tracing::warn!(error = %error, "failed to refresh provider status");
    }
}

/// Codex's own ChatGPT sign-in through its app-server. The browser lands on Codex's callback on
/// the runner, which another machine can't reach, so the user pastes that address and the
/// daemon opens it here.
pub async fn codex(task_id: Ulid, codex_bin: &Path) -> laravel::Result<()> {
    let client = match usage::spawn_codex(codex_bin) {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(error = %error, "failed to start codex");
            return fail(task_id, CODEX_SIGN_IN_FAILED).await;
        }
    };
    let outcome = codex_flow(task_id, &client).await;
    client.shutdown().await;
    match outcome {
        Ok(CodexOutcome::Completed) => {
            provider_tasks::set(task_id, ProviderTaskStatus::Completed, None, None).await?;
            refresh_status().await;
            Ok(())
        }
        Ok(CodexOutcome::Canceled) => Ok(()),
        Ok(CodexOutcome::Failed { error, response }) => {
            let mut credentials = diagnostics::environment_credentials(std::env::vars());
            if let Some(response) = response {
                credentials.extend(query_value(&response, "code"));
                credentials.push(response);
            }
            fail(task_id, &diagnostics::redact(&error, &credentials)).await
        }
        Err(error) => {
            tracing::warn!(error = %error, "failed to sign in to codex");
            fail(task_id, CODEX_SIGN_IN_FAILED).await
        }
    }
}

enum CodexOutcome {
    Completed,
    Canceled,
    Failed {
        error: String,
        response: Option<String>,
    },
}

impl CodexOutcome {
    fn failed(error: &str, response: Option<String>) -> Self {
        Self::Failed {
            error: error.to_owned(),
            response,
        }
    }
}

async fn codex_flow(task_id: Ulid, client: &CodexClient) -> laravel::Result<CodexOutcome> {
    let started = Instant::now();
    let mut notifications = client.notifications();
    let login = laravel::task::timeout(CODEX_START_TIMEOUT_SECONDS.seconds(), async {
        usage::initialize_codex(client).await?;
        let params = LoginAccountParams::Chatgpt {
            app_brand: None,
            codex_streamlined_login: None,
            use_hosted_login_success_page: None,
        };
        let login = client
            .request::<_, LoginAccountResponse>("account/login/start", params)
            .await?;
        anyhow::Ok(login)
    })
    .await;
    let login = match login {
        Ok(Ok(login)) => login,
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "failed to start codex login");
            return Ok(CodexOutcome::failed(CODEX_SIGN_IN_FAILED, None));
        }
        Err(_) => return Ok(CodexOutcome::failed(CODEX_SIGN_IN_FAILED, None)),
    };
    let LoginAccountResponse::Chatgpt { auth_url, login_id } = login else {
        return Ok(CodexOutcome::failed(CODEX_SIGN_IN_FAILED, None));
    };
    let Some(redirect_uri) = query_value(&auth_url, "redirect_uri") else {
        return Ok(CodexOutcome::failed(CODEX_SIGN_IN_FAILED, None));
    };
    provider_tasks::set(task_id, ProviderTaskStatus::Running, None, None).await?;
    provider_tasks::set(
        task_id,
        ProviderTaskStatus::Waiting,
        Some(auth_url.to_owned()),
        None,
    )
    .await?;

    let deadline = started + SIGN_IN_TIMEOUT;
    let mut poll = tokio::time::interval(POLL_EVERY);
    let response = loop {
        poll.tick().await;
        if Instant::now() >= deadline {
            return Ok(CodexOutcome::failed(CODEX_SIGN_IN_FAILED, None));
        }
        if provider_tasks::is_canceled(task_id).await? {
            return Ok(CodexOutcome::Canceled);
        }
        if let Some(response) = provider_tasks::take_response(task_id).await? {
            break response;
        }
    };
    if !response.starts_with(&format!("{redirect_uri}?")) {
        return Ok(CodexOutcome::failed(CODEX_LINK_ERROR, Some(response)));
    }
    // the callback's host is this runner's loopback, so opening it here finishes Codex's login
    if let Err(error) = client::get(response.as_str())
        .timeout(LOGIN_COMPLETED_SECONDS.seconds())
        .await
    {
        tracing::warn!(error = %error, "failed to open codex callback");
    }
    let completed = laravel::task::timeout(LOGIN_COMPLETED_SECONDS.seconds(), async {
        while let Some(notification) = notifications.next().await {
            let Ok(frame) = serde_json::to_value(&notification) else {
                continue;
            };
            if frame["method"] != "account/login/completed" {
                continue;
            }
            let Ok(params) = serde_json::from_value::<AccountLoginCompletedNotification>(
                frame["params"].clone(),
            ) else {
                continue;
            };
            if params.login_id.as_deref().is_none_or(|got| got == login_id) {
                return Some(params);
            }
        }
        None
    })
    .await;
    Ok(match completed {
        Ok(Some(params)) if params.success => CodexOutcome::Completed,
        Ok(Some(params)) => CodexOutcome::Failed {
            error: params
                .error
                .filter(|error| !error.trim().is_empty())
                .unwrap_or_else(|| CODEX_SIGN_IN_FAILED.to_owned()),
            response: Some(response),
        },
        Ok(None) | Err(_) => CodexOutcome::failed(CODEX_SIGN_IN_FAILED, Some(response)),
    })
}

/// A query parameter of `url`, percent-decoded.
fn query_value(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        .map(percent_decode)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(if bytes[index] == b'+' {
                    b' '
                } else {
                    bytes[index]
                });
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

pub async fn change_login(provider: protocol::Provider, key: Option<String>) -> anyhow::Result<()> {
    let home = crate::git::runner_home();
    match provider {
        protocol::Provider::Claude => {
            let root = home.join("providers");
            if let Some(key) = key {
                return providers::claude::change_key(root, Some(key)).await;
            }
            if providers::claude::api_key(root.clone()).await.is_some() {
                return providers::claude::change_key(root, None).await;
            }
            let result = provider_sandbox::run(
                provider,
                ["claude", "auth", "logout"],
                &crate::home::user_home(),
                10,
            )
            .await
            .map_err(|_| anyhow::anyhow!("Could not run Claude logout"))?;
            anyhow::ensure!(result.successful(), "Claude logout failed");
        }
        protocol::Provider::Codex => {
            let binary = crate::codex_install::executable(&home)
                .ok_or_else(|| anyhow::anyhow!("Missing managed Codex"))?;
            let client = usage::spawn_codex(&binary)?;
            let result = laravel::task::timeout(15.seconds(), async {
                usage::initialize_codex(&client).await?;
                if let Some(api_key) = key {
                    let response = client
                        .request::<_, LoginAccountResponse>(
                            "account/login/start",
                            LoginAccountParams::ApiKey { api_key },
                        )
                        .await?;
                    anyhow::ensure!(
                        matches!(response, LoginAccountResponse::ApiKey),
                        "Unexpected login response"
                    );
                } else {
                    client
                        .request::<_, serde_json::Value>("account/logout", serde_json::json!({}))
                        .await?;
                }
                anyhow::Ok(())
            })
            .await;
            client.shutdown().await;
            result.map_err(|_| anyhow::anyhow!("Codex login timed out"))??;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authorize_link_needs_whitespace_after_it() {
        assert_eq!(
            authorize_url("Use this\nhttps://claude.ai/oauth/authorize?state=x \n").as_deref(),
            Some("https://claude.ai/oauth/authorize?state=x")
        );
        assert_eq!(
            authorize_url("https://claude.ai/oauth/authorize?state=x"),
            None
        );
        let hyperlink = "\u{1b}]8;;https://claude.ai/oauth/authorize?a=1\u{7}click\u{1b}]8;;\u{7}";
        assert_eq!(
            authorize_url(hyperlink).as_deref(),
            Some("https://claude.ai/oauth/authorize?a=1")
        );
    }

    #[test]
    fn a_code_is_printable_ascii_without_spaces() {
        assert!(is_valid_code("abc#123_~"));
        assert!(!is_valid_code(""));
        assert!(!is_valid_code("a b"));
        assert!(!is_valid_code(&"x".repeat(MAX_CODE_LENGTH + 1)));
    }

    #[test]
    fn the_error_skips_links_and_redacts_the_code() {
        let output = "Error: https://claude.ai/failed\nError: code c0de-9 rejected sk-ant-abc_1\n";
        assert_eq!(
            claude_error(output, "c0de-9").as_deref(),
            Some("Error: code [redacted] rejected [redacted]")
        );
    }

    #[test]
    fn the_redirect_uri_is_decoded_from_the_auth_url() {
        let url = "https://auth.openai.com/oauth/authorize?client_id=a&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&state=s";
        assert_eq!(
            query_value(url, "redirect_uri").as_deref(),
            Some("http://localhost:1455/auth/callback")
        );
        assert_eq!(query_value(url, "missing"), None);
    }

    #[test]
    fn a_shell_word_survives_quotes() {
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }
}
