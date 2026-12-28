mod support;

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use app::daemon::Backoff;
use app::models::{Turn, TurnStatus};
use laravel::process::{self, ProcessFake};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use protocol::{Provider, ThreadId, WorktreeChoice};

const EXE: &str = "/opt/vekktor/vekktord";

/// Every faked process `run` started, as its arguments after `--home <home>`.
fn subcommands(processes: &ProcessFake, home: &Path) -> Vec<Vec<String>> {
    let home = home.display().to_string();
    processes
        .ran()
        .iter()
        .map(|process| {
            assert_eq!(process.program(), OsStr::new(EXE));
            let args: Vec<String> = process
                .arguments()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(&args[..2], ["--home", home.as_str()]);
            args[2..].to_vec()
        })
        .collect()
}

#[laravel::test]
fn restarts_back_off_from_half_a_second_to_ten_and_reset_on_readiness() {
    let mut backoff = Backoff::new();
    assert_eq!(backoff.next_delay(), Duration::from_millis(500));
    assert!(!backoff.startup_failed());
    assert_eq!(backoff.next_delay(), Duration::from_secs(1));
    assert!(!backoff.startup_failed());
    assert_eq!(backoff.next_delay(), Duration::from_secs(2));
    assert!(
        backoff.startup_failed(),
        "three restarts without readiness report a startup failure"
    );
    let later: Vec<Duration> = (0..4).map(|_| backoff.next_delay()).collect();
    assert_eq!(later, [4, 8, 10, 10].map(Duration::from_secs));

    backoff.ready();
    assert!(!backoff.startup_failed());
    assert_eq!(backoff.next_delay(), Duration::from_millis(500));
}

#[laravel::test]
async fn run_migrates_then_supervises_and_restarts_dead_children(
    _app: Application,
) -> laravel::Result<()> {
    let home = tempfile::tempdir()?;
    let processes = process::fake();
    let _queue = queue::fake();

    // Faked children are never `running()`, so the supervisor finds both
    // dead on its first 100 ms check and keeps restarting them on the backoff (0.5 s, then 1 s, ...).
    // How many restarts fit in 2 s depends on scheduling, so only the order and the minimum are fixed.
    let code = app::daemon::run(
        home.path(),
        Path::new(EXE),
        laravel::task::sleep(2.seconds()),
    )
    .await?;

    assert_eq!(code, 0);
    let ran = subcommands(&processes, home.path());
    assert_eq!(ran[0], ["migrate", "--force"]);
    assert_eq!(ran[1][0], "serve");
    assert_eq!(ran[2], ["queue:work", "--concurrency=64"]);
    let serve: Vec<&Vec<String>> = ran.iter().filter(|args| args[0] == "serve").collect();
    let work: Vec<&Vec<String>> = ran.iter().filter(|args| args[0] == "queue:work").collect();
    assert!(
        serve.len() >= 2 && work.len() >= 2,
        "each dead child was restarted: {ran:?}"
    );
    assert_eq!(
        ran.len(),
        1 + serve.len() + work.len(),
        "nothing else ran: {ran:?}"
    );
    assert!(serve.iter().all(
        |args| args[..4] == ["serve", "--host", "127.0.0.1", "--port"]
            && args[4].parse::<u16>().is_ok()
    ));
    assert!(
        serve.iter().all(|args| args[4] == serve[0][4]),
        "restarts keep the recorded port"
    );
    assert!(
        work.iter()
            .all(|args| args.as_slice() == ["queue:work", "--concurrency=64"])
    );
    processes.assert_ran_where(|process| {
        process
            .arguments()
            .get(2)
            .is_some_and(|arg| arg == "queue:work")
            && process.env("SERVER_PORT") == Some(OsStr::new(serve[0][4].as_str()))
    });
    assert!(!app::daemon::pid_file(home.path()).exists());
    assert_eq!(
        std::fs::read_to_string(app::daemon::port_file(home.path()))?,
        serve[0][4],
        "a clean stop keeps the port for the next start"
    );
    Ok(())
}

#[laravel::test]
async fn a_dead_worker_fails_the_replies_it_was_running(_app: Application) -> laravel::Result<()> {
    let home = tempfile::tempdir()?;
    let _processes = process::fake();
    let _queue = queue::fake();
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app::threads::create(protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id: thread_id,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: "go".into(),
        attachment_ids: vec![],
    })
    .await
    .expect("create");
    let turn_id = Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .first()
        .await?
        .unwrap()
        .id;

    // Boot recovery runs first and sees only a pending turn. 200 ms later the turn is "running", as if
    // the first queue:work had claimed it; that worker is then found dead and restarted.
    let claim = laravel::task::spawn(async move {
        laravel::task::sleep(200.milliseconds()).await;
        let mut turn = Turn::find(turn_id).await?.unwrap();
        laravel::model::update!(turn {
            status: TurnStatus::Running
        })
        .await?;
        Ok::<_, laravel::Error>(())
    });

    app::daemon::run(
        home.path(),
        Path::new(EXE),
        laravel::task::sleep(2.seconds()),
    )
    .await?;
    claim.await??;

    let turn = Turn::find(turn_id).await?.unwrap();
    assert_eq!(
        (turn.status, turn.error.as_deref()),
        (
            TurnStatus::Failed,
            Some("The runner restarted during this reply.")
        )
    );
    Ok(())
}

#[laravel::test]
fn the_recorded_port_is_reused_while_free() {
    let home = tempfile::tempdir().unwrap();
    let first = app::daemon::pick_port(home.path()).unwrap();
    std::fs::write(app::daemon::port_file(home.path()), first.to_string()).unwrap();
    assert_eq!(app::daemon::pick_port(home.path()).unwrap(), first);
    let _taken = std::net::TcpListener::bind(("127.0.0.1", first)).unwrap();
    assert_ne!(app::daemon::pick_port(home.path()).unwrap(), first);
}

#[cfg(unix)]
#[laravel::test]
async fn a_matching_executable_refuses_a_second_runner(_app: Application) -> laravel::Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        app::daemon::pid_file(home.path()),
        std::os::unix::process::parent_id().to_string(),
    )?;
    let _processes = process::fake();
    let _queue = queue::fake();
    let parent = platform::executable(std::os::unix::process::parent_id()).unwrap();
    assert_eq!(
        app::daemon::run(home.path(), &parent, std::future::ready(())).await?,
        1
    );
    Ok(())
}

#[cfg(unix)]
#[laravel::test]
async fn an_unrelated_live_process_does_not_block_startup(
    _app: Application,
) -> laravel::Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        app::daemon::pid_file(home.path()),
        std::os::unix::process::parent_id().to_string(),
    )?;
    let _processes = process::fake();
    let _queue = queue::fake();
    assert_eq!(
        app::daemon::run(
            home.path(),
            Path::new(EXE),
            laravel::task::sleep(1.seconds())
        )
        .await?,
        0
    );
    Ok(())
}

#[laravel::test]
async fn a_pid_file_naming_this_process_is_stale(_app: Application) -> laravel::Result<()> {
    // a restarted container can hand the runner the pid its previous run recorded
    let home = tempfile::tempdir()?;
    std::fs::write(
        app::daemon::pid_file(home.path()),
        std::process::id().to_string(),
    )?;
    let _processes = process::fake();
    let _queue = queue::fake();
    assert_eq!(
        app::daemon::run(
            home.path(),
            Path::new(EXE),
            laravel::task::sleep(1.seconds())
        )
        .await?,
        0
    );
    Ok(())
}

#[laravel::test]
async fn a_second_runner_cannot_start_before_the_first_writes_its_pid(
    _app: Application,
) -> laravel::Result<()> {
    let home = tempfile::tempdir()?;
    let dir = home.path().join("run");
    platform::private_dir(&dir)?;
    let held = platform::private_file()
        .write(true)
        .create_new(true)
        .open(dir.join("vekktord.lock"))?;
    held.try_lock().unwrap();
    let processes = process::fake();
    let _queue = queue::fake();
    assert_eq!(
        app::daemon::run(home.path(), Path::new(EXE), std::future::ready(())).await?,
        1
    );
    assert!(processes.ran().is_empty());
    Ok(())
}
