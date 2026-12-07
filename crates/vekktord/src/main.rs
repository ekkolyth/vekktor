use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use app::home::{self, HomeArgs};
use laravel::config::Env;
use protocol::home::{HOME_ENV, resolve};

// the scaffold's allocator, kept so the `mimalloc` dependency is used
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    let HomeArgs {
        home: flag,
        arguments,
    } = match home::take_home_flag(std::env::args_os().collect()) {
        Ok(split) => split,
        Err(error) => {
            eprintln!("vekktord: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(flag) = flag {
        return reexec(flag, arguments);
    }

    let home = match std::path::absolute(resolve(None, std::env::var_os(HOME_ENV))) {
        Ok(home) => home,
        Err(error) => {
            eprintln!("vekktord: {error}");
            return ExitCode::FAILURE;
        }
    };
    // the log folder is `logs` under the home folder (src/config/logging.rs)
    let logs = home.join("logs");
    if let Err(error) = std::fs::create_dir_all(&logs) {
        eprintln!("vekktord: {}: {error}", logs.display());
        return ExitCode::FAILURE;
    }

    // process variables only: a `.env` in the working directory belongs to some other app
    let process_env = Env::from_iter(
        std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?))),
    );
    app::configure()
        .replace_env(process_env)
        .with_env("APP_BASE_PATH", home.to_string_lossy().into_owned())
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", home::database_url(&home))
        .run()
}

// Laravel parses `std::env::args_os()` itself, so the flag becomes `VKTR_HOME` for a fresh
// copy of this process instead of reaching that parser
fn reexec(flag: PathBuf, arguments: Vec<OsString>) -> ExitCode {
    let mut arguments = arguments.into_iter();
    let program = arguments
        .next()
        .unwrap_or_else(|| OsString::from("vekktord"));
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("vekktord: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut command = Command::new(executable);
    command.args(arguments).env(HOME_ENV, flag);
    run_in_place(command, program)
}

#[cfg(unix)]
fn run_in_place(mut command: Command, program: OsString) -> ExitCode {
    use std::os::unix::process::CommandExt as _;
    let error = command.arg0(program).exec();
    eprintln!("vekktord: {error}");
    ExitCode::FAILURE
}

/// Windows has no `exec`: the copy runs as a child that shares this console (so Ctrl+C reaches
/// both), and its exit code becomes this process's. A supervisor should pass `VKTR_HOME` instead,
/// as `vktr launch` does, so the pid it starts is the daemon's own.
#[cfg(windows)]
#[allow(clippy::disallowed_methods)]
fn run_in_place(mut command: Command, _program: OsString) -> ExitCode {
    match command.status() {
        Ok(status) => status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from),
        Err(error) => {
            eprintln!("vekktord: {error}");
            ExitCode::FAILURE
        }
    }
}
