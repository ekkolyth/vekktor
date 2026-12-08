//! These tests drive `#!/bin/sh` stand-ins for `gh`, `claude` and the installers.
#![cfg(unix)]

use std::path::Path;

use sha2::{Digest, Sha256};

/// A `gh` stand-in: `release download <tag> --repo R --pattern A --pattern B --dir D` copies A and B from `fixtures`
/// and records the tag in `fixtures/downloaded-tag`; `api …` prints `tags`, one per line.
fn fake_gh(dir: &Path, fixtures: &Path, tags: &str) -> std::path::PathBuf {
    let gh = dir.join("gh");
    let script = format!(
        r#"#!/bin/sh
case "$1 $2" in
"auth status") exit 0 ;;
"api "*) printf '%s\n' {tags} ;;
"release download")
    printf '%s' "$3" > "{fixtures}/downloaded-tag"
    shift 3
    patterns=""
    out=""
    while [ $# -gt 0 ]; do
        case "$1" in
        --pattern) patterns="$patterns $2"; shift 2 ;;
        --dir) out="$2"; shift 2 ;;
        *) shift ;;
        esac
    done
    for pattern in $patterns; do cp "{fixtures}/$pattern" "$out/" || exit 1; done ;;
*) exit 2 ;;
esac
"#,
        fixtures = fixtures.display(),
    );
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    gh
}

fn publish(fixtures: &Path, asset: &str, bytes: &[u8]) {
    std::fs::write(fixtures.join(asset), bytes).unwrap();
    let line = format!("{}  {asset}\n", hex::encode(Sha256::digest(bytes)));
    let sums = fixtures.join("checksums.txt");
    let mut all = std::fs::read_to_string(&sums).unwrap_or_default();
    all.push_str(&line);
    std::fs::write(sums, all).unwrap();
}

#[test]
fn install_verifies_the_checksum_and_places_vekktord() {
    let (home, fixtures, bin) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let asset = format!("vekktord-{}", vktr::release::target().unwrap());
    publish(fixtures.path(), &asset, b"#!/bin/sh\necho daemon\n");
    let gh = fake_gh(bin.path(), fixtures.path(), "v0.1.0");

    vktr::release::install(home.path(), &gh, "v0.1.0").unwrap();

    let installed = home.path().join("bin/vekktord");
    assert_eq!(
        std::fs::read(&installed).unwrap(),
        b"#!/bin/sh\necho daemon\n"
    );
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&installed).unwrap().permissions()
        ) & 0o111,
        0o111
    );
}

#[test]
fn a_checksum_mismatch_installs_nothing() {
    let err = vktr::release::verify("0000  vekktord-x\n", "vekktord-x", b"bytes").unwrap_err();
    assert_eq!(err.to_string(), "checksum mismatch for vekktord-x");
    assert!(vktr::release::verify("", "vekktord-x", b"bytes").is_err());

    let (home, fixtures, bin) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let asset = format!("vekktord-{}", vktr::release::target().unwrap());
    publish(fixtures.path(), &asset, b"#!/bin/sh\necho daemon\n");
    std::fs::write(fixtures.path().join(&asset), b"#!/bin/sh\necho tampered\n").unwrap();
    let gh = fake_gh(bin.path(), fixtures.path(), "v0.1.0");

    assert!(vktr::release::install(home.path(), &gh, "v0.1.0").is_err());
    assert!(!home.path().join("bin/vekktord").exists());
}

#[test]
fn update_takes_the_newest_v_tag_replaces_vktr_and_runs_the_new_apply() {
    let (home, fixtures, bin) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let target = vktr::release::target().unwrap();
    let applied = home.path().join("applied");
    let new_vktr = format!("#!/bin/sh\nprintf '%s ' \"$@\" > '{}'\n", applied.display());
    publish(
        fixtures.path(),
        &format!("vktr-{target}"),
        new_vktr.as_bytes(),
    );
    publish(
        fixtures.path(),
        &format!("vekktord-{target}"),
        b"new daemon",
    );
    fake_gh(bin.path(), fixtures.path(), "cli-0.9.0 v0.2.0 v0.1.0");
    let vktr = bin.path().join("vktr");
    std::fs::copy(env!("CARGO_BIN_EXE_vktr"), &vktr).unwrap();
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = vktr::process::output(
        vktr::process::Command::new(&vktr)
            .env("PATH", path)
            .arg("--home")
            .arg(home.path())
            .arg("update"),
    )
    .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixtures.path().join("downloaded-tag")).unwrap(),
        "v0.2.0"
    );
    assert_eq!(std::fs::read(&vktr).unwrap(), new_vktr.as_bytes());
    assert_eq!(
        std::fs::read(home.path().join("staging/vekktord")).unwrap(),
        b"new daemon"
    );
    assert_eq!(
        std::fs::read_to_string(&applied).unwrap(),
        format!("--home {} update --apply ", home.path().display())
    );
}

#[test]
fn apply_swaps_the_staged_daemon() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("bin")).unwrap();
    std::fs::create_dir_all(home.path().join("staging")).unwrap();
    std::fs::write(home.path().join("bin/vekktord"), b"old").unwrap();
    std::fs::write(home.path().join("staging/vekktord"), b"new").unwrap();

    vktr::release::apply(home.path()).unwrap();

    assert_eq!(
        std::fs::read(home.path().join("bin/vekktord")).unwrap(),
        b"new"
    );
    assert!(!home.path().join("staging/vekktord").exists());
}

#[test]
fn apply_waits_for_a_launch_in_progress() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("bin")).unwrap();
    std::fs::create_dir_all(home.path().join("staging")).unwrap();
    std::fs::write(home.path().join("bin/vekktord"), b"old").unwrap();
    std::fs::write(home.path().join("staging/vekktord"), b"new").unwrap();
    let launch = vktr::lock::LaunchLock::acquire(home.path()).unwrap();

    let applying = {
        let home = home.path().to_path_buf();
        std::thread::spawn(move || vktr::release::apply(&home))
    };
    // apply can't signal that it is blocked, so give it time to swap if it isn't
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(
        std::fs::read(home.path().join("bin/vekktord")).unwrap(),
        b"old",
        "swapped while a launch held the lock"
    );

    drop(launch);
    applying.join().unwrap().unwrap();
    assert_eq!(
        std::fs::read(home.path().join("bin/vekktord")).unwrap(),
        b"new"
    );
}
