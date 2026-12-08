#![cfg(target_os = "macos")]
use sandbox::{Policy, native};
use std::{ffi::OsString, io::Read, net::TcpListener, path::Path};

struct Fixture {
    _root: tempfile::TempDir,
    home: std::path::PathBuf,
    worktree: std::path::PathBuf,
    sibling: std::path::PathBuf,
    secrets_other: std::path::PathBuf,
    secrets_own: std::path::PathBuf,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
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
        "printf ok > \"$TMPDIR/scratch\" && ! printf x > /etc/vekktor-probe",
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
async fn each_process_gets_a_private_tmpdir() {
    let fixture = fixture();
    let shared = std::env::temp_dir();
    let script = format!(
        "printf ok > \"$TMPDIR/own\" && [ \"$(cat \"$TMPDIR/own\")\" = ok ] && ! printf x > {}/vekktor-escape",
        shared.display()
    );
    let out = run(&policy(&fixture), &fixture.worktree, &script).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!shared.join("vekktor-escape").exists());
}

#[tokio::test]
async fn folders_above_the_worktree_can_be_stated_but_not_listed() {
    // git's `worktree add` and `mkdir -p` stat every folder above the one they fill
    let fixture = fixture();
    let worktrees = fixture.home.join("worktrees");
    let script = format!(
        "mkdir -p {worktree}/a/b && git init -q {worktree}/repo && [ -d {worktrees} ] && ! ls {home} && ! ls {worktrees} && ! mkdir {worktrees}/other",
        worktree = fixture.worktree.display(),
        worktrees = worktrees.display(),
        home = fixture.home.display()
    );
    let out = run(&policy(&fixture), &fixture.worktree, &script).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(fixture.worktree.join("a/b").is_dir());
    assert!(fixture.worktree.join("repo/.git").is_dir());
    assert!(!worktrees.join("other").exists());
}
