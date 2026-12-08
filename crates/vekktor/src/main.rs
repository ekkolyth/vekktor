// A release build is a GUI app on Windows: no console window opens beside it. Debug builds keep
// the console so logs and panics stay visible.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod keymap;

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{
    App, AppContext as _, Bounds, Menu, MenuItem, WindowBounds, WindowOptions, px, size,
};
use runner_client::launcher::Launcher;
use runner_client::runner_list::{RunnerList, client_file_path};
use runner_client::{Connector, RunnerConfig};

fn main() {
    // The full Lucide catalog: the views use icons outside Kit's default bundle.
    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    // macOS keeps the app running when its last window closes; clicking the dock icon
    // then reopens the workspace. GPUI calls this only when no window is visible.
    app.on_reopen(open_main_window);
    app.run(|cx: &mut App| {
        init_app(client_file_path(), cx);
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

/// Every global the views read, in dependency order.
fn init_app(client_file: PathBuf, cx: &mut App) {
    gpui_kit::init(cx);
    // RunnerList's runners need the HTTP client this installs.
    runner_client::init(cx);
    RunnerList::init(
        client_file,
        Arc::new(|config: &RunnerConfig| -> Arc<dyn Connector> { Launcher::new(config.clone()) }),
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
            super::init_app(dir.path().join("client.json"), cx);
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
}
