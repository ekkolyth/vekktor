mod support;

use laravel::config::logging::LogChannel;
use laravel::testing::prelude::*;

#[laravel::test(app = support::in_temp_home)]
async fn daemon_logs_go_to_the_logs_folder_of_the_home(app: Application) {
    let logging = &app.config().logging;
    assert!(
        logging.channels.contains(&LogChannel::stderr()),
        "{:?}",
        logging.channels
    );

    let guard = app.init_logging().expect("logger installed");
    tracing::error!("logging test line");
    drop(guard);

    let folder = app::git::runner_home().join("logs");
    let written = std::fs::read_dir(&folder)
        .unwrap_or_else(|error| panic!("{}: {error}", folder.display()))
        .filter_map(Result::ok)
        .any(|entry| {
            std::fs::read_to_string(entry.path())
                .is_ok_and(|text| text.contains("logging test line"))
        });
    assert!(
        written,
        "no log file under {} has the line",
        folder.display()
    );
}
