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
    std::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_fake-vekktord"),
        home.path().join("bin/vekktord"),
    )
    .unwrap();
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

    let paired: PairingToken = last_json(&vktr(home.path(), &["pair", "--json"]));
    assert_eq!(paired.token, "fake-pairing-token");

    assert!(vktr(home.path(), &["stop"]).status.success());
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
