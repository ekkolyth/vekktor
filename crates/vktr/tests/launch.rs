use std::path::Path;

use protocol::PairingToken;
use protocol::cli::LaunchOutput;
use vktr::process::{Command, Output};

fn vktr(home: &Path, args: &[&str]) -> Output {
    vktr::process::output(
        Command::new(env!("CARGO_BIN_EXE_vktr"))
            .arg("--home")
            .arg(home)
            .args(args),
    )
    .unwrap()
}

fn last_json<T: serde::de::DeserializeOwned>(output: &Output) -> T {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.lines().last().expect("a line")).expect("last line is JSON")
}

fn installed_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("bin")).unwrap();
    install_fake_daemon(home.path());
    home
}

#[test]
fn launch_starts_then_adopts_then_stop_stops() {
    let home = installed_home();

    let first = vktr(home.path(), &["launch", "--json"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let started: LaunchOutput = last_json(&first);
    assert!(!started.adopted);

    let second: LaunchOutput = last_json(&vktr(home.path(), &["launch", "--json"]));
    assert_eq!((second.port, second.adopted), (started.port, true));

    let paired = vktr(home.path(), &["pair", "--json"]);
    let sample = include_str!("../../protocol/testdata/contracts/pairing-token.json");
    assert_eq!(
        last_json::<serde_json::Value>(&paired),
        serde_json::from_str::<serde_json::Value>(sample).unwrap()
    );
    last_json::<PairingToken>(&paired);

    assert!(vktr(home.path(), &["stop"]).status.success());
    assert!(!home.path().join("vekktord.pid").exists());
    assert!(std::net::TcpStream::connect(("127.0.0.1", started.port)).is_err());
}

/// The desktop app's daemon lives in its bundle, not in the home. Unrecognized, it would be
/// started again on the same database by every launch.
#[test]
fn a_daemon_named_by_vktr_daemon_is_started_once_then_adopted_and_stopped() {
    let (home, bundle) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let daemon = bundle
        .path()
        .join(format!("vekktord{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_fake-vekktord"), &daemon).unwrap();
    let packaged = |args: &[&str]| {
        vktr::process::output(
            Command::new(env!("CARGO_BIN_EXE_vktr"))
                .env("VKTR_DAEMON", &daemon)
                .arg("--home")
                .arg(home.path())
                .args(args),
        )
        .unwrap()
    };

    let first = packaged(&["launch", "--json"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let started: LaunchOutput = last_json(&first);
    assert!(!started.adopted);

    let second: LaunchOutput = last_json(&packaged(&["launch", "--json"]));
    assert_eq!((second.port, second.adopted), (started.port, true));

    assert!(packaged(&["stop"]).status.success());
    assert!(!home.path().join("vekktord.pid").exists());
    assert!(std::net::TcpStream::connect(("127.0.0.1", started.port)).is_err());
}

#[test]
fn vktr_home_is_used_unless_the_flag_is_given() {
    let (env_home, flag_home) = (installed_home(), installed_home());
    let output = vktr::process::output(
        Command::new(env!("CARGO_BIN_EXE_vktr"))
            .env("VKTR_HOME", env_home.path())
            .args(["--home"])
            .arg(flag_home.path())
            .args(["launch", "--json"]),
    )
    .unwrap();
    assert!(output.status.success());
    assert!(flag_home.path().join("vekktord.port").exists());
    assert!(!env_home.path().join("vekktord.port").exists());
    vktr(flag_home.path(), &["stop"]);
}

#[test]
fn a_stale_launch_lock_is_broken() {
    let home = installed_home();
    std::fs::create_dir_all(home.path().join("run")).unwrap();
    std::fs::write(home.path().join("run/launch.lock"), "999999999\n").unwrap();
    assert!(vktr(home.path(), &["launch", "--json"]).status.success());
    vktr(home.path(), &["stop"]);
}

#[test]
fn launch_output_matches_the_contract_sample() {
    let sample: serde_json::Value = serde_json::from_str(include_str!(
        "../../protocol/testdata/contracts/cli-launch.json"
    ))
    .unwrap();
    let home = installed_home();
    let output = vktr(home.path(), &["launch", "--json"]);
    let line: serde_json::Value = serde_json::from_str(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&line), keys(&sample));
    vktr(home.path(), &["stop"]);
}

fn wait_for(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn a_live_daemon_slow_to_answer_is_adopted_not_replaced() {
    let home = installed_home();
    // run from where it is installed, so `vktr` recognizes it (a copy on Windows, not a symlink)
    let mut daemon = Command::new(home.path().join("bin").join(platform::exe_name("vekktord")))
        .arg("run")
        .env("VKTR_HOME", home.path())
        .env("FAKE_VEKKTORD_UP_DELAY_MS", "2000")
        .spawn()
        .unwrap();
    let pid_file = home.path().join("vekktord.pid");
    wait_for(&home.path().join("vekktord.port"));
    let port: u16 = std::fs::read_to_string(home.path().join("vekktord.port"))
        .unwrap()
        .parse()
        .unwrap();

    let output = vktr(home.path(), &["launch", "--json"]);
    let recorded = std::fs::read_to_string(&pid_file).unwrap_or_default();
    daemon.kill().ok();
    smol::block_on(daemon.status()).ok();
    vktr(home.path(), &["stop"]);

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let adopted: LaunchOutput = last_json(&output);
    assert_eq!((adopted.port, adopted.adopted), (port, true));
    assert_eq!(recorded, daemon.id().to_string());
}

#[test]
fn a_restart_after_a_crash_keeps_the_recorded_port() {
    let home = installed_home();
    let started: LaunchOutput = last_json(&vktr(home.path(), &["launch", "--json"]));
    let pid: i32 = std::fs::read_to_string(home.path().join("vekktord.pid"))
        .unwrap()
        .parse()
        .unwrap();
    // kill the fake daemon this test just launched outright, so it leaves its files behind
    platform::kill_group(pid as u32).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while vktr::process::alive(pid) {
        assert!(std::time::Instant::now() < deadline, "{pid} never exited");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let restarted: LaunchOutput = last_json(&vktr(home.path(), &["launch", "--json"]));
    vktr(home.path(), &["stop"]);

    assert_eq!((restarted.port, restarted.adopted), (started.port, false));
}

#[test]
fn a_restart_after_a_clean_stop_keeps_the_recorded_port() {
    let home = installed_home();
    let started: LaunchOutput = last_json(&vktr(home.path(), &["launch", "--json"]));
    assert!(vktr(home.path(), &["stop"]).status.success());

    let restarted: LaunchOutput = last_json(&vktr(home.path(), &["launch", "--json"]));
    vktr(home.path(), &["stop"]);

    assert_eq!(restarted.port, started.port);
}

/// A process of this user that isn't vekktord, for a pid file left behind by a crash whose pid
/// was reused.
fn unrelated_process() -> smol::process::Child {
    Command::new("sleep").arg("60").spawn().unwrap()
}

#[test]
fn a_pid_file_naming_another_process_is_stale_to_launch() {
    let home = installed_home();
    let mut other = unrelated_process();
    std::fs::write(home.path().join("vekktord.pid"), other.id().to_string()).unwrap();

    let output = vktr(home.path(), &["launch", "--json"]);
    vktr(home.path(), &["stop"]);
    let still_running = matches!(other.try_status(), Ok(None));
    other.kill().ok();
    smol::block_on(other.status()).ok();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!last_json::<LaunchOutput>(&output).adopted);
    assert!(still_running);
}

#[test]
fn a_pid_file_naming_another_process_is_not_stopped() {
    let home = installed_home();
    let mut other = unrelated_process();
    std::fs::write(home.path().join("vekktord.pid"), other.id().to_string()).unwrap();
    std::fs::write(home.path().join("vekktord.port"), "1").unwrap();

    let status = vktr(home.path(), &["status"]);
    let stopped = vktr(home.path(), &["stop"]);
    std::thread::sleep(std::time::Duration::from_millis(200));
    let still_running = matches!(other.try_status(), Ok(None));
    other.kill().ok();
    smol::block_on(other.status()).ok();

    assert!(stopped.status.success());
    assert!(still_running);
    assert_eq!(
        String::from_utf8_lossy(&status.stdout).trim(),
        "vekktord isn't running."
    );
}

fn recorded_pid(home: &Path) -> i32 {
    std::fs::read_to_string(home.join("vekktord.pid"))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn update_apply_restarts_a_running_daemon_on_the_staged_binary() {
    let home = installed_home();
    assert!(vktr(home.path(), &["launch", "--json"]).status.success());
    let old_pid = recorded_pid(home.path());
    std::fs::create_dir_all(home.path().join("staging")).unwrap();
    std::fs::copy(
        env!("CARGO_BIN_EXE_fake-vekktord"),
        home.path()
            .join("staging")
            .join(platform::exe_name("vekktord")),
    )
    .unwrap();

    let applied = vktr(home.path(), &["update", "--apply"]);
    let new_pid = recorded_pid(home.path());
    let new_running = vktr::process::alive(new_pid);
    let installed =
        std::fs::symlink_metadata(home.path().join("bin").join(platform::exe_name("vekktord")))
            .unwrap();
    let relaunch = vktr(home.path(), &["launch", "--json"]);
    vktr(home.path(), &["stop"]);

    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert_ne!(new_pid, old_pid);
    assert!(new_running);
    assert!(installed.is_file(), "bin/vekktord is still the old symlink");
    assert!(
        !home
            .path()
            .join("staging")
            .join(platform::exe_name("vekktord"))
            .exists()
    );
    assert!(last_json::<LaunchOutput>(&relaunch).adopted);
}

// Windows refuses to rename over a running program, so this is a Unix-only situation.
#[cfg(unix)]
#[test]
fn a_daemon_whose_binary_was_replaced_is_still_adopted() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(
        env!("CARGO_BIN_EXE_fake-vekktord"),
        bin.join(platform::exe_name("vekktord")),
    )
    .unwrap();
    let started: LaunchOutput = last_json(&vktr(home.path(), &["launch", "--json"]));
    let pid = recorded_pid(home.path());
    // what `vktr install` does: a new file renamed over the running daemon's binary
    std::fs::copy(
        env!("CARGO_BIN_EXE_fake-vekktord"),
        bin.join(".vekktord.new"),
    )
    .unwrap();
    std::fs::rename(
        bin.join(".vekktord.new"),
        bin.join(platform::exe_name("vekktord")),
    )
    .unwrap();

    let second = vktr(home.path(), &["launch", "--json"]);
    let recorded = recorded_pid(home.path());
    vktr(home.path(), &["stop"]);

    let adopted: LaunchOutput = last_json(&second);
    assert_eq!((adopted.port, adopted.adopted), (started.port, true));
    assert_eq!(recorded, pid);
}

#[cfg(unix)]
fn install_fake_daemon(home: &std::path::Path) {
    std::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_fake-vekktord"),
        home.join("bin/vekktord"),
    )
    .unwrap();
}

/// A copy, since a Windows symlink needs Developer Mode or elevation.
#[cfg(windows)]
fn install_fake_daemon(home: &std::path::Path) {
    std::fs::copy(
        env!("CARGO_BIN_EXE_fake-vekktord"),
        home.join("bin/vekktord.exe"),
    )
    .unwrap();
}
