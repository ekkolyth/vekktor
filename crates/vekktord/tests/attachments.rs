mod support;

use support::Client;

use std::path::PathBuf;

use app::attachments::{AttachedFile, attachment_text, is_image, limit_error};
use app::models::Attachment;
use laravel::queue;
use laravel::testing::prelude::*;
use protocol::{Provider, ThreadId, WorktreeChoice};

#[laravel::test]
fn attachment_text_matches_ekkoos() {
    let files = vec![
        (
            "notes \"v2\".md".to_owned(),
            PathBuf::from("/h/attachments/t/01J-notes__v2_.md"),
        ),
        (
            "line\u{2028}sep.txt".to_owned(),
            PathBuf::from("/h/attachments/t/01K-line_sep.txt"),
        ),
    ];
    assert_eq!(
        attachment_text(&files),
        "\n\n[Attached file \"notes \\\"v2\\\".md\" is saved at: /h/attachments/t/01J-notes__v2_.md]\
         \n\n[Attached file \"line\\u2028sep.txt\" is saved at: /h/attachments/t/01K-line_sep.txt]"
    );
}

#[laravel::test]
fn only_native_image_types_are_images() {
    for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
        assert!(is_image(mime));
    }
    assert!(!is_image("image/svg+xml"));
}

const IMAGE_LIMIT: Option<&str> = Some("Images can be up to 3.75 MiB each and 18 MiB combined.");

fn images(sizes: &[i64]) -> Vec<AttachedFile<'static>> {
    sizes
        .iter()
        .map(|&size_bytes| AttachedFile {
            name: "image.png",
            mime: "image/png",
            size_bytes,
        })
        .collect()
}

#[laravel::test]
fn files_are_limited_by_count_name_and_size() {
    let name = "a".repeat(255);
    let at_limit = || AttachedFile {
        name: &name,
        mime: "application/octet-stream",
        size_bytes: 20 * 1024 * 1024,
    };
    assert_eq!(
        limit_error(&(0..10).map(|_| at_limit()).collect::<Vec<_>>()),
        None
    );
    assert_eq!(
        limit_error(&(0..11).map(|_| at_limit()).collect::<Vec<_>>()),
        Some("Attach up to 10 files.")
    );
    let long_name = "a".repeat(256);
    assert_eq!(
        limit_error(&[AttachedFile {
            name: &long_name,
            ..at_limit()
        }]),
        Some("Filenames can be up to 255 characters.")
    );
    assert_eq!(
        limit_error(&[AttachedFile {
            size_bytes: 20 * 1024 * 1024 + 1,
            ..at_limit()
        }]),
        Some("Files can be up to 20 MiB.")
    );
}

#[laravel::test]
fn images_are_limited_each_and_by_their_combined_encoded_size() {
    let exact = [3_932_160, 3_932_160, 3_932_160, 3_932_160, 3_145_728];
    assert_eq!(limit_error(&images(&exact)), None);
    assert_eq!(limit_error(&images(&[3_932_161])), IMAGE_LIMIT);
    assert_eq!(
        limit_error(&images(&[
            3_932_160, 3_932_160, 3_932_160, 3_932_160, 3_145_729
        ])),
        IMAGE_LIMIT
    );
    // under the raw total, but each file's base64 rounds up past the encoded total
    assert_eq!(
        limit_error(&images(&[
            3_932_159, 3_932_159, 3_932_159, 3_932_159, 3_145_732
        ])),
        IMAGE_LIMIT
    );
    assert_eq!(
        limit_error(&[AttachedFile {
            name: "file.bin",
            mime: "image/svg+xml",
            size_bytes: 20 * 1024 * 1024,
        }]),
        None
    );
}

#[laravel::test(app = support::in_temp_home)]
async fn an_upload_is_staged_for_an_hour(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    let thread = laravel::str::ulid();
    app.freeze_time();

    let response = app
        .post(&format!(
            "/api/attachments?thread_id={thread}&name=my%20notes.md"
        ))
        .client(&token)
        .header("content-type", "text/markdown")
        .body(b"hello".to_vec())
        .await;

    response.assert_created();
    let body: protocol::Attachment = serde_json::from_value(response.json())?;
    let row = Attachment::find(body.id.0).await?.unwrap();
    assert_eq!(
        (row.name.as_str(), row.mime.as_str(), row.size_bytes),
        ("my notes.md", "text/markdown", 5)
    );
    assert_eq!(
        row.expires_at,
        Some(
            app::worktrees::stored_precision(laravel::now().timestamp())
                + laravel::time::SignedDuration::from_hours(1)
        )
    );
    assert!(row.message_id.is_none() && row.queued_message_id.is_none());
    let path = std::path::Path::new(&row.storage_path);
    assert_eq!(
        path.file_name().unwrap().to_str().unwrap(),
        format!("{}-my_notes.md", row.id)
    );
    assert_eq!(std::fs::read(path)?, b"hello");
    assert!(
        support::changes("attachment")
            .await
            .iter()
            .any(|(op, _)| op == "upsert")
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_oversized_file_is_refused(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    app.post(&format!(
        "/api/attachments?thread_id={}&name=big.bin",
        laravel::str::ulid()
    ))
    .client(&token)
    .header("content-type", "application/octet-stream")
    .body(vec![0u8; 20 * 1024 * 1024 + 1])
    .await
    .assert_unprocessable()
    .assert_json(serde_json::json!({ "code": "invalid", "message": "Files can be up to 20 MiB." }));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_stored_file_is_served_with_its_type(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    let row = app::attachments::store(laravel::str::ulid(), "shot.png", "image/png", b"PNGDATA")
        .await
        .expect("store");

    let response = app
        .get(&format!("/api/attachments/{}", row.id))
        .client(&token)
        .await;

    response
        .assert_ok()
        .assert_header("content-type", "image/png");
    assert_eq!(response.text(), "PNGDATA");
    app.get(&format!("/api/attachments/{}", laravel::str::ulid()))
        .client(&token)
        .await
        .assert_not_found();
    Ok(())
}

async fn upload(
    app: &Application,
    token: &str,
    thread: ThreadId,
    name: &str,
) -> protocol::Attachment {
    let response = app
        .post(&format!(
            "/api/attachments?thread_id={}&name={name}",
            thread.0
        ))
        .client(token)
        .header("content-type", "text/plain")
        .body(b"data".to_vec())
        .await;
    serde_json::from_value(response.json()).expect("an Attachment body")
}

#[laravel::test(app = support::in_temp_home)]
async fn an_upload_to_a_deleted_thread_is_refused(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    let now = laravel::now().timestamp();
    let thread = laravel::model::create!(app::models::Thread {
        title: "Gone",
        provider: app::models::Provider::Claude,
        model: "claude-sonnet-5-5",
        created_at: now,
        last_message_at: now,
        deleted_at: Some(now),
    })
    .await?;
    app.post(&format!(
        "/api/attachments?thread_id={}&name=a.txt",
        thread.id
    ))
    .client(&token)
    .header("content-type", "text/plain")
    .body(b"data".to_vec())
    .await
    .assert_not_found()
    .assert_json(serde_json::json!({ "code": "not_found", "message": "Thread not found." }));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_upload_name_cannot_leave_the_threads_folder(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    let thread = ThreadId(laravel::str::Ulid::new());
    let folder = app::git::runner_home()
        .join("attachments")
        .join(thread.0.to_string());
    let long = "a".repeat(255);
    for (name, expected) in [
        ("..%2F..%2Fx", "x"),
        ("..", "file"),
        ("", "file"),
        (long.as_str(), ""),
    ] {
        let staged = upload(&app, &token, thread, name).await;
        let row = Attachment::find(staged.id.0).await?.unwrap();
        let path = PathBuf::from(&row.storage_path);
        assert_eq!(path.parent(), Some(folder.as_path()), "{name}");
        let file_name = path.file_name().unwrap().to_str().unwrap();
        assert!(file_name.len() <= 255, "{name}");
        if !expected.is_empty() {
            assert_eq!(file_name, format!("{}-{expected}", row.id), "{name}");
        }
    }
    Ok(())
}

// providers read an image's type from its extension
#[laravel::test(app = support::in_temp_home)]
async fn a_long_upload_name_keeps_its_extension(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    let thread = ThreadId(laravel::str::Ulid::new());
    let name = format!("{}.png", "a".repeat(240));

    let staged = upload(&app, &token, thread, &name).await;

    let row = Attachment::find(staged.id.0).await?.unwrap();
    let path = PathBuf::from(&row.storage_path);
    let file_name = path.file_name().unwrap().to_str().unwrap();
    assert!(file_name.len() <= 255);
    assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("png"));
    Ok(())
}

// The upload lands before the thread row exists, so `attachments.thread_id` has no foreign key.
#[laravel::test(app = support::in_temp_home)]
async fn sending_claims_staged_uploads(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread = ThreadId(laravel::str::Ulid::new());
    let staged = upload(&app, &token, thread, "a.txt").await;

    let body = protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id: thread,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "read it".into(),
        attachment_ids: vec![staged.id],
    };
    app.post("/api/threads")
        .client(&token)
        .json(&body)
        .await
        .assert_no_content();

    let row = Attachment::find(staged.id.0).await?.unwrap();
    assert!(row.message_id.is_some() && row.expires_at.is_none());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn expired_uploads_are_pruned_with_their_files(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    let staged = upload(&app, &token, ThreadId(laravel::str::Ulid::new()), "old.txt").await;
    let path = Attachment::find(staged.id.0).await?.unwrap().storage_path;
    app.travel(laravel::time::ToSpan::minutes(30));
    let fresh = upload(&app, &token, ThreadId(laravel::str::Ulid::new()), "new.txt").await;

    app.travel(laravel::time::ToSpan::minutes(31));
    assert_eq!(app::attachments::prune_expired().await?, 1);

    assert!(Attachment::find(fresh.id.0).await?.is_some());
    assert!(Attachment::find(staged.id.0).await?.is_none());
    assert!(!std::path::Path::new(&path).exists());
    assert!(
        support::changes("attachment")
            .await
            .iter()
            .any(|(op, _)| op == "delete")
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_expired_upload_cannot_be_sent(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread = ThreadId(laravel::str::Ulid::new());
    let staged = upload(&app, &token, thread, "late.txt").await;
    app.travel(laravel::time::ToSpan::minutes(61));

    let body = protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id: thread,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "x".into(),
        attachment_ids: vec![staged.id],
    };
    app.post("/api/threads")
        .client(&token)
        .json(&body)
        .await
        .assert_unprocessable()
        .assert_json(serde_json::json!({ "code": "invalid", "message": "That file is missing or its details do not match. Attach it again." }));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn removing_a_queued_message_deletes_its_files(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let thread = ThreadId(laravel::str::Ulid::new());
    let body = protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id: thread,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "first".into(),
        attachment_ids: vec![],
    };
    app.post("/api/threads")
        .client(&token)
        .json(&body)
        .await
        .assert_no_content();
    let staged = upload(&app, &token, thread, "q.txt").await;
    let send = protocol::SendMessage {
        model_options: Default::default(),
        command_id: support::command_id(),
        content: "second".into(),
        model: "claude-sonnet-5-5".into(),
        attachment_ids: vec![staged.id],
    };
    app.post(&format!("/api/threads/{}/messages", thread.0))
        .client(&token)
        .json(&send)
        .await
        .assert_no_content();
    let path = Attachment::find(staged.id.0).await?.unwrap().storage_path;
    let queued = app::models::QueuedMessage::query().first().await?.unwrap();

    app.delete(&format!("/api/queued/{}", queued.id))
        .client(&token)
        .json(&protocol::CommandOnly {
            command_id: support::command_id(),
        })
        .await
        .assert_no_content();

    assert!(!std::path::Path::new(&path).exists());
    Ok(())
}
