mod badge;
mod connection_banner;
mod runner_switcher;
mod runners_dialog;
mod updates;
mod workspace;

pub use workspace::{Center, Workspace};

use gpui_kit::{App, actions};
use serde::Deserialize;

actions!(shell, [Quit, OpenRunners]);
pub use thread_view::NewThread;

#[derive(Clone, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = shell, no_json)]
pub struct SwitchRunner {
    pub id: ulid::Ulid,
}

pub fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
}
