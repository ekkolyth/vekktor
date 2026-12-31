use std::{path::PathBuf, process::ExitCode};
use vktr::process::{self, Command};

fn helper() -> anyhow::Result<PathBuf> {
    let path = std::env::current_exe()?
        .with_file_name("windows-sandbox")
        .join("bin/codex.exe");
    anyhow::ensure!(
        path.is_file(),
        "The Windows sandbox is missing. Reinstall the Windows bundle."
    );
    Ok(path)
}

pub fn setup() -> anyhow::Result<()> {
    let home = sandbox::windows::home()?;
    process::private_dir(&home)?;
    let powershell = PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("Missing SystemRoot"))?,
    )
    .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let status=process::status(Command::new(powershell)
        .current_dir(&home)
        .env("VKTR_SETUP_EXE",helper()?)
        .env("VKTR_SETUP_HOME",&home)
        .args(["-NoProfile","-NonInteractive","-Command",r#"
$ErrorActionPreference = 'Stop'
$arguments = 'sandbox setup --elevated --user "' + $env:USERNAME + '" --codex-home "' + $env:VKTR_SETUP_HOME + '"'
$child = Start-Process -FilePath $env:VKTR_SETUP_EXE -ArgumentList $arguments -Verb RunAs -Wait -PassThru
exit $child.ExitCode
"#]))?;
    anyhow::ensure!(
        status.success() && home.join("config.toml").is_file(),
        "Windows sandbox setup failed. Run vktr sandbox-setup to retry."
    );
    std::fs::write(home.join("ready"), "0.172.0")?;
    Ok(())
}

pub fn run() -> anyhow::Result<ExitCode> {
    let home = sandbox::windows::home()?;
    anyhow::ensure!(
        home.join("ready").is_file(),
        "Run vktr sandbox-setup first."
    );
    let mut command = Command::new(helper()?);
    // The sandbox host and the actual provider must never share a config directory.
    if let Some(path) = std::env::var_os("CODEX_HOME") {
        command.arg("-c").arg(format!(
            "shell_environment_policy.set.CODEX_HOME={}",
            serde_json::Value::from(path.to_string_lossy().as_ref())
        ));
    } else {
        command.args(["-c", "shell_environment_policy.exclude=[\"CODEX_HOME\"]"]);
    }
    let status = process::status(
        command
            .env("CODEX_HOME", &home)
            .args(std::env::args_os().skip(2)),
    )?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(
            status
                .code()
                .and_then(|n| u8::try_from(n).ok())
                .unwrap_or(1),
        )
    })
}
