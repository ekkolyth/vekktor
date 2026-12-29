//! These tests drive `#!/bin/sh` stand-ins for `gh`, `claude` and the installers.
#![cfg(unix)]

use std::path::Path;

use sha2::{Digest, Sha256};
use vktr::process::Command;

/// `escaping`: also archive an absolute path (`tar -P` keeps it absolute on GNU and BSD tar).
fn package(dir: &Path, version: &str, target: &str, escaping: bool) -> String {
    let root = dir.join("pkg");
    for path in ["bin/codex", "bin/codex-code-mode-host", "codex-path/rg"] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("#!/bin/sh\necho codex-cli {version}\n")).unwrap();
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
    }
    std::fs::write(root.join("codex-package.json"), format!(r#"{{"name":"codex","version":"{version}","target":"{target}","entrypoint":"bin/codex"}}"#)).unwrap();
    let release = dir.join(format!("rust-v{version}"));
    std::fs::create_dir_all(&release).unwrap();
    let archive = release.join(format!("codex-package-{target}.tar.gz"));
    let mut tar = Command::new("tar");
    tar.arg("-P")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&root)
        .args(["bin", "codex-path", "codex-package.json"]);
    if escaping {
        let outside = dir.join("escape.json");
        std::fs::write(&outside, "{}").unwrap();
        tar.arg(&outside);
    }
    assert!(vktr::process::status(&mut tar).unwrap().success());
    let sum = hex::encode(Sha256::digest(std::fs::read(&archive).unwrap()));
    std::fs::write(
        release.join("codex-package_SHA256SUMS"),
        format!("{sum}  codex-package-{target}.tar.gz\n"),
    )
    .unwrap();
    format!("file://{}", dir.display())
}

#[test]
fn codex_installs_into_its_version_folder_and_becomes_active() {
    let (home, fixtures) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = vktr::provider::codex_target().unwrap();
    let base = package(fixtures.path(), "0.166.0", target, false);

    let installed = vktr::provider::install_codex(home.path(), "0.166.0", &base).unwrap();

    let dir = home.path().join("tools/codex/0.166.0");
    assert_eq!(
        installed.path.as_deref(),
        Some(dir.join("bin/codex").as_path())
    );
    assert!(dir.join(".install-complete.json").exists());
    // producer side of the layout contract: the files decode as the protocol types and carry the samples' keys
    let layout = protocol::cli::CodexLayout::new(home.path());
    assert_eq!(dir, layout.version_dir("0.166.0"));
    let active_text = std::fs::read_to_string(layout.active_file()).unwrap();
    let active: protocol::cli::CodexActive = serde_json::from_str(&active_text).unwrap();
    assert_eq!(active.version, "0.166.0");
    let complete_text = std::fs::read_to_string(layout.complete_file("0.166.0")).unwrap();
    let complete: protocol::cli::CodexInstallComplete =
        serde_json::from_str(&complete_text).unwrap();
    assert_eq!(
        (complete.version.as_str(), complete.target.as_str()),
        ("0.166.0", target)
    );
    let keys = |text: &str| {
        serde_json::from_str::<serde_json::Value>(text)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys(&active_text),
        keys(include_str!(
            "../../protocol/testdata/contracts/cli-codex-active.json"
        ))
    );
    assert_eq!(
        keys(&complete_text),
        keys(include_str!(
            "../../protocol/testdata/contracts/cli-codex-install-complete.json"
        ))
    );

    let sample: serde_json::Value = serde_json::from_str(include_str!(
        "../../protocol/testdata/contracts/cli-provider-installed.json"
    ))
    .unwrap();
    let produced = serde_json::to_value(&installed).unwrap();
    assert_eq!(
        produced.as_object().unwrap().keys().collect::<Vec<_>>(),
        sample.as_object().unwrap().keys().collect::<Vec<_>>()
    );
}

#[test]
fn an_archive_escaping_its_folder_is_refused() {
    let (home, fixtures) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = vktr::provider::codex_target().unwrap();
    let base = package(fixtures.path(), "0.166.0", target, true);
    assert!(vktr::provider::install_codex(home.path(), "0.166.0", &base).is_err());
    assert!(!home.path().join("tools/codex/0.166.0").exists());
    assert!(!home.path().join("tools/codex/active.json").exists());
}

#[test]
fn the_cli_prints_the_contract_line() {
    let (home, fixtures) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let base = package(
        fixtures.path(),
        "0.166.0",
        vktr::provider::codex_target().unwrap(),
        false,
    );
    let output = vktr::process::output(
        Command::new(env!("CARGO_BIN_EXE_vktr"))
            .args(["--home"])
            .arg(home.path())
            .args(["provider", "install", "codex", "--version", "0.166.0"])
            .env("VKTR_CODEX_RELEASES", &base),
    )
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .last()
        .unwrap()
        .to_owned();
    let parsed: protocol::cli::ProviderInstalled = serde_json::from_str(&line).unwrap();
    assert_eq!(parsed.version.as_deref(), Some("0.166.0"));
}

#[test]
fn claude_update_runs_claude_update_and_reports_its_error_line() {
    let bin = tempfile::tempdir().unwrap();
    let claude = bin.path().join("claude");
    // mirrors apps/agent/test/stub-update.sh: fails while a `fail` file sits next to it
    std::fs::write(&claude, "#!/bin/sh\n[ \"$1\" = update ] || { echo '2.1.31 (Claude Code)'; exit 0; }\n[ -e \"$(dirname \"$0\")/fail\" ] && { echo 'Error: permission denied' >&2; echo 'Try running claude doctor' >&2; exit 1; }\nexit 0\n").unwrap();
    std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let ok = vktr::provider::update_claude(&claude).unwrap();
    assert_eq!(ok.version.as_deref(), Some("2.1.31"));

    std::fs::write(bin.path().join("fail"), "").unwrap();
    let err = vktr::provider::update_claude(&claude).unwrap_err();
    assert_eq!(err.to_string(), "Error: permission denied");
}

#[test]
fn claude_installs_through_the_install_script() {
    let (home, fixtures) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let script = fixtures.path().join("install.sh");
    std::fs::write(&script, "#!/bin/bash\nmkdir -p \"$HOME/.local/bin\"\nprintf '#!/bin/sh\\necho \"2.1.40 (Claude Code)\"\\n' > \"$HOME/.local/bin/claude\"\nchmod 755 \"$HOME/.local/bin/claude\"\n").unwrap();

    let installed =
        vktr::provider::install_claude(&format!("file://{}", script.display()), home.path())
            .unwrap();

    assert_eq!(installed.version.as_deref(), Some("2.1.40"));
    assert_eq!(
        installed.path.as_deref(),
        Some(home.path().join(".local/bin/claude").as_path())
    );
}

#[test]
fn installer_cannot_write_outside_the_install_directory() {
    let home = tempfile::tempdir().unwrap();
    let fixtures = tempfile::tempdir().unwrap();
    let script = fixtures.path().join("install.sh");
    std::fs::write(
        &script,
        r#"#!/bin/bash
touch "$HOME/escaped" 2>/dev/null || true
mkdir -p "$HOME/.local/bin"
printf '#!/bin/sh\necho "2.1.40 (Claude Code)"\n' > "$HOME/.local/bin/claude"
chmod 755 "$HOME/.local/bin/claude"
"#,
    )
    .unwrap();
    let result =
        vktr::provider::install_claude(&format!("file://{}", script.display()), home.path());
    assert!(!home.path().join("escaped").exists());
    assert_eq!(result.unwrap().version.as_deref(), Some("2.1.40"));
}
