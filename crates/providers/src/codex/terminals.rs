use super::*;
use crate::{TaskUpdate, limits::cap_task_text};
use codex_app_server::generated::{
    threadbackgroundterminalslistparams::ThreadBackgroundTerminalsListParams as List,
    threadbackgroundterminalslistresponse::{
        ThreadBackgroundTerminal as Terminal, ThreadBackgroundTerminalsListResponse as Page,
    },
    threadbackgroundterminalsterminateparams::ThreadBackgroundTerminalsTerminateParams as Terminate,
};
use protocol::{TaskKind, TaskStatus};

#[derive(Clone)]
pub(super) struct Control {
    client: std::sync::Weak<CodexClient>,
    thread: String,
    processes: Vec<(String, String)>,
}
impl Control {
    pub(super) async fn stop(self, ids: &[String]) -> anyhow::Result<()> {
        let client = self.client.upgrade().context("Background session closed")?;
        for (item, process_id) in self.processes {
            if ids.contains(&item) {
                let params = Terminate {
                    thread_id: self.thread.clone(),
                    process_id,
                };
                timeout(
                    EXIT_WAIT,
                    client.request::<_, Value>("thread/backgroundTerminals/terminate", params),
                )
                .await??;
            }
        }
        Ok(())
    }
}

async fn list(client: &CodexClient, thread: &str) -> anyhow::Result<Vec<Terminal>> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let page: Page = client
            .request(
                "thread/backgroundTerminals/list",
                List {
                    thread_id: thread.to_string(),
                    cursor,
                    limit: Some(100),
                },
            )
            .await?;
        all.extend(page.data);
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(all);
        }
    }
}

fn update(item: Terminal) -> TaskUpdate {
    TaskUpdate {
        kind: TaskKind::Command,
        process_id: Some(item.process_id),
        native_task_id: item.item_id.clone(),
        tool_id: Some(item.item_id),
        parent_native_task_id: None,
        subagent_type: None,
        description: cap_task_text(&item.command),
        status: TaskStatus::Running,
        background: true,
        last_tool: None,
        summary: None,
        tool_uses: None,
        tokens: None,
        started_at: jiff::Timestamp::now(),
        completed_at: None,
    }
}

impl Run {
    pub(super) async fn watch_terminals(&mut self) -> bool {
        let (Some(client), Some(thread)) = (&self.client, self.turn.thread_id()) else {
            return false;
        };
        let Ok(Ok(items)) = timeout(EXIT_WAIT, list(client, thread)).await else {
            return false;
        };
        if items.is_empty() {
            return false;
        }
        self.handles.lock().expect("handles lock").terminals = Some(Control {
            client: Arc::downgrade(client),
            thread: thread.into(),
            processes: items
                .iter()
                .map(|t| (t.item_id.clone(), t.process_id.clone()))
                .collect(),
        });
        self.terminals = items.into_iter().map(update).collect();
        self.pending.pop_back();
        self.pending.extend(
            self.terminals
                .iter()
                .cloned()
                .map(ProviderEvent::TaskUpdated),
        );
        self.pending.push_back(ProviderEvent::WaitingOnTasks(true));
        true
    }

    pub(super) async fn poll_terminals(&mut self) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (Some(client), Some(thread)) = (&self.client, self.turn.thread_id()) else {
            return;
        };
        let result = timeout(EXIT_WAIT, list(client, thread)).await;
        self.terminals.retain_mut(|task| {
            let live = match &result {
                Ok(Ok(items)) => items
                    .iter()
                    .any(|item| task.process_id.as_ref() == Some(&item.process_id)),
                _ => false,
            };
            if !live {
                task.completed_at = Some(jiff::Timestamp::now());
                task.status = if matches!(result, Ok(Ok(_))) {
                    TaskStatus::Completed
                } else {
                    TaskStatus::Failed
                };
                self.pending
                    .push_back(ProviderEvent::TaskUpdated(task.clone()));
            }
            live
        });
        if self.terminals.is_empty() {
            self.pending.push_back(ProviderEvent::Completed);
            self.shut_down().await;
        }
    }
}
