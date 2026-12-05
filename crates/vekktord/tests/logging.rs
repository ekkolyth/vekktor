use laravel::config::logging::LogChannel;
use laravel::testing::prelude::*;

#[laravel::test]
async fn daemon_logs_go_to_the_logs_folder_of_the_home(app: Application) {
    let logging = &app.config().logging;
    assert_eq!(logging.path, std::path::PathBuf::from("logs"));
    assert!(
        logging.channels.contains(&LogChannel::daily()),
        "{:?}",
        logging.channels
    );
    assert!(
        logging.channels.contains(&LogChannel::stderr()),
        "{:?}",
        logging.channels
    );
}
