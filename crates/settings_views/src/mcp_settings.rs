use gpui_kit::component::{
    WindowExt as _,
    button::Button,
    h_flex,
    input::{Input, InputState},
    label::Label,
    notification::Notification,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    prelude::FluentBuilder as _, px,
};
use protocol::{
    ChangeMcp, CommandId, McpAction, McpServer, McpState, McpStatus, McpTransport, Provider,
};
use runner_client::{
    Runner,
    commands::{ChangeMcpCmd, GetMcp, McpLoginCmd},
};

pub fn open(runner: Entity<Runner>, window: &mut Window, cx: &mut App) {
    show(runner, None, window, cx);
}
pub fn show(runner: Entity<Runner>, name: Option<String>, window: &mut Window, cx: &mut App) {
    let panel = cx.new(|cx| {
        let mut panel = Panel {
            runner,
            rows: vec![],
            editor: None,
            login: None,
        };
        panel.refresh(window, cx);
        if let Some(name) = name {
            panel.login(name, window, cx);
        }
        panel
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("MCP servers")
            .width(px(620.))
            .child(panel.clone())
    });
}

struct Panel {
    runner: Entity<Runner>,
    rows: Vec<McpStatus>,
    editor: Option<Editor>,
    login: Option<(String, Entity<InputState>)>,
}
struct Editor {
    initial: Option<McpServer>,
    name: Entity<InputState>,
    target: Entity<InputState>,
    args: Entity<InputState>,
    secrets: Entity<InputState>,
    stdio: bool,
    oauth: bool,
}

fn field(
    value: String,
    placeholder: &'static str,
    masked: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = InputState::new(window, cx)
            .placeholder(placeholder)
            .masked(masked);
        input.set_value(value, window, cx);
        input
    })
}

impl Editor {
    fn new(server: Option<McpServer>, window: &mut Window, cx: &mut App) -> Self {
        let (target, args, stdio, oauth) = match server.as_ref().map(|s| &s.transport) {
            Some(McpTransport::Http { url, oauth }) => (url.clone(), String::new(), false, *oauth),
            Some(McpTransport::Stdio { command, args }) => (
                command.clone(),
                serde_json::to_string(args).unwrap_or_default(),
                true,
                false,
            ),
            None => Default::default(),
        };
        Self {
            name: field(
                server.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
                "Server name",
                false,
                window,
                cx,
            ),
            target: field(target, "HTTPS URL or executable", false, window, cx),
            args: field(args, "Arguments as a JSON array", false, window, cx),
            secrets: field(
                String::new(),
                "Secret values as a JSON object",
                true,
                window,
                cx,
            ),
            initial: server,
            stdio,
            oauth,
        }
    }

    fn action(&self, cx: &App) -> Result<McpAction, &'static str> {
        let name = self.name.read(cx).value().trim().to_owned();
        let target = self.target.read(cx).value().trim().to_owned();
        if name.is_empty() || target.is_empty() {
            return Err("Enter a name and destination.");
        }
        let transport = if self.stdio {
            let input = self.args.read(cx).value();
            let args = if input.trim().is_empty() {
                vec![]
            } else {
                serde_json::from_str(&input)
                    .map_err(|_| "Use a JSON array of strings for arguments.")?
            };
            McpTransport::Stdio {
                command: target,
                args,
            }
        } else {
            McpTransport::Http {
                url: target,
                oauth: self.oauth,
            }
        };
        let raw = self.secrets.read(cx).value();
        let secrets = if raw.trim().is_empty() {
            None
        } else {
            Some(
                serde_json::from_str(&raw)
                    .map_err(|_| "Use a JSON object with text values for secrets.")?,
            )
        };
        let providers = self
            .initial
            .as_ref()
            .filter(|s| s.transport == transport)
            .map(|s| s.providers.clone())
            .unwrap_or_default();
        Ok(McpAction::Save {
            server: McpServer {
                name,
                transport,
                providers,
                source: self.initial.as_ref().and_then(|s| s.source),
                secret_names: vec![],
            },
            secrets,
        })
    }
}

impl Panel {
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.runner.update(cx, |r, cx| r.send(GetMcp, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(rows) => this.rows = rows,
                    Err(e) => window.push_notification(Notification::error(e.user_message()), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn change(&mut self, action: McpAction, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.runner.update(cx, |r, cx| {
            r.send(
                ChangeMcpCmd {
                    body: ChangeMcp {
                        command_id: CommandId::new(),
                        action,
                    },
                },
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(_) => {
                        this.login = None;
                        this.editor = None;
                        this.refresh(window, cx);
                    }
                    Err(e) => window.push_notification(Notification::error(e.user_message()), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn login(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let request = self
            .runner
            .update(cx, |r, cx| r.send(McpLoginCmd { name: name.clone() }, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(login) => {
                        cx.open_url(&login.authorization_url);
                        this.login = Some((
                            name,
                            field(String::new(), "Paste the callback URL", true, window, cx),
                        ));
                    }
                    Err(e) => window.push_notification(Notification::error(e.user_message()), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
fn status(state: McpState) -> &'static str {
    match state {
        McpState::Connected => "Connected",
        McpState::Disabled => "Off",
        McpState::Unchecked => "Enabled",
        McpState::Failed => "Failed",
        McpState::SignInRequired => "Sign in required",
    }
}
impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex()
            .id("mcp-panel")
            .max_h(px(480.))
            .overflow_y_scroll()
            .gap_3();
        if let Some(form) = &self.editor {
            return body
                .when(form.initial.is_none(), |col| {
                    col.child(Input::new(&form.name))
                })
                .when_some(form.initial.as_ref(), |col, s| {
                    col.child(Label::new(s.name.clone()))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("transport")
                                .label(if form.stdio {
                                    "Transport · stdio"
                                } else {
                                    "Transport · HTTP"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(f) = this.editor.as_mut() {
                                        f.stdio = !f.stdio;
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(!form.stdio, |row| {
                            row.child(
                                Button::new("oauth")
                                    .label(if form.oauth { "OAuth on" } else { "OAuth off" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(f) = this.editor.as_mut() {
                                            f.oauth = !f.oauth;
                                        }
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .child(Input::new(&form.target))
                .when(form.stdio, |col| {
                    col.child(Input::new(&form.args)).child(Label::new(
                        "Arguments are stored as plain text. Put secrets in the environment.",
                    ))
                })
                .child(Label::new(if form.stdio {
                    "Environment variables"
                } else {
                    "HTTP headers"
                }))
                .child(Input::new(&form.secrets))
                .child(Label::new(
                    "Leave blank to keep secrets for this destination. Enter {} to clear.",
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("save").label("Save").on_click(cx.listener(
                            |this, _, window, cx| {
                                if let Some(f) = &this.editor {
                                    match f.action(cx) {
                                        Ok(McpAction::Save { ref server, .. })
                                            if f.initial.is_none()
                                                && this
                                                    .rows
                                                    .iter()
                                                    .any(|r| r.server.name == server.name) =>
                                        {
                                            window.push_notification(
                                                Notification::error(
                                                    "That server name is already in use.",
                                                ),
                                                cx,
                                            )
                                        }
                                        Ok(action) => this.change(action, window, cx),
                                        Err(e) => {
                                            window.push_notification(Notification::error(e), cx)
                                        }
                                    }
                                }
                            },
                        )))
                        .child(Button::new("cancel").label("Cancel").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.editor = None;
                                cx.notify();
                            },
                        ))),
                );
        }
        body = body
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("add-server")
                            .label("Add server")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.editor = Some(Editor::new(None, window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("refresh")
                            .label("Refresh")
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    ),
            )
            .child(Label::new(
                "Review imported servers before enabling them. Re-enter arguments and credentials.",
            ));
        for row in &self.rows {
            let s = &row.server;
            let name = s.name.clone();
            let id = |action: &str| SharedString::from(format!("{action}-{name}"));
            let edit = s.clone();
            let remove = name.clone();
            let mut actions = h_flex().gap_2();
            for (provider, label, state) in [
                (Provider::Claude, "Claude", row.claude),
                (Provider::Codex, "Codex", row.codex),
            ] {
                let mut updated = s.clone();
                if updated.providers.contains(&provider) {
                    updated.providers.retain(|p| *p != provider);
                } else {
                    updated.providers.push(provider);
                }
                actions = actions.child(
                    Button::new(id(label))
                        .label(format!("{label} · {}", status(state)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.change(
                                McpAction::Save {
                                    server: updated.clone(),
                                    secrets: None,
                                },
                                window,
                                cx,
                            )
                        })),
                );
            }
            body = body.child(Label::new(name.clone())).child(
                actions
                    .child(Button::new(id("edit")).label("Edit").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.editor = Some(Editor::new(Some(edit.clone()), window, cx));
                            cx.notify();
                        },
                    )))
                    .child(
                        Button::new(id("remove"))
                            .label("Remove")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change(
                                    McpAction::Remove {
                                        name: remove.clone(),
                                    },
                                    window,
                                    cx,
                                )
                            })),
                    ),
            );
            if matches!(s.transport, McpTransport::Http { oauth: true, .. }) {
                let login = name.clone();
                let logout = name.clone();
                body = body.child(
                    h_flex()
                        .gap_2()
                        .child(Button::new(id("in")).label("Sign in").on_click(cx.listener(
                            move |this, _, window, cx| this.login(login.clone(), window, cx),
                        )))
                        .child(
                            Button::new(id("out"))
                                .label("Sign out")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.change(
                                        McpAction::SignOut {
                                            name: logout.clone(),
                                        },
                                        window,
                                        cx,
                                    )
                                })),
                        ),
                );
                if let Some((_, input)) = self.login.as_ref().filter(|(n, _)| *n == name) {
                    let input = input.clone();
                    body = body.child(Input::new(&input)).child(
                        Button::new(id("finish"))
                            .label("Finish sign-in")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change(
                                    McpAction::FinishLogin {
                                        name: name.clone(),
                                        callback_url: input.read(cx).value().trim().into(),
                                    },
                                    window,
                                    cx,
                                );
                            })),
                    );
                }
            }
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    #[gpui_kit::test]
    fn changing_a_destination_disables_both_providers(cx: &mut TestAppContext) {
        cx.update(|cx| gpui_kit::init(cx));
        let (window, _) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |_, cx| cx.new(|_| Blank)).unwrap()
        });
        cx.update_window(window, |_, window, cx| {
            let s = McpServer {
                name: "search".into(),
                providers: vec![Provider::Claude, Provider::Codex],
                transport: McpTransport::Http {
                    url: "https://example.com".into(),
                    oauth: true,
                },
                source: None,
                secret_names: vec!["X-Api-Key".into()],
            };
            let form = Editor::new(Some(s), window, cx);
            form.target.update(cx, |state, cx| {
                state.set_value("https://another.example", window, cx)
            });
            let McpAction::Save { server, secrets } = form.action(cx).unwrap() else {
                panic!()
            };
            assert!(
                server.providers.is_empty() && server.secret_names.is_empty() && secrets.is_none()
            );
        })
        .unwrap();
    }
    struct Blank;
    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui_kit::div()
        }
    }
}
