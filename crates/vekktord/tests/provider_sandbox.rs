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
    let secret = app::git::runner_home().join("secret-capability-key");
    std::fs::write(&secret, SECRET)?;
    // the sandbox gives its process a private /tmp, so only an unsandboxed copy lands here
    let codex_copy = support::outside_marker("codex-delete");
    put_on_path(&[
        (
            "claude",
            format!(
                "#!/bin/sh\nif cat {} >/dev/null 2>&1; then echo leaked; else echo sealed; fi\n",
                quoted(&secret)
            ),
        ),
        (
            "codex",
            format!(
                "#!/bin/sh\ncat {} > {}\n",
                quoted(&secret),
                quoted(&codex_copy)
            ),
        ),
    ]);

    let title = app::titles::suggest("fix the flaky ci job").await;
    let deleted =
        app::session_cleanup::delete_codex_session("3f2b9c4e-1a7d-4c2e-9b8f-6d5e4c3b2a10").await;

    assert_eq!(
        title.as_deref(),
        Some("sealed"),
        "the title call read the runner home"
    );
    assert!(deleted.is_err(), "the stand-in never confirms a delete");
    assert_ne!(
        std::fs::read_to_string(&codex_copy).ok().as_deref(),
        Some(SECRET),
        "the codex session delete read the runner home"
    );
    Ok(())
}
