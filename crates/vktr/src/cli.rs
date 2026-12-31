use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(name = "vktr", version)]
pub struct Cli {
    /// The data folder; wins over `VKTR_HOME`.
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Provision local Windows sandbox accounts and firewall rules.
    #[cfg(windows)]
    SandboxSetup,
    Install,
    Update {
        /// Swaps in the staged daemon; run by the new `vktr` that `update` just placed.
        #[arg(long, hide = true)]
        apply: bool,
    },
    Launch {
        #[arg(long)]
        json: bool,
    },
    Pair {
        #[arg(long)]
        json: bool,
    },
    Status,
    Stop,
    /// Run by the daemon's provider update task.
    #[command(hide = true)]
    Provider {
        #[command(subcommand)]
        action: ProviderAction,
    },
}

#[derive(Subcommand)]
pub enum ProviderAction {
    Install {
        provider: ProviderArg,
        #[arg(long)]
        version: Option<String>,
    },
    Update {
        provider: ProviderArg,
        #[arg(long)]
        version: Option<String>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ProviderArg {
    Claude,
    Codex,
}
