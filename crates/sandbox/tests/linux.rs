#![cfg(target_os = "linux")]
use sandbox::{Policy, native};
use std::{
    ffi::OsString, io::Read, net::TcpListener, os::unix::process::ExitStatusExt, path::Path,
};

struct Fixture {
    _root: tempfile::TempDir,
    home: std::path::PathBuf,
    worktree: std::path::PathBuf,
    sibling: std::path::PathBuf,
    secrets_other: std::path::PathBuf,
    secrets_own: std::path::PathBuf,
}

fn fixture() -> Fixture {
    // outside /tmp: every wrapped command gets a fresh tmpfs on /tmp, which would hide the
    // fixture whether or not the policy hides it
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = root.path().canonicalize().unwrap().join("vktr");
    let worktree = home.join("worktrees/EKK-T-aaaaaaaa");
    let sibling = home.join("worktrees/EKK-T-bbbbbbbb");
    let secrets_own = home.join("secrets/01JOWN");
    let secrets_other = home.join("secrets/01JOTHER");
    for dir in [&worktree, &sibling, &secrets_own, &secrets_other] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(sibling.join("README.md"), "sibling").unwrap();
    std::fs::write(secrets_other.join("token"), "other").unwrap();
    std::fs::write(secrets_own.join("token"), "probe").unwrap();
    Fixture {
        home,
        worktree,
        sibling,
        secrets_other,
        secrets_own,
        _root: root,
    }
}

fn policy(fixture: &Fixture) -> Policy {
    Policy {
        writable: vec![fixture.worktree.clone()],
        readable: vec![fixture.secrets_own.clone()],
        hidden: vec![fixture.home.clone()],
        // the cap needs a systemd user session; only memory_cap_holds depends on one
        memory_max_bytes: None,
        allow_network: true,
    }
}

async fn run(policy: &Policy, cwd: &Path, script: &str) -> std::process::Output {
    let wrapped = native()
        .wrap(
            Path::new("sh"),
            &[OsString::from("-c"), OsString::from(script)],
            cwd,
            policy,
        )
        .unwrap();
    let mut command = tokio::process::Command::new(&wrapped.program);
    command.args(&wrapped.args).current_dir(cwd);
    for name in &wrapped.env_remove {
        command.env_remove(name);
    }
    let output = command.output().await.unwrap();
    if let Some(dir) = &wrapped.temp_dir {
        std::fs::remove_dir_all(dir).unwrap();
    }
    output
}

#[tokio::test]
async fn writes_inside_the_worktree_only() {
    let fixture = fixture();
    let script = format!(
        "printf ok > ./own.txt && ! printf x > {}/escape.txt",
        fixture.sibling.display()
    );
    let out = run(&policy(&fixture), &fixture.worktree, &script).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.worktree.join("own.txt")).unwrap(),
        "ok"
    );
    assert!(!fixture.sibling.join("escape.txt").exists());
    let tmp = run(
        &policy(&fixture),
        &fixture.worktree,
        "printf ok > /tmp/scratch && ! printf x > /etc/vekktor-probe",
    )
    .await;
    assert!(tmp.status.success());
}

#[tokio::test]
async fn sibling_worktrees_and_other_threads_secrets_are_hidden() {
    let fixture = fixture();
    let script = format!(
        "[ ! -e {sibling}/README.md ] && [ ! -r {other}/token ] && [ \"$(cat {own}/token)\" = probe ] && ! printf x > {own}/token",
        sibling = fixture.sibling.display(),
        other = fixture.secrets_other.display(),
        own = fixture.secrets_own.display()
    );
    let out = run(&policy(&fixture), &fixture.worktree, &script).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn the_process_starts_in_the_directory_passed_to_wrap() {
    // a writable cache listed first must not become the working directory
    let fixture = fixture();
    let cache = fixture.home.parent().unwrap().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let ordered = Policy {
        writable: vec![cache, fixture.worktree.clone()],
        ..policy(&fixture)
    };
    let out = run(&ordered, &fixture.worktree, "pwd -P").await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim_end(),
        fixture.worktree.canonicalize().unwrap().to_str().unwrap()
    );
}

#[tokio::test]
async fn user_bus_is_unreachable() {
    let fixture = fixture();
    let out = run(
        &policy(&fixture),
        &fixture.worktree,
        "[ -z \"${XDG_RUNTIME_DIR:-}\" ] && [ -z \"${DBUS_SESSION_BUS_ADDRESS:-}\" ] && [ ! -e /run/user/$(id -u)/bus ]",
    )
    .await;
    assert!(out.status.success());
}

#[tokio::test]
async fn loopback_to_the_daemon_is_allowed() {
    let fixture = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accept = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).unwrap();
        body
    });
    let script = format!("exec bash -c 'printf hi > /dev/tcp/127.0.0.1/{port}'");
    let out = run(&policy(&fixture), &fixture.worktree, &script).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(accept.join().unwrap(), "hi");
}

#[tokio::test]
async fn memory_cap_holds() {
    let fixture = fixture();
    let capped = Policy {
        memory_max_bytes: Some(64 * 1024 * 1024),
        ..policy(&fixture)
    };
    let control = run(
        &capped,
        &fixture.worktree,
        "head -c 1000000 /dev/zero | tail -n 1 > /dev/null",
    )
    .await;
    assert!(
        control.status.success(),
        "a 1 MB line under a 64 MiB cap must succeed: {}",
        String::from_utf8_lossy(&control.stderr)
    );
    let out = run(
        &capped,
        &fixture.worktree,
        "head -c 200000000 /dev/zero | tail -n 1 > /dev/null",
    )
    .await;
    assert!(
        out.status.signal() == Some(9)
            || out.status.signal() == Some(15)
            || out.status.code() == Some(137)
            || out.status.code() == Some(143),
        "a 200 MB line under a 64 MiB cap must be killed by the cap, got {:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}
