use laravel::config::logging::{LogChannel, Logging};
use laravel::config::{self, Env};

// stderr for the supervisor's children, daily files in `<home>/logs`
#[config::section]
fn logging(env: &Env) -> Logging {
    Logging {
        channels: vec![LogChannel::stderr(), LogChannel::daily()],
        path: "logs".into(),
        ..Logging::from_env(env)
    }
}
