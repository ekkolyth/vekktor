use crate::Workspace;
use gpui_kit::{
    Context, Window,
    component::{WindowExt as _, notification::Notification},
};
use semver::Version;
use smol::process::Command;
use std::path::Path;

const REPO: &str = "ekkolyth/vekktor";

fn asset(tag: &str, current: &str) -> Option<String> {
    let v = Version::parse(tag.strip_prefix('v')?).ok()?;
    if !v.pre.is_empty() || !v.build.is_empty() || v <= Version::parse(current).ok()? {
        return None;
    }
    let suffix = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "amd64.deb",
        ("macos", "aarch64") => "aarch64.dmg",
        ("windows", "x86_64") => "x86_64-setup.exe",
        _ => return None,
    };
    Some(format!("Vekktor-{v}-{suffix}"))
}

fn github() -> Command {
    let mut gh = std::process::Command::new("gh");
    gh.env("GH_PROMPT_DISABLED", "1")
        .env("GH_HOST", "github.com");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        gh.creation_flags(0x08000000);
    }
    gh.into()
}

async fn latest() -> Option<String> {
    let response = github()
        .args([
            "release", "view", "--repo", REPO, "--json", "tagName", "--jq", ".tagName",
        ])
        .output()
        .await
        .ok()?;
    if !response.status.success() {
        return None;
    }
    let tag = String::from_utf8(response.stdout).ok()?.trim().to_owned();
    asset(&tag, env!("CARGO_PKG_VERSION"))?;
    Some(tag)
}

async fn install(tag: &str) -> Result<(), String> {
    let file = asset(tag, env!("CARGO_PKG_VERSION")).ok_or("Unsupported release")?;
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = dir.path().join(&file);
    let downloaded = github()
        .args([
            "release",
            "download",
            tag,
            "--repo",
            REPO,
            "--pattern",
            &file,
            "--dir",
        ])
        .arg(dir.path())
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !downloaded.status.success() {
        return Err("Could not download the desktop update.".into());
    }
    let verified = github()
        .args(["attestation", "verify"])
        .arg(&path)
        .args([
            "--repo",
            REPO,
            "--signer-workflow",
            "ekkolyth/vekktor/.github/workflows/release.yml",
            "--source-ref",
            "refs/heads/main",
        ])
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !verified.status.success() {
        return Err("The update could not be verified. Installation stopped.".into());
    }
    launch(&path).await?;
    Ok(())
}

async fn launch(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let status = Command::new("/usr/bin/pkexec")
        .args(["/usr/bin/dpkg", "--install"])
        .arg(path)
        .status()
        .await;
    #[cfg(target_os = "macos")]
    let status = Command::new("/usr/bin/hdiutil")
        .arg("attach")
        .arg(path)
        .status()
        .await;
    #[cfg(windows)]
    let status = Command::new(path).status().await;
    if !status.map_err(|e| e.to_string())?.success() {
        return Err("The installer did not complete.".into());
    }
    Ok(())
}

pub(super) fn check(window: &mut Window, cx: &mut Context<Workspace>) {
    let tag = cx.background_executor().spawn(latest());
    window
        .spawn(cx, async move |cx| {
            let Some(tag) = tag.await else { return };
            cx.update(|window, cx| {
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let version = tag.clone();
                    alert
                        .title(format!("Update Vekktor to {tag}?"))
                        .description(
                            "Download and verify the installer. Save your work before continuing.",
                        )
                        .ok_text("Update")
                        .show_cancel(true)
                        .on_ok(move |_, w, cx| {
                            let tag = version.clone();
                            let job = cx
                                .background_executor()
                                .spawn(async move { install(&tag).await });
                            w.spawn(cx, async move |cx| {
                                let result = job.await;
                                cx.update(|w, cx| {
                                    let notice = match result {
                                        Err(e) => Notification::error(e),
                                        Ok(()) if cfg!(target_os = "macos") => {
                                            Notification::success(
                                                "Drag Vekktor into Applications, then reopen it.",
                                            )
                                        }
                                        Ok(()) => Notification::success(
                                            "Restart Vekktor to use the update.",
                                        ),
                                    };
                                    w.push_notification(notice, cx);
                                })
                                .ok();
                            })
                            .detach();
                            true
                        })
                });
            })
            .ok();
        })
        .detach();
}

#[test]
fn only_new_stable_release_tags_become_installer_names() {
    for tag in [
        "v0.1.1",
        "v0.1.2",
        "v1.0.0-rc.1",
        "v2.0.0+meta",
        "v1.2.3/../../other",
    ] {
        assert!(asset(tag, "0.1.2").is_none())
    }
    assert!(
        asset("v0.1.10", "0.1.2")
            .unwrap()
            .starts_with("Vekktor-0.1.10-")
    );
}
