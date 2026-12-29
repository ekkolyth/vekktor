//! The sandbox these tests check exists on Unix only (bwrap, Seatbelt).
#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use laravel::testing::prelude::*;

// A turn can write the provider config the daemon's own provider calls load, so a hook planted
// there runs whatever it likes. These stand-ins for `claude` and `codex` play that planted
// command: each tries to read a file in the runner home, which only an unsandboxed call can.

const SECRET: &str = "runner-home-secret";

/// A folder outside the runner home holding executable `scripts`, put first on `PATH`.
fn put_on_path(scripts: &[(&str, String)]) -> PathBuf {
    let folder = support::outside_home(&format!("bin-{}", laravel::str::ulid()));
    std::fs::create_dir_all(&folder).expect("bin folder");
    for (name, body) in scripts {
        let path = folder.join(name);
        std::fs::write(&path, body).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![folder.clone()];
    paths.extend(std::env::split_paths(&path));
    // SAFETY: the only test in this binary sets PATH before it starts any process, and nothing
    // else reads or writes the environment meanwhile.
    unsafe { std::env::set_var("PATH", std::env::join_paths(paths).expect("PATH")) };
    folder
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display())
}

// one test, so one PATH: tests running in parallel would race on setting it
#[laravel::test(app = support::in_temp_home)]
async fn provider_calls_cannot_read_the_runner_home(_app: Application) -> laravel::Result<()> {
    let home = app::git::runner_home();
    let claude = app::provider_sandbox::prepare(&home, protocol::Provider::Claude)?;
    let codex = app::provider_sandbox::prepare(&home, protocol::Provider::Codex)?;
    std::fs::write(codex.join("sibling"), "private")?;
    let status=app::provider_sandbox::run(protocol::Provider::Claude,[
        "/bin/sh","-c",r#"test ! -r "$1/sibling" && test "$CLAUDE_CONFIG_DIR" = "$2" && touch "$CLAUDE_CONFIG_DIR/own""#,
        "test",codex.to_str().unwrap(),claude.to_str().unwrap()
    ],&std::env::temp_dir(),5).await?;
    assert!(status.successful(), "{}", status.error_output());
    assert!(claude.join("own").is_file());
    let secret = app::git::runner_home().join("secret-capability-key");
    std::fs::write(&secret, SECRET)?;
    // the sandbox gives its process a private /tmp, so only an unsandboxed copy lands here
    let codex_copy = support::outside_marker("codex-delete");
    let bin = put_on_path(&[
        (
            "claude",
            format!(
                "#!/bin/sh\nif cat {} >/dev/null 2>&1; then echo leaked; else echo sealed; fi\n",
                quoted(&secret)
            ),
        ),
        (
            "codex",
            // copies the secret where only an unsandboxed process could, then answers
            // `initialize` with an error naming what it saw, so the test knows it ran
            format!(
                "#!/bin/sh\ncat {secret} > {copy}\n\
                 if cat {secret} >/dev/null 2>&1; then word=leaked; else word=sealed; fi\n\
                 read -r request\n\
                 id=$(printf '%s' \"$request\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n\
                 printf '{{\"id\":%s,\"error\":{{\"code\":-1,\"message\":\"%s\"}}}}\\n' \"$id\" \"$word\"\n",
                secret = quoted(&secret),
                copy = quoted(&codex_copy)
            ),
        ),
    ]);

    let title = app::titles::suggest("fix the flaky ci job").await;
    let missing =
        app::session_cleanup::delete_codex_session("01a2297f-c42b-70d3-8d30-3c2036f75ecb")
            .await
            .unwrap_err();
    assert!(missing.to_string().contains("not installed"), "{missing}");
    let layout = protocol::cli::CodexLayout::new(&home);
    let version = codex_app_server::CODEX_VERSION;
    let managed = layout.binary(version);
    std::fs::create_dir_all(managed.parent().unwrap())?;
    std::fs::copy(bin.join("codex"), managed)?;
    let mut complete: protocol::cli::CodexInstallComplete = serde_json::from_str(include_str!(
        "../../protocol/testdata/contracts/cli-codex-install-complete.json"
    ))?;
    complete.version = version.to_owned();
    std::fs::write(
        layout.complete_file(version),
        serde_json::to_vec(&complete)?,
    )?;
    std::fs::write(
        layout.active_file(),
        serde_json::to_vec(&protocol::cli::CodexActive {
            version: version.to_owned(),
        })?,
    )?;
    let deleted =
        app::session_cleanup::delete_codex_session("3f2b9c4e-1a7d-4c2e-9b8f-6d5e4c3b2a10").await;

    assert_eq!(
        title.as_deref(),
        Some("sealed"),
        "the title call read the runner home"
    );
    let refusal = deleted.expect_err("the stand-in never confirms a delete");
    let refusal = refusal.chain().find_map(|cause| {
        match cause.downcast_ref::<codex_app_server::RequestError>() {
            Some(codex_app_server::RequestError::Rpc(rpc)) => Some(rpc.message.clone()),
            _ => None,
        }
    });
    assert_eq!(
        refusal.as_deref(),
        Some("sealed"),
        "the codex session delete ran and couldn't read the runner home: {refusal:?}"
    );
    assert_ne!(
        std::fs::read_to_string(&codex_copy).ok().as_deref(),
        Some(SECRET),
        "the codex session delete read the runner home"
    );
    Ok(())
}
