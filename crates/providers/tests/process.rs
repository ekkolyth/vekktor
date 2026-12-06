use providers::process::identity;

#[tokio::test]
async fn a_live_process_has_a_stable_identity_and_a_reaped_one_has_none() {
    let mut child = tokio::process::Command::new("sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = i32::try_from(child.id().unwrap()).unwrap();
    let first = identity(pid).expect("sleep is running");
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
