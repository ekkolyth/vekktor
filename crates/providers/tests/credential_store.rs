#![cfg(target_os = "linux")]

#[tokio::test]
async fn unavailable_store_refuses_the_key() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().to_owned();
    if std::env::var_os("VKTR_TEST_NO_BUS").is_some() {
        assert!(
            providers::claude::change_key(root.clone(), Some("synthetic-key".into()))
                .await
                .is_err()
        );
        assert!(providers::claude::api_key(root.clone()).await.is_none());
        assert!(std::fs::read_dir(root).unwrap().next().is_none());
        return;
    }
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", root.join("missing").display()),
        )
        .env("VKTR_TEST_NO_BUS", "1")
        .status()
        .await
        .unwrap();
    assert!(status.success());
}
