use std::cmp::Reverse;
use std::collections::HashMap;

use gpui_kit::SharedString;
use protocol::{ProjectId, Thread};
use runner_client::RunnerStore;

use crate::status::{is_working, pending_input};

/// Every list holds the newest message first.
pub struct ThreadSections<'a> {
    pub chats: Vec<&'a Thread>,
    /// Sorted by name, then id, since two projects can share a name.
    pub projects: Vec<(SharedString, ProjectId, Vec<&'a Thread>)>,
    pub working: Vec<&'a Thread>,
    pub snoozed: Vec<&'a Thread>,
    pub archived: Vec<&'a Thread>,
}

pub fn split(store: &RunnerStore) -> ThreadSections<'_> {
    let mut threads: Vec<&Thread> = store.threads().collect();
    threads.sort_by_key(|thread| Reverse(thread.last_message_at));

    let mut sections = ThreadSections {
        chats: Vec::new(),
        projects: Vec::new(),
        working: Vec::new(),
        snoozed: Vec::new(),
        archived: Vec::new(),
    };
    let mut by_project: HashMap<ProjectId, Vec<&Thread>> = HashMap::new();
    for thread in threads {
        let working =
            is_working(store.latest_turn(thread.id)) && pending_input(store, thread.id).is_none();
        if thread.archived_at.is_some() {
            sections.archived.push(thread);
        } else if working {
            sections.working.push(thread);
        } else if thread.snoozed_until.is_some() {
            sections.snoozed.push(thread);
        } else {
            match thread.project_id.filter(|id| store.project(*id).is_some()) {
                Some(project) => by_project.entry(project).or_default().push(thread),
                None => sections.chats.push(thread),
            }
        }
    }

    sections.projects = by_project
        .into_iter()
        .map(|(id, threads)| (project_name(store, id), id, threads))
        .collect();
    sections
        .projects
        .sort_by(|a, b| a.0.cmp(&b.0).then(a.1.0.cmp(&b.1.0)));
    sections
}

fn project_name(store: &RunnerStore, id: ProjectId) -> SharedString {
    store
        .project(id)
        .map(|project| SharedString::from(project.name.clone()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext as _, TestAppContext};
    use runner_client::test_support::sample_value;
    use serde_json::{Value, json};

    #[derive(Default)]
    struct Spec {
        title: &'static str,
        last_message_at: i64,
        running: bool,
        snoozed: bool,
        archived: bool,
        question: bool,
        secret: bool,
    }

    fn spec(title: &'static str) -> Spec {
        Spec {
            title,
            ..Spec::default()
        }
    }

    fn seconds(value: i64) -> Value {
        json!(jiff::Timestamp::from_second(value).unwrap().to_string())
    }

    /// The sample snapshot with its one thread replaced by `specs`; every thread is a chat.
    fn snapshot(specs: &[Spec]) -> Value {
        let mut snapshot = sample_value("snapshot.json");
        let base = snapshot["threads"][0].clone();
        let turn_base = snapshot["turns"][0].clone();
        let question_base = snapshot["open_questions"][0].clone();
        let secret_base = snapshot["pending_secrets"][0].clone();
        let (mut threads, mut turns, mut questions, mut secrets) = (vec![], vec![], vec![], vec![]);
        for spec in specs {
            let id = json!(ulid::Ulid::new().to_string());
            let mut thread = base.clone();
            thread["id"] = id.clone();
            thread["title"] = json!(spec.title);
            thread["project_id"] = Value::Null;
            thread["worktree_id"] = Value::Null;
            thread["last_message_at"] = seconds(spec.last_message_at);
            thread["snoozed_until"] = if spec.snoozed {
                json!("2099-01-01T00:00:00Z")
            } else {
                Value::Null
            };
            thread["archived_at"] = if spec.archived {
                json!("2026-12-01T00:00:00Z")
            } else {
                Value::Null
            };
            threads.push(thread);
            let mut turn = turn_base.clone();
            turn["id"] = json!(ulid::Ulid::new().to_string());
            turn["thread_id"] = id.clone();
            turn["status"] = json!(if spec.running { "running" } else { "completed" });
            turn["waiting_on_tasks"] = json!(false);
            turns.push(turn);
            if spec.question {
                let mut question = question_base.clone();
                question["id"] = json!(ulid::Ulid::new().to_string());
                question["thread_id"] = id.clone();
                question["turn_id"] = turns.last().unwrap()["id"].clone();
                questions.push(question);
            }
            if spec.secret {
                let mut secret = secret_base.clone();
                secret["id"] = json!(ulid::Ulid::new().to_string());
                secret["thread_id"] = id;
                secrets.push(secret);
            }
        }
        snapshot["threads"] = json!(threads);
        snapshot["turns"] = json!(turns);
        snapshot["open_questions"] = json!(questions);
        snapshot["pending_secrets"] = json!(secrets);
        snapshot["pr_links"] = json!([]);
        snapshot
    }

    fn titles(threads: &[&Thread]) -> Vec<String> {
        threads.iter().map(|thread| thread.title.clone()).collect()
    }

    /// chats, working, snoozed, archived titles
    fn sections_of(specs: &[Spec], cx: &mut TestAppContext) -> [Vec<String>; 4] {
        let store = cx.new(|_| RunnerStore::default());
        store.update(cx, |store, cx| {
            store.apply_snapshot(serde_json::from_value(snapshot(specs)).unwrap(), cx)
        });
        store.read_with(cx, |store, _| {
            let sections = split(store);
            [
                titles(&sections.chats),
                titles(&sections.working),
                titles(&sections.snoozed),
                titles(&sections.archived),
            ]
        })
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[gpui_kit::test]
    fn each_thread_lands_in_its_own_section(cx: &mut TestAppContext) {
        let [chats, working, snoozed, archived] = sections_of(
            &[
                Spec {
                    last_message_at: 1,
                    ..spec("idle")
                },
                Spec {
                    last_message_at: 2,
                    running: true,
                    ..spec("working")
                },
                Spec {
                    last_message_at: 3,
                    snoozed: true,
                    ..spec("snoozed")
                },
                Spec {
                    last_message_at: 4,
                    ..spec("later-idle")
                },
                Spec {
                    last_message_at: 5,
                    archived: true,
                    ..spec("archived")
                },
            ],
            cx,
        );
        assert_eq!(working, strings(&["working"]));
        assert_eq!(snoozed, strings(&["snoozed"]));
        assert_eq!(chats, strings(&["later-idle", "idle"]));
        assert_eq!(archived, strings(&["archived"]));
    }

    #[gpui_kit::test]
    fn a_running_snoozed_thread_is_working(cx: &mut TestAppContext) {
        let [chats, working, snoozed, _] = sections_of(
            &[Spec {
                running: true,
                snoozed: true,
                ..spec("both")
            }],
            cx,
        );
        assert_eq!(working, strings(&["both"]));
        assert!(snoozed.is_empty() && chats.is_empty());
    }

    #[gpui_kit::test]
    fn a_thread_owed_input_leaves_working(cx: &mut TestAppContext) {
        let [chats, working, snoozed, _] = sections_of(
            &[
                Spec {
                    running: true,
                    question: true,
                    ..spec("asking")
                },
                Spec {
                    running: true,
                    secret: true,
                    snoozed: true,
                    ..spec("needs a key")
                },
            ],
            cx,
        );
        assert!(working.is_empty());
        assert_eq!(chats, strings(&["asking"]));
        assert_eq!(snoozed, strings(&["needs a key"]));
    }

    #[gpui_kit::test]
    fn an_archived_running_thread_is_archived(cx: &mut TestAppContext) {
        let [_, working, _, archived] = sections_of(
            &[Spec {
                running: true,
                archived: true,
                ..spec("gone")
            }],
            cx,
        );
        assert!(working.is_empty());
        assert_eq!(archived, strings(&["gone"]));
    }

    #[gpui_kit::test]
    fn projects_with_the_same_name_keep_their_order(cx: &mut TestAppContext) {
        let mut snapshot = snapshot(&[spec("first"), spec("second")]);
        let first = snapshot["projects"][0].clone();
        let mut second = first.clone();
        // ids sort by creation time, so this one sorts after the sample's project
        second["id"] = json!(ulid::Ulid::new().to_string());
        second["key"] = json!("second-key");
        snapshot["projects"]
            .as_array_mut()
            .unwrap()
            .push(second.clone());
        snapshot["threads"][0]["project_id"] = first["id"].clone();
        snapshot["threads"][1]["project_id"] = second["id"].clone();
        for _ in 0..5 {
            let store = cx.new(|_| RunnerStore::default());
            store.update(cx, |store, cx| {
                store.apply_snapshot(serde_json::from_value(snapshot.clone()).unwrap(), cx)
            });
            let order = store.read_with(cx, |store, _| {
                split(store)
                    .projects
                    .iter()
                    .map(|(_, _, threads)| titles(threads))
                    .collect::<Vec<_>>()
            });
            assert_eq!(order, vec![strings(&["first"]), strings(&["second"])]);
        }
    }
}
