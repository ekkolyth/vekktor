// A release build is a GUI app on Windows: no console window opens beside it. Debug builds keep
// the console so logs and panics stay visible.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod keymap;
mod logging;

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{
    App, AppContext as _, Bounds, Menu, MenuItem, WindowBounds, WindowOptions, px, size,
};
use runner_client::launcher::Launcher;
use runner_client::runner_list::{RunnerList, client_file_path};
use runner_client::{Connector, RunnerConfig, RunnerKind};

fn main() {
    logging::init();
    // The full Lucide catalog (the views use icons outside Kit's default bundle) plus the
    // harness logos.
    let app = gpui_kit::application().with_assets(assets::VekktorAssets);
    // macOS keeps the app running when its last window closes; clicking the dock icon
    // then reopens the workspace. GPUI calls this only when no window is visible.
    app.on_reopen(open_main_window);
    app.run(|cx: &mut App| {
        let client_file = client_file_path();
        let first_run = !client_file.exists();
        init_app(client_file, packaged_tools(), cx);
        if first_run {
            add_this_machine(cx);
        }
        // Elsewhere the app quits with its last window, as Zed does.
        #[cfg(not(target_os = "macos"))]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        open_main_window(cx);
        cx.activate(true);
    });
}

/// The `vktr` and `vekktord` shipped beside this executable, as in `Vekktor.app`. A build run
/// from `target/` has both there too. `None` when either is missing: local runners then use
/// the `vktr` on `PATH` and the daemon `vktr install` placed.
fn packaged_tools() -> Option<(PathBuf, PathBuf)> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let vktr = dir.join(format!("vktr{}", std::env::consts::EXE_SUFFIX));
    let vekktord = dir.join(format!("vekktord{}", std::env::consts::EXE_SUFFIX));
    (vktr.is_file() && vekktord.is_file()).then_some((vktr, vekktord))
}

/// A first run starts with this machine as its runner, so the app opens ready to use. Only
/// then: a user who removes every runner keeps an empty list.
fn add_this_machine(cx: &mut App) {
    RunnerList::global(cx).update(cx, |list, cx| {
        list.add(
            RunnerConfig {
                id: ulid::Ulid::new(),
                name: "This machine".into(),
                kind: RunnerKind::Local,
            },
            cx,
        );
    });
}

/// Every global the views read, in dependency order.
fn init_app(client_file: PathBuf, packaged: Option<(PathBuf, PathBuf)>, cx: &mut App) {
    gpui_kit::init(cx);
    // RunnerList's runners need the HTTP client this installs.
    runner_client::init(cx);
    RunnerList::init(
        client_file,
        Arc::new(move |config: &RunnerConfig| -> Arc<dyn Connector> {
            // the packaged paths are on this machine, so an SSH runner never gets them
            match (&config.kind, &packaged) {
                (RunnerKind::Local, Some((vktr, vekktord))) => Launcher::packaged(
                    config.clone(),
                    vktr.to_string_lossy().into_owned(),
                    vekktord.clone(),
                ),
                _ => Launcher::new(config.clone()),
            }
        }),
        cx,
    );
    shell::init(cx);
    thread_list::init(cx);
    thread_view::init(cx);
    composer::init(cx);
    settings_views::init(cx);
    keymap::load(keymap::DEFAULT, cx).expect("the bundled keymap loads");
    cx.set_menus(vec![Menu {
        name: "Vekktor".into(),
        items: vec![MenuItem::action("Quit Vekktor", shell::Quit)],
        disabled: false,
    }]);
}

fn open_main_window(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(1280.), px(840.)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(720.), px(480.))),
            ..Default::default()
        },
        cx,
        |window, cx| cx.new(|cx| shell::Workspace::new(window, cx)),
    )
    .expect("open the main window");
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn the_production_init_chain_opens_the_workspace(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            super::init_app(dir.path().join("client.json"), None, cx);
            super::open_main_window(cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1);
            assert!(
                runner_client::runner_list::RunnerList::global(cx)
                    .read(cx)
                    .runners()
                    .is_empty()
            );
        });
    }

    #[gpui_kit::test]
    fn a_first_run_adds_this_machine_as_the_active_runner(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            // a connector that never launches: the real one would start a daemon
            gpui_kit::init(cx);
            runner_client::init(cx);
            runner_client::runner_list::RunnerList::init(
                dir.path().join("client.json"),
                std::sync::Arc::new(|_| runner_client::test_support::FakeConnector::never()),
                cx,
            );
            super::add_this_machine(cx);
        });
        cx.update(|cx| {
            let list = runner_client::runner_list::RunnerList::global(cx).read(cx);
            assert_eq!(list.runners().len(), 1);
            assert!(list.active().is_some());
        });
    }
}
