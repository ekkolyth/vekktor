mod support;

use support::Client;

use app::models::{PrLink, PrState};
use laravel::process;
use laravel::testing::prelude::*;
use protocol::{AddPrLink, ThreadId};

#[test]
fn a_pr_url_parses_like_the_harness() {
    for suffix in ["", "/files", "?diff=split", "#discussion"] {
        assert_eq!(
            app::pr_links::parse_pr_url(&format!(
                "https://github.com/ekkolyth/ekko-os/pull/240{suffix}"
            )),
            Some(("ekkolyth/ekko-os".to_owned(), 240)),
            "{suffix}"
        );
    }
    for url in [
        "https://example.com/x",
        "https://github.com/a/b/issues/1",
        "http://github.com/a/b/pull/1",
        "https://github.com.evil.invalid/a/b/pull/1",
        "https://github.com/a/b/pull/0",
        "https://github.com/a/b/pull/9007199254740992",
    ] {
        assert_eq!(app::pr_links::parse_pr_url(url), None, "{url}");
    }
}

#[test]
fn an_origin_url_gives_the_repo() {
    for url in [
        "https://github.com/Ekkolyth/ekko-os.git",
        "https://github.com/ekkolyth/ekko-os",
        "git@github.com:ekkolyth/ekko-os.git",
        "ssh://git@github.com/ekkolyth/ekko-os.git",
    ] {
        assert_eq!(
            app::pr_links::parse_remote_repo(url),
            Some("ekkolyth/ekko-os".to_owned()),
            "{url}"
        );
    }
    for url in [
        "https://gitlab.com/a/b.git",
        "git@github.com:a",
        "https://github.com/a/b/c",
    ] {
        assert_eq!(app::pr_links::parse_remote_repo(url), None, "{url}");
    }
}

#[laravel::test]
async fn adding_a_pr_link_lowercases_the_repo_and_dedupes(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    seeded.pr_link.clone().delete().await?;
    let token = support::token().await;
    for url in [
        "https://github.com/Ekkolyth/Ekko-OS/pull/7",
        "https://github.com/ekkolyth/ekko-os/pull/7/files",
    ] {
        app.post(&format!("/api/threads/{}/pr-links", seeded.thread.id))
            .client(&token)
            .json(&AddPrLink {
                command_id: support::command_id(),
                url: url.to_owned(),
            })
            .await
            .assert_no_content();
    }
    let links = PrLink::query().get().await?;
    assert_eq!(links.len(), 1);
    assert_eq!(
        (links[0].repo.as_str(), links[0].number, links[0].state),
        ("ekkolyth/ekko-os", 7, PrState::Open)
    );
    assert_eq!(links[0].url, "https://github.com/Ekkolyth/Ekko-OS/pull/7");
    assert!(!support::changes("pr_link").await.is_empty());
    Ok(())
}

/// The producer side of `add-pr-link.json`: the daemon accepts the sample the client sends.
#[laravel::test]
async fn the_add_pr_link_sample_is_accepted(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    seeded.pr_link.clone().delete().await?;
    let token = support::token().await;
    app.post(&format!("/api/threads/{}/pr-links", seeded.thread.id))
        .client(&token)
        .json(&support::sample("add-pr-link.json"))
        .await
        .assert_no_content();
    let link = PrLink::query().first().await?.expect("added link");
    assert_eq!((link.repo.as_str(), link.number), ("ekkolyth/ekko-os", 240));
    Ok(())
}

#[laravel::test]
async fn a_non_pr_url_is_refused(app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let token = support::token().await;
    let response = app
        .post(&format!("/api/threads/{}/pr-links", seeded.thread.id))
        .client(&token)
        .json(&AddPrLink {
            command_id: support::command_id(),
            url: "https://github.com/a/b/issues/1".to_owned(),
        })
        .await;
    response.assert_unprocessable();
    let error: protocol::CommandError = serde_json::from_value(response.json())?;
    assert_eq!(error.code, protocol::ErrorCode::Invalid);
    assert_eq!(error.message, app::pr_links::NOT_A_PR_LINK);
    Ok(())
}

#[laravel::test]
async fn removing_a_pr_link_deletes_it_and_a_missing_one_is_a_no_op(
    app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let token = support::token().await;
    for _ in 0..2 {
        app.delete(&format!("/api/pr-links/{}", seeded.pr_link.id))
            .client(&token)
            .json(&protocol::CommandOnly {
                command_id: support::command_id(),
            })
            .await
            .assert_no_content();
    }
    assert_eq!(PrLink::query().count().await?, 0);
    assert!(
        support::changes("pr_link")
            .await
            .iter()
            .any(|(op, row)| op == "delete" && row.is_none())
    );
    Ok(())
}

#[laravel::test(app = support::with_gh)]
async fn the_probe_finds_the_branch_pr_from_outside_the_worktree(
    _app: Application,
) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    seeded.pr_link.clone().delete().await?;
    let processes = process::fake()
        .with("git * symbolic-ref --quiet --short HEAD", "renamed\n")
        .with(
            "git * remote get-url origin",
            "git@github.com:ekkolyth/ekko-os.git\n",
        )
        .with(
            "gh pr list --repo ekkolyth/ekko-os --head renamed *",
            r#"[{"number":9,"url":"https://github.com/ekkolyth/ekko-os/pull/9","state":"MERGED"}]"#,
        );
    app::pr_links::probe_branch(ThreadId(seeded.thread.id)).await?;
    // decision 16a: gh never runs inside the agent-writable worktree
    processes.assert_ran_where(|run| {
        run.command().starts_with("gh ") && run.path() == app::git::runner_home().as_path()
    });
    let link = PrLink::query().first().await?.expect("probed link");
    assert_eq!(
        (link.repo.as_str(), link.number, link.state),
        ("ekkolyth/ekko-os", 9, PrState::Merged)
    );
    Ok(())
}

#[laravel::test(app = support::with_gh)]
async fn refresh_updates_open_links_only(_app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let processes = process::fake().with(
        "gh pr view 240 --repo ekkolyth/ekko-os --json state",
        r#"{"state":"CLOSED"}"#,
    );
    app::pr_links::refresh_open().await?;
    assert_eq!(
        PrLink::find_or_fail(seeded.pr_link.id).await?.state,
        PrState::Closed
    );
    app::pr_links::refresh_open().await?;
    processes.assert_ran_times("gh pr view 240 --repo ekkolyth/ekko-os --json state", 1);
    Ok(())
}

#[laravel::test(app = support::with_gh)]
async fn refresh_skips_a_deleted_threads_links(_app: Application) -> laravel::Result<()> {
    let seeded = support::seed().await?;
    let mut thread = seeded.thread.clone();
    laravel::model::update!(thread {
        deleted_at: Some(laravel::now().timestamp())
    })
    .await?;
    let processes = process::fake().with(
        "gh pr view 240 --repo ekkolyth/ekko-os --json state",
        r#"{"state":"CLOSED"}"#,
    );

    app::pr_links::refresh_open().await?;

    processes.assert_ran_times("gh pr view 240 --repo ekkolyth/ekko-os --json state", 0);
    assert_eq!(
        PrLink::find_or_fail(seeded.pr_link.id).await?.state,
        PrState::Open
    );
    Ok(())
}

#[laravel::test]
async fn a_missing_gh_is_skipped(_app: Application) -> laravel::Result<()> {
    // The default test app sets GH_BIN to a missing binary, so this spawns nothing real.
    let seeded = support::seed().await?;
    app::pr_links::probe_branch(ThreadId(seeded.thread.id)).await?;
    app::pr_links::refresh_open().await?;
    assert_eq!(
        PrLink::find_or_fail(seeded.pr_link.id).await?.state,
        PrState::Open
    );
    Ok(())
}

#[laravel::test]
async fn opening_the_stream_dispatches_a_refresh(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let token = support::token().await;
    // `after=999` answers at once with snapshot_required (tests/stream.rs), so the
    // request returns instead of holding the stream open
    let _response = app
        .get("/api/changes/stream?after=999")
        .client(&token)
        .await;
    queue.assert_pushed_where::<app::jobs::RefreshPrLinks>(|job| job.thread_id.is_none());
    Ok(())
}

#[laravel::test]
async fn finishing_a_turn_dispatches_a_refresh_for_its_thread(
    _app: Application,
) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let seeded = support::seed().await?;
    let mut turn = seeded.turn.clone();
    laravel::model::update!(turn {
        status: app::models::TurnStatus::Running
    })
    .await?;
    app::threads::finish_turn(turn, app::threads::TurnEnd::Completed).await?;
    queue.assert_pushed_where::<app::jobs::RefreshPrLinks>(|job| {
        job.thread_id == Some(ThreadId(seeded.thread.id))
    });
    Ok(())
}
