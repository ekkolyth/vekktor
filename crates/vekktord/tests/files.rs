mod support;

use support::Client;

use app::models::Worktree;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use protocol::{CommandError, ErrorCode, FileContent};

async fn worktree_at(seeded: &support::Seeded, path: &std::path::Path) -> laravel::Result<()> {
    let mut worktree = Worktree::find_or_fail(seeded.worktree.id).await?;
    laravel::model::update!(worktree {
        path: Some(path.display().to_string())
    })
    .await?;
    Ok(())
}

// vekktord has no URL-encoding crate; the test paths are ASCII
fn encode(path: &str) -> String {
    path.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

async fn read(app: &Application, thread: laravel::str::Ulid, path: &str) -> TestResponse {
    let token = support::token().await;
    app.get(&format!("/api/threads/{thread}/file?path={}", encode(path)))
        .client(&token)
        .await
}

fn error_code(response: &TestResponse) -> ErrorCode {
    serde_json::from_value::<CommandError>(response.json())
        .expect("command error")
        .code
}

#[laravel::test]
async fn a_file_inside_the_worktree_is_read(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join("src"))?;
    std::fs::write(root.path().join("src/main.rs"), "fn main() {}\n")?;
    worktree_at(&seeded, root.path()).await?;

    let absolute = root.path().join("src/main.rs").display().to_string();
    for path in ["src/main.rs", absolute.as_str()] {
        let response = read(&app, seeded.thread.id, path).await;
        response.assert_ok();
        support::assert_same_shape(
            &response.json(),
            &support::sample("file-content.json"),
            "file-content",
        );
        let file: FileContent = serde_json::from_value(response.json())?;
        assert_eq!(
            (file.content.as_str(), file.truncated),
            ("fn main() {}\n", false)
        );
    }
    Ok(())
}

#[laravel::test]
async fn paths_outside_the_worktree_are_refused(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    // The file it must not reach exists, because a missing outside path answers `NotFound`
    // (canonicalize runs before the containment check).
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("worktree");
    std::fs::create_dir(&root)?;
    let secret = parent.path().join("secret.txt");
    std::fs::write(&secret, "x")?;
    // a sibling that shares the worktree's name as a prefix
    let sibling = parent.path().join("worktree-evil");
    std::fs::create_dir(&sibling)?;
    std::fs::write(sibling.join("secret.txt"), "x")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, root.join("link.txt"))?;
    worktree_at(&seeded, &root).await?;

    let mut paths = vec![
        "../secret.txt".to_owned(),
        "../worktree-evil/secret.txt".to_owned(),
        secret.display().to_string(),
    ];
    if cfg!(unix) {
        paths.push("link.txt".to_owned());
    }
    for path in paths {
        let response = read(&app, seeded.thread.id, &path).await;
        response.assert_status(403);
        assert_eq!(error_code(&response), ErrorCode::OutsideWorktree, "{path}");
    }
    Ok(())
}

#[laravel::test]
async fn a_chats_thread_has_no_worktree_to_read(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut thread = seeded.thread.clone();
    laravel::model::update!(thread {
        worktree_id: None,
        project_id: None
    })
    .await?;
    let response = read(&app, thread.id, "README.md").await;
    assert_eq!(error_code(&response), ErrorCode::OutsideWorktree);

    let token = support::token().await;
    let without_path = app
        .get(&format!("/api/threads/{}/file", thread.id))
        .client(&token)
        .await;
    assert!(!without_path.status().is_success());
    Ok(())
}

#[laravel::test]
async fn missing_binary_and_large_files(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let root = tempfile::tempdir()?;
    std::fs::write(
        root.path().join("image.bin"),
        [0x89, b'P', b'N', b'G', 0, 1],
    )?;
    std::fs::write(root.path().join("latin1.txt"), [b'c', b'a', b'f', 0xE9])?;
    // 'é' is 2 bytes; put one across the 256 KB cut
    let mut big = "a".repeat(app::files::FILE_READ_LIMIT - 1);
    big.push('é');
    big.push_str("tail");
    std::fs::write(root.path().join("big.txt"), &big)?;
    std::fs::create_dir(root.path().join("folder"))?;
    worktree_at(&seeded, root.path()).await?;

    let missing = read(&app, seeded.thread.id, "nope.rs").await;
    missing.assert_not_found();
    assert_eq!(error_code(&missing), ErrorCode::NotFound);
    for path in ["image.bin", "latin1.txt", "folder"] {
        assert_eq!(
            error_code(&read(&app, seeded.thread.id, path).await),
            ErrorCode::Binary,
            "{path}"
        );
    }
    let file: FileContent =
        serde_json::from_value(read(&app, seeded.thread.id, "big.txt").await.json())?;
    assert!(file.truncated);
    assert_eq!(file.content.len(), app::files::FILE_READ_LIMIT - 1);
    Ok(())
}

/// Opening a named pipe for reading waits for a writer, so a pipe in the worktree must be refused
/// before it is opened. The read runs on its own thread so a hang fails the test instead of
/// stalling it.
#[cfg(unix)]
#[test]
fn a_named_pipe_in_the_worktree_is_refused_without_opening_it() {
    let root = tempfile::tempdir().expect("temp dir");
    let pipe = root.path().join("pipe");
    let path = std::ffi::CString::new(pipe.to_str().expect("utf-8 path")).expect("no NUL");
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let (sender, receiver) = std::sync::mpsc::channel();
    let worktree = root.path().to_owned();
    std::thread::spawn(move || {
        let _ = sender.send(app::files::read_worktree_file(Some(&worktree), "pipe"));
    });

    let outcome = receiver.recv_timeout(std::time::Duration::from_secs(2));

    // a hung reader is released by a writer, so it doesn't outlive the test; read and write
    // together never waits for the other end
    drop(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe),
    );
    let result = outcome.expect("the read hung waiting for a pipe writer");
    assert!(matches!(result, Err(app::errors::ApiError::Binary(_))));
}
