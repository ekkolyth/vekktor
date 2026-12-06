use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::{App, KeyBinding, KeyBindingContextPredicate};
use serde::Deserialize;

pub const MACOS: &str = include_str!("../../../assets/keymaps/default-macos.json");
pub const LINUX: &str = include_str!("../../../assets/keymaps/default-linux.json");
pub const DEFAULT: &str = if cfg!(target_os = "macos") {
    MACOS
} else {
    LINUX
};

/// Zed's keymap file shape: sections of bindings, each optionally scoped to a context.
#[derive(Deserialize)]
struct Section {
    context: Option<String>,
    bindings: BTreeMap<String, String>,
}

pub fn load(json: &str, cx: &mut App) -> anyhow::Result<()> {
    let sections: Vec<Section> = serde_json::from_str(json)?;
    let mut bindings = Vec::new();
    for section in sections {
        let predicate = section
            .context
            .as_deref()
            .map(KeyBindingContextPredicate::parse)
            .transpose()?
            .map(Rc::new);
        for (keystrokes, action) in section.bindings {
            let action = cx.build_action(&action, None)?;
            bindings.push(KeyBinding::load(
                &keystrokes,
                action,
                predicate.clone(),
                false,
                None,
                cx,
            )?);
        }
    }
    cx.bind_keys(bindings);
    Ok(())
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Keystroke, TestAppContext};

    #[gpui_kit::test]
    fn both_default_keymaps_load_and_bind_their_actions(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            shell::init(cx);
            for (json, new_thread, quit) in [
                (super::MACOS, "cmd-n", "cmd-q"),
                (super::LINUX, "ctrl-n", "ctrl-q"),
            ] {
                super::load(json, cx).unwrap();
                for (keystroke, action) in [(new_thread, "shell::NewThread"), (quit, "shell::Quit")]
                {
                    let bindings =
                        cx.all_bindings_for_input(&[Keystroke::parse(keystroke).unwrap()]);
                    assert!(
                        bindings
                            .iter()
                            .any(|binding| binding.action().name() == action),
                        "{keystroke} binds {action}"
                    );
                }
            }
        });
    }
}
