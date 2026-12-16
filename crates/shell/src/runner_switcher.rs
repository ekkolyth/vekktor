use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::{App, Entity, FocusHandle, IntoElement, prelude::FluentBuilder as _};
use runner_client::Runner;
use runner_client::runner_list::RunnerList;
use settings_views::OpenProjects;

use crate::{OpenRunners, SwitchRunner};

/// Menu actions go to `workspace` so its handlers run even while the menu holds focus.
/// `icon_only` drops the visible name for the collapsed sidebar rail; the name stays the accessible label.
pub fn render(
    active: &Entity<Runner>,
    workspace: FocusHandle,
    icon_only: bool,
    cx: &App,
) -> impl IntoElement {
    let active_id = active.read(cx).config().id;
    let name = active.read(cx).config().name.clone();
    Button::new("runner-switcher")
        .ghost()
        .icon(IconName::Server)
        .accessibility_label(name.clone())
        .when(!icon_only, |button| button.label(name))
        .dropdown_caret(true)
        .dropdown_menu(move |mut menu, _, cx| {
            for runner in RunnerList::global(cx).read(cx).runners() {
                let config = runner.read(cx).config();
                menu = menu.menu_with_check(
                    config.name.clone(),
                    config.id == active_id,
                    Box::new(SwitchRunner { id: config.id }),
                );
            }
            menu.separator()
                .menu("Projects…", Box::new(OpenProjects))
                .menu("Runners…", Box::new(OpenRunners))
                .action_context(workspace.clone())
        })
}
