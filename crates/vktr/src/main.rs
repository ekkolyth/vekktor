use std::path::Path;
use std::process::ExitCode;

use clap::Parser;
use protocol::home::{HOME_ENV, resolve};
use vktr::cli::{Cli, Command, ProviderAction, ProviderArg};
use vktr::{daemon, provider, release};

#[cfg(windows)]
mod windows_sandbox;
fn main() -> ExitCode {
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__sandbox")) {
        return windows_sandbox::run().unwrap_or_else(|error| {
            eprintln!("Cannot start the Windows sandbox: {error}");
            ExitCode::FAILURE
        });
    }
    let cli = Cli::parse();
    let home = resolve(cli.home, std::env::var_os(HOME_ENV));
    match run(&home, cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(home: &Path, command: Command) -> anyhow::Result<()> {
    let home = std::path::absolute(home)?;
    let gh = Path::new("gh");
    let vekktord = daemon::chosen(&home);
    match command {
        Command::Install => {
            release::install(&home, gh, &format!("v{}", env!("CARGO_PKG_VERSION")))?;
        }
        Command::Update { apply: false } => release::update(&home, gh)?,
        Command::Update { apply: true } => release::apply(&home)?,
        Command::Launch { json } => {
            let launched = daemon::launch(&home, &vekktord)?;
            if json {
                println!("{}", serde_json::to_string(&launched)?);
            } else {
                println!("{}", daemon::status(&home));
            }
        }
        Command::Pair { json } => {
            let token = daemon::pair(&home, &vekktord)?;
            if json {
                println!("{}", serde_json::to_string(&token)?);
            } else {
                println!("{}", token.token);
            }
        }
        Command::Status => {
            let status = daemon::status(&home);
            println!("{status}");
        }
        Command::Stop => {
            if daemon::stop(&home)? {
                println!("Stopped vekktord.");
            } else {
                println!("{}", daemon::Status::Stopped);
            }
        }
        #[cfg(windows)]
        Command::SandboxSetup => windows_sandbox::setup()?,
        Command::Provider { action } => {
            #[cfg(windows)]
            if !sandbox::windows::home()?.join("ready").is_file() {
                windows_sandbox::setup()?;
            }
            let installed = match action {
                ProviderAction::Install {
                    provider: ProviderArg::Codex,
                    version,
                }
                | ProviderAction::Update {
                    provider: ProviderArg::Codex,
                    version,
                } => {
                    let version =
                        version.ok_or_else(|| anyhow::anyhow!("codex needs --version"))?;
                    let base = std::env::var("VKTR_CODEX_RELEASES")
                        .unwrap_or_else(|_| provider::CODEX_RELEASES.to_owned());
                    provider::install_codex(&home, &version, &base)?
                }
                ProviderAction::Update {
                    provider: ProviderArg::Claude,
                    ..
                } => {
                    let claude = platform::find_in_path("claude")
                        .ok_or_else(|| anyhow::anyhow!("claude not found"))?;
                    provider::update_claude(&claude)?
                }
                ProviderAction::Install {
                    provider: ProviderArg::Claude,
                    ..
                } => {
                    let user_home = platform::user_home()
                        .ok_or_else(|| anyhow::anyhow!("the home folder is unknown"))?;
                    provider::install_claude(provider::CLAUDE_INSTALLER, &user_home)?
                }
            };
            println!("{}", serde_json::to_string(&installed)?);
        }
    }
    Ok(())
}
