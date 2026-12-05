//! Starts or adopts `vekktord` through `vktr`, locally or over SSH, and asks it for pairing tokens.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use futures::future::{BoxFuture, Either};
use futures::{AsyncReadExt as _, FutureExt as _};
use protocol::PairingToken;
use protocol::cli::LaunchOutput;
use protocol::text::{last_chars, strip_terminal_codes};
use serde::de::DeserializeOwned;
use ulid::Ulid;

use crate::{Connector, Endpoint, RunnerConfig, RunnerKind};

/// The most of a failing command's stderr kept in its error.
const STDERR_LIMIT: usize = 2048;

/// `$0` is the command line; it runs under the login shell when that shell is one we know,
/// so a GUI-launched app sees the same `PATH` as a terminal.
const LOGIN_SHELL: &str = r#"case "${SHELL##*/}" in bash|zsh|ksh|fish) exec "$SHELL" -l -c "$0" ;; *) exec sh -l -c "$0" ;; esac"#;

#[derive(Clone)]
pub(crate) struct Tools {
    pub ssh: String,
    pub vktr: String,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            ssh: "ssh".into(),
            vktr: "vktr".into(),
        }
    }
}

pub async fn launch(config: &RunnerConfig) -> Result<Endpoint> {
    launch_with(config, &Tools::default()).await
}

/// The one-time pairing token; `Runner` exchanges it at `POST /api/pair` for a session token.
pub async fn pair(config: &RunnerConfig, _endpoint: &Endpoint) -> Result<String> {
    pair_with(config, &Tools::default()).await
}

/// Keychain entry for a runner's session token.
pub fn credential_url(id: Ulid) -> String {
    format!("vekktor://runner/{id}")
}

pub struct Launcher {
    config: RunnerConfig,
    tools: Tools,
}

impl Launcher {
    pub fn new(config: RunnerConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            tools: Tools::default(),
        })
    }

    /// Runs `vktr` from an explicit path instead of the login shell's `PATH` (a path on the
    /// runner for SSH), so a profile that reorders `PATH`, like macOS `path_helper`, can't
    /// swap in another installed `vktr`.
    pub fn with_vktr(config: RunnerConfig, vktr: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            config,
            tools: Tools {
                vktr: vktr.into(),
                ..Tools::default()
            },
        })
    }
}

impl Connector for Launcher {
    fn launch(&self) -> BoxFuture<'static, Result<Endpoint>> {
        let (config, tools) = (self.config.clone(), self.tools.clone());
        async move { launch_with(&config, &tools).await }.boxed()
    }

    fn pairing_token(&self, _: &Endpoint) -> BoxFuture<'static, Result<String>> {
        let (config, tools) = (self.config.clone(), self.tools.clone());
        async move { pair_with(&config, &tools).await }.boxed()
    }
}

pub(crate) async fn launch_with(config: &RunnerConfig, tools: &Tools) -> Result<Endpoint> {
    let output: LaunchOutput = run_vktr(config, tools, "launch --json").await?;
    match &config.kind {
        RunnerKind::Local => Ok(Endpoint {
            port: output.port,
            tunnel: None,
        }),
        RunnerKind::Ssh { target } => open_tunnel(tools, target, output.port).await,
    }
}

pub(crate) async fn pair_with(config: &RunnerConfig, tools: &Tools) -> Result<String> {
    let output: PairingToken = run_vktr(config, tools, "pair --json").await?;
    Ok(output.token)
}

/// Only stderr reaches the error: stdout of `vktr pair` carries the pairing token.
async fn run_vktr<T: DeserializeOwned>(
    config: &RunnerConfig,
    tools: &Tools,
    args: &str,
) -> Result<T> {
    let command_line = format!("{} {args}", shell_word(&tools.vktr));
    let output = match &config.kind {
        RunnerKind::Local => {
            smol::process::Command::new("sh")
                .args(["-c", LOGIN_SHELL, &command_line])
                .stdin(Stdio::null())
                .output()
                .await?
        }
        RunnerKind::Ssh { target } => {
            smol::process::Command::new(&tools.ssh)
                .args(ssh_base_args())
                .arg("--")
                .arg(target)
                .arg(format!(
                    "sh -c {} {}",
                    single_quote(LOGIN_SHELL),
                    single_quote(&command_line)
                ))
                .stdin(Stdio::null())
                .output()
                .await?
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`vktr {args}` failed ({}): {}",
            output.status,
            stderr_tail(&stderr)
        );
    }
    last_json_line(&String::from_utf8_lossy(&output.stdout))
        .with_context(|| format!("`vktr {args}` printed no JSON result"))
}

/// Launch and pair leave ControlMaster to the user's ssh config so an existing master is
/// reused. `BatchMode`: keys or the agent only, never a prompt nobody can answer.
fn ssh_base_args() -> [&'static str; 12] {
    [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "RemoteCommand=none",
        "-o",
        "RequestTTY=no",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
    ]
}

/// Returns once the forward listens, or fails with ssh's stderr if ssh exits first. No
/// deadline of its own: `Runner` bounds the whole launch with `LAUNCH_TIMEOUT`, and dropping
/// this future kills ssh. The long-lived tunnel never multiplexes, so closing it can't take
/// down a shared master connection.
async fn open_tunnel(tools: &Tools, target: &str, remote_port: u16) -> Result<Endpoint> {
    let local_port = std::net::TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port();
    let forward = format!("{local_port}:127.0.0.1:{remote_port}");
    let mut child = smol::process::Command::new(&tools.ssh)
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "RemoteCommand=none",
            "-o",
            "RequestTTY=no",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ControlPersist=no",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-n",
            "-N",
            "-L",
            &forward,
            "--",
            target,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stderr = child.stderr.take().context("ssh stderr is not piped")?;
    let exited = {
        let listening = wait_for_listener(local_port);
        let exit = child.status();
        futures::pin_mut!(listening, exit);
        match futures::future::select(listening, exit).await {
            Either::Left(_) => None,
            Either::Right((status, _)) => Some(status?),
        }
    };
    if let Some(status) = exited {
        let mut output = String::new();
        stderr.read_to_string(&mut output).await.ok();
        bail!(
            "the ssh tunnel to {target} exited ({status}): {}",
            stderr_tail(&output)
        );
    }
    // keep the pipe open so ssh never writes to a closed stderr
    child.stderr = Some(stderr);
    Ok(Endpoint {
        port: local_port,
        tunnel: Some(child),
    })
}

async fn wait_for_listener(port: u16) {
    while smol::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err()
    {
        smol::Timer::after(Duration::from_millis(100)).await;
    }
}

/// Remote stderr ends up in the Offline banner: drop terminal escapes and keep the end.
fn stderr_tail(stderr: &str) -> String {
    last_chars(strip_terminal_codes(stderr).trim_end(), STDERR_LIMIT)
}

/// The last stdout line that parses wins, so a login shell's banner can't break the result.
fn last_json_line<T: DeserializeOwned>(stdout: &str) -> Option<T> {
    stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line.trim()).ok())
}

fn single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'\''"#))
}

/// Plain words stay bare so every login shell runs them as a command.
fn shell_word(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
    {
        value.to_string()
    } else {
        single_quote(value)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn script(dir: &tempfile::TempDir, name: &str, body: &str) -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn local() -> RunnerConfig {
        RunnerConfig {
            id: ulid::Ulid::nil(),
            name: "here".into(),
            kind: RunnerKind::Local,
        }
    }

    /// The fake `vktr` prints a frozen CLI sample, exactly what the real one prints.
    fn cli_sample(name: &str) -> String {
        crate::test_support::contracts_dir()
            .join(name)
            .display()
            .to_string()
    }

    #[test]
    fn local_launch_reads_the_last_json_line() {
        let dir = tempfile::tempdir().unwrap();
        let expected: protocol::cli::LaunchOutput = crate::test_support::sample("cli-launch.json");
        let vktr = script(
            &dir,
            "vktr",
            &format!(
                r#"echo "starting vekktord"; cat '{}'"#,
                cli_sample("cli-launch.json")
            ),
        );
        let endpoint = smol::block_on(launch_with(
            &local(),
            &Tools {
                ssh: "ssh".into(),
                vktr,
            },
        ))
        .unwrap();
        assert_eq!(endpoint.port, expected.port);
        assert!(endpoint.tunnel.is_none());
        assert_eq!(
            endpoint.base_url(),
            format!("http://127.0.0.1:{}/api", expected.port)
        );
    }

    #[test]
    fn local_launch_failure_carries_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let vktr = script(
            &dir,
            "vktr",
            r#"echo "vekktord is not installed; run vktr install" >&2; exit 3"#,
        );
        let error = smol::block_on(launch_with(
            &local(),
            &Tools {
                ssh: "ssh".into(),
                vktr,
            },
        ))
        .err()
        .expect("launch fails");
        assert!(
            error.to_string().contains("vekktord is not installed"),
            "{error}"
        );
    }

    #[test]
    fn ssh_launch_runs_vktr_remotely_then_opens_a_tunnel_without_multiplexing() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("ssh.log");
        let remote: protocol::cli::LaunchOutput = crate::test_support::sample("cli-launch.json");
        let ssh = script(
            &dir,
            "ssh",
            &format!(
                r#"echo "$*" >> {log}
case "$*" in *" -N "*) exec sleep 30 ;; esac
cat '{sample}'"#,
                log = log.display(),
                sample = cli_sample("cli-launch.json")
            ),
        );
        let config = ssh_config();
        let launching = std::thread::spawn(move || {
            smol::block_on(launch_with(
                &config,
                &Tools {
                    ssh,
                    vktr: "vktr".into(),
                },
            ))
        });

        let lines = wait_for_lines(&log, 2);
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !launching.is_finished(),
            "launch waits until the forward listens"
        );
        // stands in for ssh's `-L` listener on the local port the launcher chose
        let local_port: u16 = lines[1]
            .split(" -L ")
            .nth(1)
            .unwrap()
            .split(':')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let _forward = std::net::TcpListener::bind(("127.0.0.1", local_port)).unwrap();
        let endpoint = launching.join().unwrap().unwrap();
        assert!(endpoint.tunnel.is_some());
        assert_eq!(
            endpoint.port, local_port,
            "the endpoint is the local end of the forward"
        );
        assert_ne!(endpoint.port, remote.port);

        assert!(
            lines[0].starts_with(
                "-o BatchMode=yes -o ConnectTimeout=10 -o RemoteCommand=none -o RequestTTY=no"
            ),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("-- lab sh -c"), "{}", lines[0]);
        assert!(lines[0].ends_with("vktr launch --json'"), "{}", lines[0]);
        assert!(
            lines[1].contains(
                "-o ExitOnForwardFailure=yes -o ControlMaster=no -o ControlPath=none -o ControlPersist=no"
            ),
            "{}",
            lines[1]
        );
        assert!(
            lines[1].ends_with(&format!(
                "-n -N -L {}:127.0.0.1:{} -- lab",
                endpoint.port, remote.port
            )),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn a_tunnel_that_exits_before_listening_fails_with_its_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = script(
            &dir,
            "ssh",
            &format!(
                r#"case "$*" in *" -N "*) echo "lab: Permission denied (publickey)." >&2; exit 255 ;; esac
cat '{}'"#,
                cli_sample("cli-launch.json")
            ),
        );
        let error = smol::block_on(launch_with(
            &ssh_config(),
            &Tools {
                ssh,
                vktr: "vktr".into(),
            },
        ))
        .err()
        .expect("launch fails");
        assert!(
            error.to_string().contains("Permission denied (publickey)"),
            "{error}"
        );
    }

    #[test]
    fn pair_returns_the_pairing_token_locally_and_over_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let expected: protocol::PairingToken = crate::test_support::sample("pairing-token.json");
        let vktr = script(
            &dir,
            "vktr",
            &format!(
                r#"[ "$1 $2" = "pair --json" ] && cat '{}'"#,
                cli_sample("pairing-token.json")
            ),
        );
        let token = smol::block_on(pair_with(
            &local(),
            &Tools {
                ssh: "ssh".into(),
                vktr,
            },
        ))
        .unwrap();
        assert_eq!(token, expected.token);

        let ssh = script(
            &dir,
            "ssh",
            &format!(
                r#"case "$*" in *"vktr pair --json"*) cat '{}' ;; *) exit 9 ;; esac"#,
                cli_sample("pairing-token.json")
            ),
        );
        let token = smol::block_on(pair_with(
            &ssh_config(),
            &Tools {
                ssh,
                vktr: "vktr".into(),
            },
        ))
        .unwrap();
        assert_eq!(token, expected.token);
    }

    #[test]
    fn launcher_with_vktr_runs_that_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("My Tools")).unwrap();
        let expected: protocol::cli::LaunchOutput = crate::test_support::sample("cli-launch.json");
        let vktr = script(
            &dir,
            "My Tools/vktr",
            &format!(
                r#"[ "$1 $2" = "launch --json" ] && cat '{}'"#,
                cli_sample("cli-launch.json")
            ),
        );
        let launcher = Launcher::with_vktr(local(), vktr);
        let endpoint = smol::block_on(launcher.launch()).unwrap();
        assert_eq!(endpoint.port, expected.port);
    }

    #[test]
    fn login_shell_command_is_single_quoted_for_ssh() {
        assert_eq!(single_quote("it's"), r#"'it'\''s'"#);
        assert_eq!(shell_word("vktr"), "vktr");
        assert_eq!(
            shell_word("/Users/me/My Tools/vktr"),
            "'/Users/me/My Tools/vktr'"
        );
    }

    #[test]
    fn credential_url_is_per_runner() {
        assert_eq!(
            credential_url(ulid::Ulid::nil()),
            "vekktor://runner/00000000000000000000000000"
        );
    }

    fn ssh_config() -> RunnerConfig {
        RunnerConfig {
            id: ulid::Ulid::nil(),
            name: "lab".into(),
            kind: RunnerKind::Ssh {
                target: "lab".into(),
            },
        }
    }

    fn wait_for_lines(path: &std::path::Path, count: usize) -> Vec<String> {
        for _ in 0..200 {
            let lines: Vec<String> = std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect();
            if lines.len() >= count {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{} never reached {count} lines", path.display());
    }
}
