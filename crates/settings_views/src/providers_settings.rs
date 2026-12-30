use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use composer::models::PROVIDER_NAMES;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::form::Field;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, Window, prelude::FluentBuilder as _, px,
};
use protocol::{
    Provider, ProviderStatus, ProviderTask, ProviderTaskId, ProviderTaskKind, ProviderTaskStatus,
    ProviderUsage,
};
use runner_client::commands::{
    CancelProviderTask, ProviderKey, RefreshUsage, RespondProviderTaskCmd, SignOut, StartSignIn,
    StartUpdate,
};
use runner_client::{Runner, send};

use crate::usage_format::{format_resets_in, from_now, remaining_percent, usage_notice};

/// Longer than the daemon's 20 s probe timeout. A read that settles to the same row as
/// before can't be told apart from no read, so "Checking usage…" gives up after this.
const USAGE_WAIT: Duration = Duration::from_secs(30);

pub fn open(runner: Entity<Runner>, window: &mut Window, cx: &mut App) {
    let body = cx.new(|cx| ProvidersSettings::new(runner, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Providers")
            .width(px(560.))
            .child(body.clone())
    });
}

struct ProvidersSettings {
    runner: Entity<Runner>,
    /// Providers whose usage was requested, with the usage they showed then; a different
    /// usage row means the read landed.
    checking: HashMap<Provider, Option<ProviderUsage>>,
    /// The paste field of each waiting sign-in, dropped when the task stops waiting.
    key_inputs: HashMap<Provider, Entity<InputState>>,
    responses: HashMap<ProviderTaskId, Response>,
    /// Sign-ins whose response is in flight; a second submit would be refused as gone.
    responding: HashSet<ProviderTaskId>,
    _usage_wait: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

struct Response {
    provider: Provider,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl ProvidersSettings {
    fn new(
        runner: Entity<Runner>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ProvidersSettings {
        let store = runner.read(cx).store();
        let mut checking = HashMap::new();
        for (provider, _) in PROVIDER_NAMES {
            let Some(status) = store.read(cx).provider(provider) else {
                continue;
            };
            if !status.signed_in {
                continue;
            }
            checking.insert(provider, status.usage.clone());
            let request = runner.update(cx, |runner, cx| {
                runner.send(RefreshUsage::new(provider), cx)
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Err(error) = request.await {
                    this.update_in(cx, |this, window, cx| {
                        this.checking.remove(&provider);
                        window.push_notification(Notification::error(error.user_message()), cx);
                        cx.notify();
                    })
                    .ok();
                }
            })
            .detach();
        }
        let usage_wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(USAGE_WAIT).await;
            this.update(cx, |this, cx| {
                this.checking.clear();
                cx.notify();
            })
            .ok();
        });
        let subscriptions = vec![cx.observe(&store, |this, store, cx| {
            let store = store.read(cx);
            this.checking.retain(|provider, requested| {
                store.provider(*provider).map(|status| &status.usage) == Some(requested)
            });
            this.responses.retain(|task_id, response| {
                store
                    .latest_provider_task(response.provider)
                    .is_some_and(|task| {
                        task.id == *task_id && task.status == ProviderTaskStatus::Waiting
                    })
            });
            cx.notify();
        })];
        ProvidersSettings {
            runner,
            checking,
            key_inputs: HashMap::new(),
            responses: HashMap::new(),
            responding: HashSet::new(),
            _usage_wait: Some(usage_wait),
            _subscriptions: subscriptions,
        }
    }

    fn response_input(
        &mut self,
        task: &ProviderTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(response) = self.responses.get(&task.id) {
            return response.input.clone();
        }
        let placeholder = match task.provider {
            Provider::Codex => "Paste the callback URL",
            Provider::Claude => "Paste the sign-in code",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.responses.insert(
            task.id,
            Response {
                provider: task.provider,
                input: input.clone(),
                _subscription: subscription,
            },
        );
        input
    }

    fn submit(&mut self, task_id: ProviderTaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self
            .responses
            .get(&task_id)
            .map(|response| response.input.clone())
        else {
            return;
        };
        let response = input.read(cx).value().trim().to_string();
        if response.is_empty() || !self.responding.insert(task_id) {
            return;
        }
        cx.notify();
        let request = self.runner.update(cx, |runner, cx| {
            runner.send(RespondProviderTaskCmd::new(task_id, response), cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.responding.remove(&task_id);
                match result {
                    Ok(_) => input.update(cx, |input, cx| input.set_value("", window, cx)),
                    Err(error) => {
                        window.push_notification(Notification::error(error.user_message()), cx)
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_provider(
        &mut self,
        provider: Provider,
        name: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let store = self.runner.read(cx).store();
        let status = store.read(cx).provider(provider).cloned();
        let task = store.read(cx).latest_provider_task(provider).cloned();
        let open_task = task.as_ref().filter(|task| {
            matches!(
                task.status,
                ProviderTaskStatus::Pending
                    | ProviderTaskStatus::Running
                    | ProviderTaskStatus::Waiting
            )
        });
        let muted = cx.theme().muted_foreground;
        let slug = provider.as_str();

        let sign_in = match &status {
            None => "Checking status".to_string(),
            Some(status) if status.signed_in => match &status.account {
                Some(account) => format!("Signed in · {account}"),
                None => "Signed in".to_string(),
            },
            Some(_) => "Signed out".to_string(),
        };
        let signed_in = status.as_ref().is_some_and(|status| status.signed_in);
        let missing = status.as_ref().is_some_and(|s| s.version.is_none());
        let can_update = missing || status.as_ref().is_some_and(can_update);
        if signed_in || missing {
            self.key_inputs.remove(&provider);
        }
        let busy = open_task.is_some();

        let runner = self.runner.clone();
        let buttons = h_flex()
            .gap_2()
            .when(status.is_some() && !missing && !signed_in, |row| {
                let runner = runner.clone();
                row.child(
                    Button::new(SharedString::from(format!("provider-sign-in-{slug}")))
                        .small()
                        .label("Sign in")
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            send(&runner, StartSignIn::new(provider), window, cx)
                        }),
                )
            })
            .when(signed_in, |row| {
                let runner = runner.clone();
                row.child(
                    Button::new(SharedString::from(format!("provider-sign-out-{slug}")))
                        .small()
                        .label("Sign out")
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            send(&runner, SignOut::new(provider), window, cx)
                        }),
                )
            })
            .when(status.is_some() && !signed_in && !missing && !busy, |row| {
                row.child(
                    Button::new(SharedString::from(format!("provider-key-{slug}")))
                        .small()
                        .label("API key")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.key_inputs.remove(&provider).is_none() {
                                this.key_inputs.insert(
                                    provider,
                                    cx.new(|cx| {
                                        InputState::new(window, cx)
                                            .masked(true)
                                            .placeholder("Paste API key")
                                    }),
                                );
                            }
                            cx.notify();
                        })),
                )
            })
            .when(can_update, |row| {
                let runner = runner.clone();
                row.child(
                    Button::new(SharedString::from(format!("provider-update-{slug}")))
                        .small()
                        .label(if missing { "Install" } else { "Update" })
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            send(&runner, StartUpdate::new(provider), window, cx)
                        }),
                )
            });

        v_flex()
            .gap_2()
            .child(Label::new(name).font_medium())
            .child(Label::new(if missing {
                "Not installed".to_string()
            } else {
                sign_in
            }))
            .when_some(status.as_ref().and_then(minimum_warning), |column, text| {
                column.child(Label::new(text).text_color(muted))
            })
            .when_some(status.as_ref().and_then(versions), |column, versions| {
                column.child(Label::new(versions).text_color(muted))
            })
            // Alert paints its message as a plain string, which UI tests can't read, so it is
            // also recorded for them; outside tests `test_text` changes nothing
            .when_some(status.as_ref().and_then(advisory), |column, advisory| {
                column.child(Alert::warning("codex-advisory", advisory.clone()).test_text(advisory))
            })
            .when(signed_in, |column| {
                let usage = status.as_ref().and_then(|status| status.usage.clone());
                column.child(self.render_usage(provider, usage, cx))
            })
            .child(buttons)
            .when_some(
                self.key_inputs.get(&provider).cloned().filter(|_| !busy),
                |column, input| {
                    column
                        .child(
                            Input::new(&input)
                                .id(SharedString::from(format!("provider-key-input-{slug}"))),
                        )
                        .child(
                            Button::new(SharedString::from(format!("provider-save-key-{slug}")))
                                .small()
                                .label("Save key")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let api_key = input.read(cx).value().trim().to_string();
                                    if api_key.is_empty() {
                                        return;
                                    }
                                    input.update(cx, |state, cx| state.set_value("", window, cx));
                                    this.key_inputs.remove(&provider);
                                    send(
                                        &this.runner,
                                        ProviderKey {
                                            provider,
                                            body: protocol::ProviderApiKey {
                                                command_id: protocol::CommandId::new(),
                                                api_key,
                                            },
                                        },
                                        window,
                                        cx,
                                    );
                                    cx.notify();
                                })),
                        )
                },
            )
            .when_some(open_task.cloned(), |column, task| {
                column.child(self.render_open_task(&task, window, cx))
            })
            .when_some(
                task.filter(|task| task.status == ProviderTaskStatus::Failed)
                    .and_then(|task| task.error),
                |column, error| {
                    column.child(
                        Alert::error(
                            SharedString::from(format!("provider-error-{slug}")),
                            error.clone(),
                        )
                        .test_text(error),
                    )
                },
            )
            .into_any_element()
    }

    fn render_usage(
        &self,
        provider: Provider,
        usage: Option<ProviderUsage>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let checking = self.checking.contains_key(&provider);
        let muted = cx.theme().muted_foreground;
        let Some(usage) = usage else {
            return v_flex()
                .when(checking, |column| {
                    column.child(Label::new("Checking usage…").text_color(muted))
                })
                .into_any_element();
        };
        let now = protocol::Timestamp::now();
        let windows = usage.windows.iter().map(|window| {
            let remaining = remaining_percent(window.used_percent);
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Label::new(window.label.clone())
                                .text_color(muted)
                                .flex_1()
                                .min_w_0(),
                        )
                        .child(Label::new(format!("{remaining}% left"))),
                )
                .child(
                    Progress::new(SharedString::from(format!(
                        "usage-{}-{}",
                        provider.as_str(),
                        window.id
                    )))
                    .value(remaining as f32)
                    .accessibility_label(format!("{}: {remaining}% left", window.label)),
                )
                .when_some(format_resets_in(window.resets_at, now), |column, resets| {
                    column.child(Label::new(resets).text_color(muted))
                })
        });
        let status = if checking {
            "Checking usage…".to_string()
        } else {
            format!("Updated {}", from_now(usage.checked_at, now))
        };
        v_flex()
            .gap_2()
            .children(windows)
            .when_some(usage_notice(&usage), |column, notice| {
                column.child(Label::new(notice).text_color(muted))
            })
            .child(Label::new(status).text_color(muted))
            .into_any_element()
    }

    fn render_open_task(
        &mut self,
        task: &ProviderTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let task_id = task.id;
        let runner = self.runner.clone();
        let cancel = Button::new(SharedString::from(format!("provider-cancel-{}", task_id.0)))
            .small()
            .label("Cancel")
            .on_click(move |_, window, cx| {
                send(&runner, CancelProviderTask::new(task_id), window, cx)
            });
        let working = match task.kind {
            ProviderTaskKind::SignIn => "Signing in…",
            ProviderTaskKind::Update => "Updating…",
        };
        // a waiting task is on the user, so it shows no progress
        let progress = matches!(
            task.status,
            ProviderTaskStatus::Pending | ProviderTaskStatus::Running
        )
        .then(|| {
            h_flex()
                .gap_2()
                .items_center()
                .child(Spinner::new())
                .child(Label::new(working).text_color(cx.theme().muted_foreground))
        });
        let waiting_sign_in =
            task.kind == ProviderTaskKind::SignIn && task.status == ProviderTaskStatus::Waiting;
        if !waiting_sign_in {
            return v_flex()
                .gap_2()
                .children(progress)
                .child(h_flex().child(cancel))
                .into_any_element();
        }

        let store = self.runner.read(cx).store();
        let active = PROVIDER_NAMES
            .iter()
            .filter_map(|(provider, _)| store.read(cx).latest_provider_task(*provider))
            .find(|t| t.status == ProviderTaskStatus::Waiting);
        if active.is_some_and(|t| t.id != task_id) {
            return h_flex()
                .child(Label::new(working))
                .child(cancel)
                .into_any_element();
        }
        let input = self.response_input(task, window, cx);
        let empty = input.read(cx).value().trim().is_empty();
        let responding = self.responding.contains(&task_id);
        let codex = task.provider == Provider::Codex;
        let link = task
            .url
            .clone()
            .filter(|url| url.starts_with("https://"))
            .map(|url| {
                Button::new(SharedString::from(format!("provider-link-{}", task_id.0)))
                    .link()
                    .label("Open sign-in link")
                    .on_click(move |_, _, cx| cx.open_url(&url))
            });
        let field = Field::new()
            .label_fn(move |_, _| Label::new(if codex { "Callback URL" } else { "Sign-in code" }))
            .when(codex, |field| {
                field.description_fn(|_, _| {
                    Label::new(
                        "When the Codex callback page fails to load, copy the URL from the address bar.",
                    )
                })
            })
            .child(
                Input::new(&input)
                    .id(SharedString::from(format!(
                        "provider-response-{}",
                        task_id.0
                    )))
                    .disabled(responding),
            );
        v_flex()
            .gap_2()
            .children(progress)
            .children(link.map(|link| h_flex().child(link)))
            .child(field)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("provider-submit-{}", task_id.0)))
                            .primary()
                            .small()
                            .label("Submit")
                            .disabled(empty || responding)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.submit(task_id, window, cx)
                            })),
                    )
                    .child(cancel),
            )
            .into_any_element()
    }
}

/// `Installed {version} · Latest {latest}`, each part only when known.
fn versions(status: &ProviderStatus) -> Option<String> {
    let installed = status
        .version
        .as_ref()
        .map(|version| format!("Installed {version}"));
    let latest = status
        .latest_version
        .as_ref()
        .filter(|latest| Some(*latest) != status.version.as_ref())
        .map(|latest| format!("Latest {latest}"));
    match (installed, latest) {
        (Some(installed), Some(latest)) => Some(format!("{installed} · {latest}")),
        (one, other) => one.or(other),
    }
}

/// Codex's app-server protocol is generated from one release; another one may not parse.
fn advisory(status: &ProviderStatus) -> Option<String> {
    let (Some(version), Some(pinned)) = (&status.version, &status.pinned_version) else {
        return None;
    };
    (version != pinned).then(|| {
        format!(
            "This Codex ({version}) differs from the version Vekktor was built against ({pinned}). Replies may fail to parse until you update."
        )
    })
}

fn minimum_warning(status: &ProviderStatus) -> Option<String> {
    let min = match status.provider {
        Provider::Claude => "2.1.332",
        Provider::Codex => status.pinned_version.as_deref().unwrap_or("0.172.0"),
    };
    (compare_versions(status.version.as_deref()?, min) == Ordering::Less)
        .then(|| format!("Minimum tested version {min}. Some features may be unavailable."))
}

fn can_update(status: &ProviderStatus) -> bool {
    let Some(version) = &status.version else {
        return false;
    };
    minimum_warning(status).is_some()
        || [&status.latest_version, &status.pinned_version]
            .into_iter()
            .flatten()
            .any(|target| compare_versions(target, version) == Ordering::Greater)
}

/// Dotted versions with numeric parts compared as numbers, as EkkoOS's numeric collator does.
fn compare_versions(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    _ => x.cmp(y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

impl Render for ProvidersSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections = Vec::new();
        for (ix, (provider, name)) in PROVIDER_NAMES.into_iter().enumerate() {
            if ix > 0 {
                sections.push(Separator::horizontal().into_any_element());
            }
            sections.push(self.render_provider(provider, name, window, cx));
        }
        let runner = self.runner.clone();
        v_flex().gap_4().children(sections).child(
            Button::new("manage-mcp")
                .label("MCP servers")
                .on_click(move |_, window, cx| {
                    crate::mcp_settings::open(runner.clone(), window, cx)
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::test_support::texts;
    use gpui_kit::component::theme::{Theme, ThemeMode};
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AnyWindowHandle, TestAppContext, div};
    use protocol::{ProviderTask, ProviderTaskId, ProviderTaskKind, ProviderTaskStatus};
    use runner_client::test_support::{
        FakeConnector, FakeDaemon, connect, sample_value, sse_change,
    };
    use serde_json::json;
    use std::sync::Arc;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct Fixture {
        daemon: Arc<FakeDaemon>,
        window: AnyWindowHandle,
        stream: futures::channel::mpsc::UnboundedSender<String>,
    }

    fn snapshot(codex_pinned: &str) -> serde_json::Value {
        let mut snapshot = sample_value("snapshot.json");
        let resets_at = protocol::Timestamp::now() + jiff::SignedDuration::from_secs(2 * 3600 + 60);
        let claude = &mut snapshot["providers"][0];
        claude["signed_in"] = true.into();
        claude["account"] = "ekko@example.com".into();
        claude["version"] = "2.1.0".into();
        claude["latest_version"] = "2.2.0".into();
        claude["usage"] = json!({
            "checked_at": protocol::Timestamp::now(),
            "windows": [{
                "id": "five_hour",
                "kind": "session",
                "label": "Session",
                "used_percent": 19.0,
                "resets_at": resets_at,
                "window_duration_mins": 300,
            }],
            "unavailable": null,
        });
        let codex = &mut snapshot["providers"][1];
        codex["signed_in"] = false.into();
        codex["version"] = "0.99.0".into();
        codex["pinned_version"] = codex_pinned.into();
        snapshot["provider_tasks"] = json!([]);
        let _: protocol::Snapshot = serde_json::from_value(snapshot.clone()).unwrap();
        snapshot
    }

    fn open_with(cx: &mut TestAppContext, snapshot: serde_json::Value) -> Fixture {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
        });
        let daemon = FakeDaemon::paired_with(snapshot);
        for key in [
            "POST /api/providers/claude/usage",
            "POST /api/providers/claude/sign-out",
            "POST /api/providers/claude/update",
            "POST /api/providers/codex/update",
            "POST /api/providers/codex/sign-in",
        ] {
            daemon.respond(key, 204, serde_json::Value::Null);
        }
        let stream = daemon.open_stream();
        let runner = connect(
            &daemon,
            FakeConnector::with(vec![Ok(4000)], vec!["p".into()]),
            cx,
        );
        let (window, _) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |_, cx| cx.new(|_| Blank)).unwrap()
        });
        cx.update_window(window, |_, window, cx| open(runner, window, cx))
            .unwrap();
        cx.run_until_parked();
        Fixture {
            daemon,
            window,
            stream,
        }
    }

    /// Text components' painted text plus accessible labels (buttons, the dialog title).
    fn painted(window: &Window) -> Vec<String> {
        texts(window)
            .iter()
            .map(|t| t.text().to_string())
            .chain(
                window
                    .elements()
                    .iter()
                    .filter_map(|element| element.label().map(str::to_string)),
            )
            .collect()
    }

    fn shown(fixture: &Fixture, cx: &mut TestAppContext) -> Vec<String> {
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            painted(window)
        })
        .unwrap()
    }

    fn sent(fixture: &Fixture, key: &str) -> Option<Vec<u8>> {
        fixture
            .daemon
            .requests()
            .into_iter()
            .find(|r| r.0 == key)
            .map(|r| r.2)
    }

    fn task(
        provider: protocol::Provider,
        status: ProviderTaskStatus,
        error: Option<&str>,
    ) -> ProviderTask {
        ProviderTask {
            id: ProviderTaskId(ulid::Ulid::new()),
            provider,
            kind: ProviderTaskKind::SignIn,
            status,
            url: Some("https://auth.openai.com/oauth/authorize?client_id=app".into()),
            error: error.map(str::to_string),
            created_at: protocol::Timestamp::now(),
            started_at: None,
            completed_at: None,
        }
    }

    fn push(fixture: &Fixture, sequence: i64, task: &ProviderTask, cx: &mut TestAppContext) {
        let row = protocol::Entity::ProviderTask(task.clone());
        let change = protocol::Change {
            sequence,
            op: protocol::ChangeOp::Upsert,
            entity: row.kind(),
            entity_id: row.id(),
            row: Some(row),
            occurred_at: protocol::Timestamp::now(),
        };
        fixture.stream.unbounded_send(sse_change(&change)).unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn timeout_paints_the_last_update(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.100.0"));
        assert!(shown(&fixture, cx).iter().any(|s| s == "Checking usage…"));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(31));
        cx.run_until_parked();
        let labels = shown(&fixture, cx);
        assert!(!labels.iter().any(|s| s == "Checking usage…"));
        assert!(labels.iter().any(|s| s.starts_with("Updated ")));
    }

    #[gpui_kit::test]
    fn only_one_sign_in_offers_submit(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.100.0"));
        let a = task(
            protocol::Provider::Claude,
            ProviderTaskStatus::Waiting,
            None,
        );
        let b = task(protocol::Provider::Codex, ProviderTaskStatus::Waiting, None);
        push(&fixture, 43, &a, cx);
        push(&fixture, 44, &b, cx);
        cx.update_window(fixture.window, |_, w, _| {
            let count = [a.id, b.id]
                .iter()
                .filter(|id| {
                    w.try_find(SharedString::from(format!("provider-submit-{}", id.0)))
                        .is_some()
                })
                .count();
            assert_eq!(count, 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn opening_probes_signed_in_usage_and_shows_each_provider(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.100.0"));
        assert!(sent(&fixture, "POST /api/providers/claude/usage").is_some());
        assert!(
            sent(&fixture, "POST /api/providers/codex/usage").is_none(),
            "only signed-in providers are probed"
        );
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            cx.update(|cx| Theme::change(mode, None, cx));
            let text = shown(&fixture, cx);
            for expected in [
                "Providers",
                "Signed in · ekko@example.com",
                "Installed 2.1.0 · Latest 2.2.0",
                "81% left",
                "Checking usage…",
                "Signed out",
                "This Codex (0.99.0) differs from the version Vekktor was built against (0.100.0). Replies may fail to parse until you update.",
            ] {
                assert!(
                    text.iter().any(|t| t == expected),
                    "{expected:?} in {text:?}"
                );
            }
            assert!(
                text.iter().any(|t| t.starts_with("resets in 2h")),
                "{text:?}"
            );
        }
        cx.update_window(fixture.window, |_, window, cx| {
            window.click("provider-update-claude", cx);
            window.click("provider-sign-in-codex", cx);
            window.click("provider-update-codex", cx);
            assert!(window.try_find("provider-sign-in-claude").is_none());
        })
        .unwrap();
        cx.run_until_parked();
        for key in [
            "POST /api/providers/claude/update",
            "POST /api/providers/codex/sign-in",
            "POST /api/providers/codex/update",
        ] {
            let body = sent(&fixture, key).unwrap_or_else(|| panic!("{key} sent"));
            let _: protocol::CommandOnly = serde_json::from_slice(&body).unwrap();
        }
    }

    #[gpui_kit::test]
    fn install_and_sign_out(cx: &mut TestAppContext) {
        let mut snapshot = snapshot("0.100.0");
        snapshot["providers"][1]["version"] = json!(null);
        let fixture = open_with(cx, snapshot);
        let text = shown(&fixture, cx);
        assert!(
            text.iter()
                .any(|t| t.starts_with("Minimum tested version 2.1.332"))
        );
        assert!(text.iter().any(|t| t == "Not installed"));
        cx.update_window(fixture.window, |_, window, cx| {
            assert!(window.try_find("provider-key-codex").is_none());
            window.click("provider-update-codex", cx);
            window.click("provider-sign-out-claude", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(sent(&fixture, "POST /api/providers/codex/update").is_some());
        assert!(sent(&fixture, "POST /api/providers/claude/sign-out").is_some());
    }

    #[gpui_kit::test]
    fn a_matching_codex_build_has_no_advisory(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.99.0"));
        let text = shown(&fixture, cx);
        assert!(!text.iter().any(|t| t.starts_with("This Codex")));
        cx.update_window(fixture.window, |_, window, _| {
            assert!(window.try_find("provider-update-codex").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_waiting_sign_in_takes_a_pasted_response_or_a_cancel(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.100.0"));
        let codex = task(protocol::Provider::Codex, ProviderTaskStatus::Waiting, None);
        let respond = format!("POST /api/provider-tasks/{}/respond", codex.id.0);
        let cancel = format!("POST /api/provider-tasks/{}/cancel", codex.id.0);
        fixture
            .daemon
            .respond(&respond, 204, serde_json::Value::Null);
        fixture
            .daemon
            .respond(&cancel, 204, serde_json::Value::Null);
        push(&fixture, 43, &codex, cx);
        let text = shown(&fixture, cx);
        assert!(
            !text.iter().any(|t| t == "Signing in…"),
            "a waiting sign-in is on the user: {text:?}"
        );
        for expected in [
            "Open sign-in link",
            "Callback URL",
            "When the Codex callback page fails to load, copy the URL from the address bar.",
        ] {
            assert!(
                text.iter().any(|t| t == expected),
                "{expected:?} in {text:?}"
            );
        }
        let input = format!("provider-response-{}", codex.id.0);
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(
                window.find(input.clone()).placeholder(),
                Some("Paste the callback URL")
            );
            window.click(input.clone(), cx);
            window.input("http://localhost:1455/auth/callback?code=abc", cx);
            window.click(format!("provider-submit-{}", codex.id.0), cx);
            window.click(format!("provider-cancel-{}", codex.id.0), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let body: protocol::RespondProviderTask =
            serde_json::from_slice(&sent(&fixture, &respond).expect("respond sent")).unwrap();
        assert_eq!(
            body.response,
            "http://localhost:1455/auth/callback?code=abc"
        );
        let _: protocol::CommandOnly =
            serde_json::from_slice(&sent(&fixture, &cancel).expect("cancel sent")).unwrap();

        let claude = task(
            protocol::Provider::Claude,
            ProviderTaskStatus::Waiting,
            None,
        );
        push(&fixture, 44, &claude, cx);
        let text = shown(&fixture, cx);
        assert!(text.iter().any(|t| t == "Sign-in code"), "{text:?}");
        cx.update_window(fixture.window, |_, window, _| {
            assert_eq!(
                window
                    .find(format!("provider-response-{}", claude.id.0))
                    .placeholder(),
                Some("Paste the sign-in code")
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_running_sign_in_shows_progress(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.100.0"));
        let running = task(protocol::Provider::Codex, ProviderTaskStatus::Running, None);
        push(&fixture, 43, &running, cx);
        let text = shown(&fixture, cx);
        assert!(text.iter().any(|t| t == "Signing in…"), "{text:?}");
    }

    #[gpui_kit::test]
    fn a_double_submit_sends_one_response(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.100.0"));
        let codex = task(protocol::Provider::Codex, ProviderTaskStatus::Waiting, None);
        let respond = format!("POST /api/provider-tasks/{}/respond", codex.id.0);
        fixture
            .daemon
            .respond(&respond, 204, serde_json::Value::Null);
        push(&fixture, 43, &codex, cx);
        let submit = format!("provider-submit-{}", codex.id.0);
        cx.update_window(fixture.window, |_, window, cx| {
            window.click(format!("provider-response-{}", codex.id.0), cx);
            window.input("http://localhost:1455/auth/callback?code=abc", cx);
            window.click(submit.clone(), cx);
            window.render_frame(cx);
            window.click(submit.clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let sends = fixture
            .daemon
            .requests()
            .into_iter()
            .filter(|r| r.0 == respond)
            .count();
        assert_eq!(sends, 1);
    }

    #[gpui_kit::test]
    fn a_failed_task_shows_its_error(cx: &mut TestAppContext) {
        let fixture = open_with(cx, snapshot("0.100.0"));
        let failed = task(
            protocol::Provider::Claude,
            ProviderTaskStatus::Failed,
            Some("Claude sign-in didn't finish. Start again."),
        );
        push(&fixture, 43, &failed, cx);
        let text = shown(&fixture, cx);
        assert!(
            text.iter()
                .any(|t| t == "Claude sign-in didn't finish. Start again."),
            "{text:?}"
        );
        cx.update_window(fixture.window, |_, window, _| {
            assert!(
                window
                    .try_find(format!("provider-cancel-{}", failed.id.0))
                    .is_none()
            );
        })
        .unwrap();
    }
}
