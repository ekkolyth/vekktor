pub mod mcp_settings;
mod new_thread;
pub mod project_settings;
pub mod providers_settings;
pub mod usage_format;

pub use new_thread::NewThread;

use gpui_kit::{App, actions};

actions!(settings_views, [OpenProjects, OpenProviders]);

pub fn init(_: &mut App) {}
