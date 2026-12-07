use providers::process::identity;

/// A process that runs for a minute, in its own group.
fn long_running() -> tokio::process::Command {
    let mut command = if cfg!(windows) {
        let mut command = tokio::process::Command::new("powershell.exe");
        command.args(["-NoProfile", "-Command", "Start-Sleep 60"]);
        command
    } else {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("60");
        command
    };
    platform::own_group(command.as_std_mut());
    command
}

#[tokio::test]
async fn a_live_process_has_a_stable_identity_and_a_reaped_one_has_none() {
    let mut child = long_running().kill_on_drop(true).spawn().unwrap();
    let pid = i32::try_from(child.id().unwrap()).unwrap();
    let first = identity(pid).expect("the process is running");
    assert_eq!(first.pgid, pid);
    assert!(!first.started.is_empty());
    assert_eq!(
        identity(pid),
        Some(first),
        "the same process reads the same start token"
    );
    child.kill().await.unwrap(); // tokio's kill also waits, so the process is reaped
    assert_eq!(identity(pid), None, "a reaped process has no identity");
}
