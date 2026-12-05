use std::path::Path;

#[tokio::test]
async fn regenerating_from_the_checked_in_schema_yields_no_diff() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = tempfile::NamedTempFile::new().unwrap();
    let status = tokio::process::Command::new(env!("CARGO"))
        .args(["run", "--quiet", "-p", "codex_schema_gen", "--"])
        .arg(manifest.join("schema"))
        .arg(out.path())
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let fresh = std::fs::read_to_string(out.path()).unwrap();
    let checked_in = std::fs::read_to_string(manifest.join("src/generated.rs")).unwrap();
    assert!(
        fresh == checked_in,
        "src/generated.rs is stale: rerun `cargo run -p codex_schema_gen -- crates/codex_app_server/schema crates/codex_app_server/src/generated.rs`"
    );
}

#[test]
fn pin_file_matches_the_constant() {
    let pin =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("schema/CODEX_PIN"))
            .unwrap();
    assert_eq!(pin.trim(), codex_app_server::CODEX_PIN);
}
