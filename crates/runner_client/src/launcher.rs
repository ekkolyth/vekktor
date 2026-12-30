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
    /// The `vekktord` a local `vktr` runs instead of the installed one.
    pub daemon: Option<std::path::PathBuf>,
    /// Off in tests, so a local `vktr` runs under plain `sh` without the developer's
    /// profile. Windows runs `vktr` directly, with no shell.
    #[cfg_attr(windows, allow(dead_code))]
    pub login_shell: bool,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            ssh: "ssh".into(),
            vktr: "vktr".into(),
            daemon: None,
            login_shell: true,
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

    /// Runs the `vktr` and `vekktord` packaged with the app, so a local runner needs nothing
    /// installed. Not for SSH: both paths are on this machine.
    pub fn packaged(
        config: RunnerConfig,
        vktr: impl Into<String>,
        daemon: impl Into<std::path::PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            tools: Tools {
                vktr: vktr.into(),
                daemon: Some(daemon.into()),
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
            let mut vktr = local_vktr(tools, args, &command_line);
            if let Some(daemon) = &tools.daemon {
                vktr.env(protocol::home::DAEMON_ENV, daemon);
            }
            vktr.stdin(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await?
        }
        RunnerKind::Ssh { target } => {
            command(&tools.ssh)
                .args(ssh_base_args())
                .arg("--")
                .arg(target)
                .arg(format!(
                    "sh -c {} {}",
                    single_quote(LOGIN_SHELL),
                    single_quote(&command_line)
                ))
                .stdin(Stdio::null())
                .kill_on_drop(true)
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

/// A command for `program` that opens no console window when this GUI app starts it.
fn command(program: impl AsRef<std::ffi::OsStr>) -> smol::process::Command {
    let mut command = std::process::Command::new(program);
    platform::no_window(&mut command);
    smol::process::Command::from(command)
}

/// The local `vktr`, under the login shell so a GUI-launched app sees the terminal's `PATH`.
#[cfg(unix)]
fn local_vktr(tools: &Tools, _args: &str, command_line: &str) -> smol::process::Command {
    let mut sh = command("sh");
    if tools.login_shell {
        sh.args(["-c", LOGIN_SHELL, command_line]);
    } else {
        sh.args(["-c", command_line]);
    }
    sh
}

/// The local `vktr`, run directly: Windows apps get the user's `PATH` from the environment, with
/// no login shell in between.
#[cfg(windows)]
fn local_vktr(tools: &Tools, args: &str, _command_line: &str) -> smol::process::Command {
    let mut vktr = command(&tools.vktr);
    vktr.args(args.split_whitespace());
    vktr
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
    let forward = format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}");
    let mut child = command(&tools.ssh)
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
            "PermitLocalCommand=yes",
            "-o",
            "LocalCommand=echo vekktor-ready",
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
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stderr = child.stderr.take().context("ssh stderr is not piped")?;
    // read for as long as ssh runs: a full pipe would block ssh's next write and stall
    // the tunnel (a debug log level can fill it before the forward even listens)
    let stderr = smol::spawn(read_tail(stderr));
    let exited = {
        // OpenSSH runs LocalCommand only after the local forwarding sockets are bound.
        let mut stdout = child.stdout.take().context("ssh stdout is not piped")?;
        let listening = async {
            let mut marker = [0; 13];
            if stdout.read_exact(&mut marker).await.is_err() || &marker != b"vekktor-ready" {
                std::future::pending::<()>().await;
            }
            wait_for_listener(local_port).await
        };
        let exit = child.status();
        futures::pin_mut!(listening, exit);
        match futures::future::select(listening, exit).await {
            Either::Left(_) => None,
            Either::Right((status, _)) => Some(status?),
        }
    };
    if let Some(status) = exited {
        let output = stderr.await;
        bail!(
            "the ssh tunnel to {target} exited ({status}): {}",
            stderr_tail(&output)
        );
    }
    stderr.detach();
    Ok(Endpoint {
        port: local_port,
        tunnel: Some(child),
    })
}

/// Reads until ssh closes the pipe, keeping only the end that `stderr_tail` can show.
async fn read_tail(mut stderr: smol::process::ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
        kept.extend_from_slice(&chunk[..read]);
        // bytes, not chars: four bytes per char covers any UTF-8 tail of STDERR_LIMIT chars
        let keep = STDERR_LIMIT * 4;
        if kept.len() > keep * 2 {
            kept.drain(..kept.len() - keep);
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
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

// the tools are `#!/bin/sh` stand-ins
#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn script(dir: &tempfile::TempDir, name: &str, body: &str) -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn tools(ssh: &str, vktr: &str) -> Tools {
        Tools {
            ssh: ssh.into(),
            vktr: vktr.into(),
            daemon: None,
            login_shell: false,
        }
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
        let endpoint = smol::block_on(launch_with(&local(), &tools("ssh", &vktr))).unwrap();
        assert_eq!(endpoint.port, expected.port);
        assert!(endpoint.tunnel.is_none());
        assert_eq!(
            endpoint.base_url(),
            format!("http://127.0.0.1:{}/api", expected.port)
        );
    }

    #[test]
    fn a_packaged_daemon_is_named_to_the_local_vktr() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let vktr = script(
            &dir,
            "vktr",
            &format!(
                r#"printf %s "$VKTR_DAEMON" > '{}'; cat '{}'"#,
                seen.display(),
                cli_sample("cli-launch.json")
            ),
        );
        let tools = Tools {
            daemon: Some("/bundle/vekktord".into()),
            ..tools("ssh", &vktr)
        };
        smol::block_on(launch_with(&local(), &tools)).unwrap();
        assert_eq!(std::fs::read_to_string(seen).unwrap(), "/bundle/vekktord");
    }

    #[test]
    fn local_launch_failure_carries_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let vktr = script(
            &dir,
            "vktr",
            r#"echo "vekktord is not installed; run vktr install" >&2; exit 3"#,
        );
        let error = smol::block_on(launch_with(&local(), &tools("ssh", &vktr)))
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
case "$*" in *" -N "*) echo vekktor-ready; exec sleep 30 ;; esac
cat '{sample}'"#,
                log = log.display(),
                sample = cli_sample("cli-launch.json")
            ),
        );
        let config = ssh_config();
        let launching =
            std::thread::spawn(move || smol::block_on(launch_with(&config, &tools(&ssh, "vktr"))));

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
            .nth(1)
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
                "-n -N -L 127.0.0.1:{}:127.0.0.1:{} -- lab",
                endpoint.port, remote.port
            )),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn a_foreign_listener_cannot_confirm_an_ssh_tunnel() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("ssh.log");
        let ssh = script(
            &dir,
            "ssh",
            &format!("echo \"$*\" >> {}\nsleep 0.5\nexit 255", log.display()),
        );
        let launching = std::thread::spawn(move || {
            smol::block_on(open_tunnel(&tools(&ssh, "vktr"), "lab", 4000))
        });
        let lines = wait_for_lines(&log, 1);
        let port: u16 = lines[0]
            .split(" -L ")
            .nth(1)
            .unwrap()
            .split(':')
            .rev()
            .nth(2)
            .unwrap()
            .parse()
            .unwrap();
        let _foreign = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        assert!(launching.join().unwrap().is_err());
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
        let error = smol::block_on(launch_with(&ssh_config(), &tools(&ssh, "vktr")))
            .err()
            .expect("launch fails");
        assert!(
            error.to_string().contains("Permission denied (publickey)"),
            "{error}"
        );
    }

    #[test]
    fn a_tunnel_writing_a_lot_to_stderr_keeps_running() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("ssh.log");
        let (before, after) = (dir.path().join("before"), dir.path().join("after"));
        // more than a pipe buffer holds, before and after the forward listens
        let ssh = script(
            &dir,
            "ssh",
            &format!(
                r#"echo "$*" >> {log}
case "$*" in
  *" -N "*)
    head -c 262144 /dev/zero | tr '\0' x >&2; touch {before}; echo vekktor-ready
    while [ ! -e {after}.go ]; do sleep 0.05; done
    head -c 262144 /dev/zero | tr '\0' x >&2; touch {after}
    exec sleep 30 ;;
esac
cat '{sample}'"#,
                log = log.display(),
                before = before.display(),
                after = after.display(),
                sample = cli_sample("cli-launch.json")
            ),
        );
        let config = ssh_config();
        let launching =
            std::thread::spawn(move || smol::block_on(launch_with(&config, &tools(&ssh, "vktr"))));
        let lines = wait_for_lines(&log, 2);
        wait_for_file(&before);
        let local_port: u16 = lines[1]
            .split(" -L ")
            .nth(1)
            .unwrap()
            .split(':')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let _forward = std::net::TcpListener::bind(("127.0.0.1", local_port)).unwrap();
        let endpoint = launching.join().unwrap().unwrap();
        std::fs::write(dir.path().join("after.go"), "").unwrap();
        wait_for_file(&after);
        drop(endpoint);
    }

    #[test]
    fn dropping_a_launch_kills_the_ssh_running_vktr() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let ssh = script(
            &dir,
            "ssh",
            &format!(
                "echo $$ > {}.tmp; mv {0}.tmp {0}; exec sleep 30",
                pid_file.display()
            ),
        );
        let (config, tools) = (ssh_config(), tools(&ssh, "vktr"));
        smol::block_on(async {
            let launch = launch_with(&config, &tools);
            let started = async {
                while !pid_file.exists() {
                    smol::Timer::after(Duration::from_millis(10)).await;
                }
            };
            futures::pin_mut!(launch, started);
            assert!(matches!(
                futures::future::select(launch, started).await,
                Either::Right(_)
            ));
        });
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let stat = format!("/proc/{}/stat", pid.trim());
        for _ in 0..200 {
            // a killed child shows as a zombie until the reaper collects it
            match std::fs::read_to_string(&stat) {
                Err(_) => return,
                Ok(fields) if fields.contains(") Z ") => return,
                Ok(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("ssh {} still runs after the launch was dropped", pid.trim());
    }

    /// The fake ssh runs the remote command it is given the way sshd would, so both quoting
    /// layers meet a real shell.
    #[test]
    fn ssh_runs_a_vktr_path_with_a_space_and_a_quote() {
        let dir = tempfile::tempdir().unwrap();
        let expected: protocol::PairingToken = crate::test_support::sample("pairing-token.json");
        std::fs::create_dir(dir.path().join("it's tools")).unwrap();
        let vktr = script(
            &dir,
            "it's tools/vktr",
            &format!(
                r#"[ "$1 $2" = "pair --json" ] && cat '{}'"#,
                cli_sample("pairing-token.json")
            ),
        );
        let ssh = script(
            &dir,
            "ssh",
            &format!(
                r#"for last; do :; done
HOME='{}' SHELL=/bin/sh exec sh -c "$last""#,
                dir.path().display()
            ),
        );
        let token = smol::block_on(pair_with(&ssh_config(), &tools(&ssh, &vktr))).unwrap();
        assert_eq!(token, expected.token);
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
        let token = smol::block_on(pair_with(&local(), &tools("ssh", &vktr))).unwrap();
        assert_eq!(token, expected.token);

        let ssh = script(
            &dir,
            "ssh",
            &format!(
                r#"case "$*" in *"vktr pair --json"*) cat '{}' ;; *) exit 9 ;; esac"#,
                cli_sample("pairing-token.json")
            ),
        );
        let token = smol::block_on(pair_with(&ssh_config(), &tools(&ssh, "vktr"))).unwrap();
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

    fn wait_for_file(path: &std::path::Path) {
        for _ in 0..500 {
            if path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{} never appeared", path.display());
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
