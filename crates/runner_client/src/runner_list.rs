use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use protocol::{ProjectId, ThreadId};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::launcher::credential_url;
use crate::{Connector, Runner, RunnerConfig};

pub type ConnectorFactory = Arc<dyn Fn(&RunnerConfig) -> Arc<dyn Connector> + Send + Sync>;

/// `~/.vktr/client.json`, under the same home `vekktord` and `vktr` use.
pub fn client_file_path() -> PathBuf {
    protocol::home::resolve(None, std::env::var_os("VKTR_HOME")).join("client.json")
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct TerminalPreferences {
    pub height: u16,
    pub font: u16,
    pub copy_on_select: bool,
}

/// The persisted part of the list. `last_sequence` is not here: the app refetches the
/// snapshot at start.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ClientFile {
    pub alerts: Option<protocol::Alerts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalPreferences>,
    drafts: BTreeMap<String, protocol::SavedDraft>,
    history: BTreeMap<Ulid, Vec<String>>,
    pub runners: Vec<RunnerConfig>,
    pub active: Option<Ulid>,
    pub last_project: BTreeMap<Ulid, ProjectId>,
    /// the harness stores only open sections, so a section absent here is closed
    pub open_sections: BTreeSet<String>,
    pub closed_checklists: BTreeSet<ThreadId>,
}

pub struct RunnerList {
    runners: Vec<Entity<Runner>>,
    file: ClientFile,
    path: PathBuf,
    connector_for: ConnectorFactory,
    saving: Option<Task<()>>,
}

struct GlobalRunnerList(Entity<RunnerList>);

impl Global for GlobalRunnerList {}

impl RunnerList {
    pub fn init(path: PathBuf, connector_for: ConnectorFactory, cx: &mut App) {
        let mut file = read_client_file(&path);
        // a hand-edited file can name no runner or a missing one; with no active runner
        // the window has no switcher and no way to pick one
        if !file
            .active
            .is_some_and(|id| file.runners.iter().any(|config| config.id == id))
        {
            file.active = file.runners.first().map(|config| config.id);
        }
        let list = cx.new(|cx| {
            let runners = file
                .runners
                .iter()
                .map(|config| new_runner(config.clone(), &connector_for, cx))
                .collect();
            RunnerList {
                runners,
                file,
                path,
                connector_for,
                saving: None,
            }
        });
        cx.set_global(GlobalRunnerList(list));
    }

    pub fn available(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalRunnerList>().map(|g| g.0.clone())
    }
    pub fn terminal_preferences(&self) -> Option<TerminalPreferences> {
        self.file.terminal
    }

    pub fn save_terminal_preferences(
        &mut self,
        prefs: TerminalPreferences,
        cx: &mut Context<Self>,
    ) {
        if self.file.terminal != Some(prefs) {
            self.file.terminal = Some(prefs);
            self.save(cx);
        }
    }

    pub fn alerts(&self) -> protocol::Alerts {
        self.file.alerts.clone().unwrap_or(protocol::Alerts {
            mode: protocol::Notify::Off,
            only_needs_input: false,
        })
    }

    pub fn set_alerts(&mut self, alerts: protocol::Alerts, cx: &mut Context<Self>) {
        self.file.alerts = Some(alerts);
        self.save(cx);
        cx.notify();
    }

    pub fn draft(&self, key: &str) -> Option<protocol::SavedDraft> {
        self.file.drafts.get(key).cloned()
    }
    pub fn history(&self, runner: Ulid) -> Vec<String> {
        self.file.history.get(&runner).cloned().unwrap_or_default()
    }
    pub fn save_draft(
        &mut self,
        key: String,
        draft: protocol::SavedDraft,
        sent: Option<(Ulid, String)>,
        cx: &mut Context<Self>,
    ) {
        if draft.content.is_empty() && draft.attachments.is_empty() {
            self.file.drafts.remove(&key);
        } else {
            self.file.drafts.insert(key, draft);
        }
        if let Some((runner, text)) = sent {
            let rows = self.file.history.entry(runner).or_default();
            if rows.last() != Some(&text) {
                rows.push(text);
            }
            if rows.len() > 100 {
                rows.remove(0);
            }
        }
        self.save(cx)
    }
    pub fn global(cx: &App) -> Entity<RunnerList> {
        cx.global::<GlobalRunnerList>().0.clone()
    }

    pub fn runners(&self) -> &[Entity<Runner>] {
        &self.runners
    }

    pub fn active(&self) -> Option<Entity<Runner>> {
        let id = self.file.active?;
        self.position(id).map(|ix| self.runners[ix].clone())
    }

    pub fn set_active(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if self.position(id).is_none() || self.file.active == Some(id) {
            return;
        }
        self.file.active = Some(id);
        self.save(cx);
        cx.notify();
    }

    pub fn add(&mut self, config: RunnerConfig, cx: &mut Context<Self>) -> Entity<Runner> {
        let runner = new_runner(config.clone(), &self.connector_for, cx);
        if self.file.active.is_none() {
            self.file.active = Some(config.id);
        }
        self.file.runners.push(config);
        self.runners.push(runner.clone());
        self.save(cx);
        cx.notify();
        runner
    }

    pub fn remove(&mut self, id: Ulid, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id) else {
            return;
        };
        // Dropping the runner drops its endpoint, which kills an SSH tunnel.
        self.runners.remove(ix);
        self.file.runners.remove(ix);
        self.file.last_project.remove(&id);
        if self.file.active == Some(id) {
            self.file.active = self.file.runners.first().map(|config| config.id);
        }
        let forget = cx.delete_credentials(&credential_url(id));
        cx.background_spawn(async move {
            if let Err(error) = forget.await {
                log::warn!(error:? = error.downcast_ref::<std::io::Error>().map(std::io::Error::kind); "failed to delete session token");
            }
        })
        .detach();
        self.save(cx);
        cx.notify();
    }

    pub fn last_project(&self, runner: Ulid) -> Option<ProjectId> {
        self.file.last_project.get(&runner).copied()
    }

    pub fn set_last_project(
        &mut self,
        runner: Ulid,
        project: Option<ProjectId>,
        cx: &mut Context<Self>,
    ) {
        let changed = match project {
            Some(project) => self.file.last_project.insert(runner, project) != Some(project),
            None => self.file.last_project.remove(&runner).is_some(),
        };
        if changed {
            self.save(cx);
            cx.notify();
        }
    }

    pub fn is_section_open(&self, section: &str) -> bool {
        self.file.open_sections.contains(section)
    }

    pub fn set_section_open(&mut self, section: &str, open: bool, cx: &mut Context<Self>) {
        let changed = if open {
            self.file.open_sections.insert(section.to_owned())
        } else {
            self.file.open_sections.remove(section)
        };
        if changed {
            self.save(cx);
            cx.notify();
        }
    }

    pub fn is_checklist_closed(&self, thread: ThreadId) -> bool {
        self.file.closed_checklists.contains(&thread)
    }

    pub fn set_checklist_closed(&mut self, thread: ThreadId, closed: bool, cx: &mut Context<Self>) {
        let changed = if closed {
            self.file.closed_checklists.insert(thread)
        } else {
            self.file.closed_checklists.remove(&thread)
        };
        if changed {
            self.save(cx);
            cx.notify();
        }
    }

    fn position(&self, id: Ulid) -> Option<usize> {
        self.file.runners.iter().position(|config| config.id == id)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let contents = match serde_json::to_vec_pretty(&self.file) {
            Ok(contents) => contents,
            Err(error) => {
                log::error!(error:? = error.classify(); "failed to encode client file");
                return;
            }
        };
        let path = self.path.clone();
        // Each write waits for the one before it, so the file ends with the latest list.
        let previous = self.saving.take();
        self.saving = Some(cx.background_spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            if let Err(error) = write_atomically(&path, &contents) {
                log::error!(error:? = error.kind(), path:% = path.display(); "failed to save client file");
            }
        }));
    }
}

fn new_runner(
    config: RunnerConfig,
    connector_for: &ConnectorFactory,
    cx: &mut App,
) -> Entity<Runner> {
    let connector = connector_for(&config);
    let http = cx.http_client();
    cx.new(|cx| {
        let mut runner = Runner::new(config, connector, http, cx);
        runner.connect(cx);
        runner
    })
}

fn read_client_file(path: &Path) -> ClientFile {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ClientFile::default(),
        Err(error) => {
            log::error!(error:? = error.kind(), path:% = path.display(); "failed to read client file");
            return ClientFile::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        // The next save would overwrite the file, so keep the user's runners next to it.
        let moved_to = free_bad_path(path);
        log::error!(
            error:? = error.classify(), line = error.line(), column = error.column(), path:% = path.display(), moved_to:% = moved_to.display(); "failed to parse client file"
        );
        if let Err(error) = std::fs::rename(path, &moved_to) {
            log::error!(error:? = error.kind(), path:% = path.display(); "failed to move client file");
        }
        ClientFile::default()
    })
}

/// `client.json.bad`, or `client.json.bad.2` and up when earlier bad copies are still there.
fn free_bad_path(path: &Path) -> PathBuf {
    let first = path.with_extension("json.bad");
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| path.with_extension(format!("json.bad.{n}")))
        .find(|candidate| !candidate.exists())
        .expect("some numbered name is unused")
}

// a crash mid-write leaves the old file, never half a list
fn write_atomically(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    use std::io::Write as _;
    let temporary = path.with_extension(format!("{}.tmp", Ulid::new()));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = file.write_all(contents);
    drop(file);
    let result = result.and_then(|()| std::fs::rename(&temporary, path));
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RunnerKind;
    use crate::test_support::FakeConnector;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn runners_and_last_project_survive_a_reload(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let factory: ConnectorFactory = Arc::new(|_| FakeConnector::never());
        cx.update(|cx| RunnerList::init(path.clone(), factory.clone(), cx));
        let lab = RunnerConfig {
            id: Ulid::new(),
            name: "lab".into(),
            kind: RunnerKind::Ssh {
                target: "lab".into(),
            },
        };
        let project = protocol::ProjectId(Ulid::new());
        cx.update(|cx| {
            RunnerList::global(cx).update(cx, |list, cx| {
                list.add(lab.clone(), cx);
                list.set_last_project(lab.id, Some(project), cx);
            })
        });
        cx.run_until_parked();

        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            raw["runners"][0]["kind"],
            serde_json::json!({ "ssh": { "target": "lab" } }),
            "the persisted runner shape"
        );
        let local = RunnerConfig {
            id: Ulid::nil(),
            name: "here".into(),
            kind: RunnerKind::Local,
        };
        assert_eq!(
            serde_json::to_value(&local).unwrap()["kind"],
            serde_json::json!("local")
        );
        let saved: ClientFile = serde_json::from_value(raw).unwrap();
        assert_eq!(saved.runners.len(), 1);
        assert_eq!(saved.active, Some(lab.id));
        cx.update(|cx| RunnerList::init(path.clone(), factory, cx));
        cx.update(|cx| {
            let list = RunnerList::global(cx).read(cx);
            assert_eq!(list.runners()[0].read(cx).config().name, "lab");
            assert_eq!(list.last_project(lab.id), Some(project));
        });
    }

    #[gpui_kit::test]
    fn a_file_missing_a_later_field_loads_its_runners(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let id = Ulid::new();
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "runners": [{ "id": id, "name": "lab", "kind": "local" }],
                "active": id,
            }))
            .unwrap(),
        )
        .unwrap();
        cx.update(|cx| RunnerList::init(path, Arc::new(|_| FakeConnector::never()), cx));
        cx.update(|cx| {
            let list = RunnerList::global(cx).read(cx);
            assert_eq!(list.runners().len(), 1);
            assert_eq!(list.active().unwrap().read(cx).config().id, id);
            assert!(list.file.open_sections.is_empty());
            assert!(list.file.closed_checklists.is_empty());
        });
    }

    #[gpui_kit::test]
    fn terminal_preferences_survive_a_reload(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let factory: ConnectorFactory = Arc::new(|_| FakeConnector::never());
        let prefs = TerminalPreferences {
            height: 320,
            font: 15,
            copy_on_select: true,
        };
        cx.update(|cx| {
            RunnerList::init(path.clone(), factory.clone(), cx);
            RunnerList::global(cx).update(cx, |list, cx| list.save_terminal_preferences(prefs, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            RunnerList::init(path, factory, cx);
            assert_eq!(
                RunnerList::global(cx).read(cx).terminal_preferences(),
                Some(prefs)
            );
        });
    }

    #[gpui_kit::test]
    fn open_sections_and_closed_checklists_survive_a_reload(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let factory: ConnectorFactory = Arc::new(|_| FakeConnector::never());
        let thread = protocol::ThreadId(Ulid::new());
        cx.update(|cx| RunnerList::init(path.clone(), factory.clone(), cx));
        cx.update(|cx| {
            RunnerList::global(cx).update(cx, |list, cx| {
                list.set_section_open("Working", true, cx);
                list.set_checklist_closed(thread, true, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| RunnerList::init(path.clone(), factory.clone(), cx));
        cx.update(|cx| {
            let list = RunnerList::global(cx).read(cx);
            assert!(list.is_section_open("Working"));
            assert!(!list.is_section_open("Archived"));
            assert!(list.is_checklist_closed(thread));
        });
        cx.update(|cx| {
            RunnerList::global(cx).update(cx, |list, cx| {
                list.set_checklist_closed(thread, false, cx);
                list.set_section_open("Working", false, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| RunnerList::init(path, factory, cx));
        cx.update(|cx| {
            let list = RunnerList::global(cx).read(cx);
            assert!(!list.is_checklist_closed(thread));
            assert!(!list.is_section_open("Working"));
        });
    }

    #[gpui_kit::test]
    fn closed_checklists_follow_the_harness_rules(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        cx.update(|cx| RunnerList::init(path.clone(), Arc::new(|_| FakeConnector::never()), cx));
        let (a, b) = (
            protocol::ThreadId(Ulid::new()),
            protocol::ThreadId(Ulid::new()),
        );
        let list = cx.update(|cx| RunnerList::global(cx));
        let closed = |cx: &mut TestAppContext, thread| {
            cx.update(|cx| list.read(cx).is_checklist_closed(thread))
        };
        assert!(!closed(cx, a), "with nothing closed, a is not closed");

        cx.update(|cx| list.update(cx, |list, cx| list.set_checklist_closed(a, true, cx)));
        assert!(closed(cx, a));
        assert!(!closed(cx, b), "only listed threads are closed");

        cx.update(|cx| list.update(cx, |list, cx| list.set_checklist_closed(b, true, cx)));
        cx.run_until_parked();
        assert!(closed(cx, a) && closed(cx, b));

        // closing again changes nothing, so nothing is saved
        std::fs::remove_file(&path).unwrap();
        cx.update(|cx| list.update(cx, |list, cx| list.set_checklist_closed(a, true, cx)));
        cx.run_until_parked();
        assert!(!path.exists(), "an unchanged set is not saved");

        cx.update(|cx| list.update(cx, |list, cx| list.set_checklist_closed(a, false, cx)));
        cx.update(|cx| list.update(cx, |list, cx| list.set_checklist_closed(a, false, cx)));
        cx.run_until_parked();
        assert!(!closed(cx, a));
        assert!(closed(cx, b), "opening removes only that thread");

        cx.update(|cx| list.update(cx, |list, cx| list.set_checklist_closed(a, true, cx)));
        cx.run_until_parked();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut expected = [a.to_string(), b.to_string()];
        expected.sort();
        assert_eq!(raw["closed_checklists"], serde_json::json!(expected));
    }

    #[gpui_kit::test]
    fn a_closed_checklists_field_of_the_wrong_shape_moves_the_file_aside(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let id = Ulid::new();
        for (round, closed_checklists) in [
            serde_json::json!(["not-an-id"]),
            serde_json::json!({ id.to_string(): true }),
        ]
        .into_iter()
        .enumerate()
        {
            let contents = serde_json::to_vec(&serde_json::json!({
                "runners": [{ "id": id, "name": "lab", "kind": "local" }],
                "closed_checklists": closed_checklists,
            }))
            .unwrap();
            std::fs::write(&path, &contents).unwrap();
            cx.update(|cx| {
                RunnerList::init(path.clone(), Arc::new(|_| FakeConnector::never()), cx)
            });
            cx.update(|cx| {
                assert!(RunnerList::global(cx).read(cx).runners().is_empty());
            });
            let bad = if round == 0 {
                "client.json.bad"
            } else {
                "client.json.bad.2"
            };
            assert_eq!(std::fs::read(dir.path().join(bad)).unwrap(), contents);
        }
    }

    #[gpui_kit::test]
    fn an_unparseable_file_is_moved_aside_before_a_save(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let broken = b"{\"runners\": [],}".to_vec();
        std::fs::write(&path, &broken).unwrap();
        cx.update(|cx| RunnerList::init(path.clone(), Arc::new(|_| FakeConnector::never()), cx));
        cx.update(|cx| {
            RunnerList::global(cx).update(cx, |list, cx| {
                assert!(list.runners().is_empty());
                list.add(
                    RunnerConfig {
                        id: Ulid::new(),
                        name: "here".into(),
                        kind: RunnerKind::Local,
                    },
                    cx,
                );
            })
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read(dir.path().join("client.json.bad")).unwrap(),
            broken
        );
        let saved: ClientFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.runners.len(), 1);
    }

    #[gpui_kit::test]
    fn a_second_unparseable_file_keeps_the_first_bad_copy(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        for broken in [b"first,".as_slice(), b"second,".as_slice()] {
            std::fs::write(&path, broken).unwrap();
            cx.update(|cx| {
                RunnerList::init(path.clone(), Arc::new(|_| FakeConnector::never()), cx)
            });
        }
        assert_eq!(
            std::fs::read(dir.path().join("client.json.bad")).unwrap(),
            b"first,"
        );
        assert_eq!(
            std::fs::read(dir.path().join("client.json.bad.2")).unwrap(),
            b"second,"
        );
    }

    #[gpui_kit::test]
    fn an_active_id_naming_no_runner_falls_back_to_the_first(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let id = Ulid::new();
        for active in [serde_json::Value::Null, serde_json::json!(Ulid::new())] {
            std::fs::write(
                &path,
                serde_json::to_vec(&serde_json::json!({
                    "runners": [{ "id": id, "name": "lab", "kind": "local" }],
                    "active": active,
                }))
                .unwrap(),
            )
            .unwrap();
            cx.update(|cx| {
                RunnerList::init(path.clone(), Arc::new(|_| FakeConnector::never()), cx)
            });
            cx.update(|cx| {
                let list = RunnerList::global(cx).read(cx);
                assert_eq!(list.active().unwrap().read(cx).config().id, id);
            });
        }
    }

    #[gpui_kit::test]
    fn removing_the_active_runner_activates_the_next_and_forgets_its_project(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let factory: ConnectorFactory = Arc::new(|_| FakeConnector::never());
        cx.update(|cx| RunnerList::init(path.clone(), factory.clone(), cx));
        let runner = |name: &str| RunnerConfig {
            id: Ulid::new(),
            name: name.into(),
            kind: RunnerKind::Local,
        };
        let (first, second) = (runner("first"), runner("second"));
        let project = protocol::ProjectId(Ulid::new());
        cx.update(|cx| {
            RunnerList::global(cx).update(cx, |list, cx| {
                list.add(first.clone(), cx);
                list.add(second.clone(), cx);
                list.set_last_project(first.id, Some(project), cx);
                list.set_last_project(second.id, Some(project), cx);
                list.set_active(second.id, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| RunnerList::init(path.clone(), factory.clone(), cx));
        cx.update(|cx| {
            let list = RunnerList::global(cx).read(cx);
            assert_eq!(
                list.active().unwrap().read(cx).config().id,
                second.id,
                "set_active is saved"
            );
        });

        cx.update(|cx| RunnerList::global(cx).update(cx, |list, cx| list.remove(second.id, cx)));
        cx.run_until_parked();
        cx.update(|cx| RunnerList::init(path.clone(), factory, cx));
        cx.update(|cx| {
            let list = RunnerList::global(cx).read(cx);
            assert_eq!(list.active().unwrap().read(cx).config().id, first.id);
            assert_eq!(list.last_project(second.id), None);
            assert_eq!(list.last_project(first.id), Some(project));
        });
    }
}
