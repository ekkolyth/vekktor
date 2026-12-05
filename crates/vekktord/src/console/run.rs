use laravel::console::{Console, command};

/// Run the daemon: migrate, recover interrupted turns, then supervise the server and the worker.
#[command("run", long_running)]
pub async fn run(console: &mut Console) -> laravel::Result<u8> {
    let shutdown = console.trap_shutdown()?;
    let home = laravel::config().app.base_path.clone();
    let exe = std::env::current_exe()?;
    crate::daemon::run(&home, &exe, async move { shutdown.wait().await }).await
}
