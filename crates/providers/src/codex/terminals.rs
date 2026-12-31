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
        for child in ids
            .iter()
            .filter(|id| !self.processes.iter().any(|(item, _)| item == *id))
        {
            let thread: Value = timeout(
                EXIT_WAIT,
                client.request(
                    "thread/read",
                    serde_json::json!({"threadId":child,"includeTurns":true}),
                ),
            )
            .await??;
            if let Some(turn) = thread["thread"]["turns"]
                .as_array()
                .and_then(|turns| turns.last())
                && turn["status"] == "inProgress"
                && let Some(id) = turn["id"].as_str()
            {
                timeout(
                    EXIT_WAIT,
                    client.request::<_, Value>(
                        "turn/interrupt",
                        params::turn_interrupt(child.to_owned(), id.to_owned()),
                    ),
                )
                .await??;
            }
        }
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
        exit_code: None,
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
        let mut items = if self.saw_terminal {
            timeout(EXIT_WAIT, list(client, thread))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        {
            let mut carry = self.carry.lock().expect("carry lock");
            items.retain(|item| carry.watching.insert(item.item_id.clone()));
            if items.is_empty() && !self.turn.has_children_running() {
                return false;
            }
            carry.connection = Some(Connection {
                client: client.clone(),
                subscribers: self.subscribers.clone(),
                notifications: subscribe(&self.subscribers),
                server_requests: std::mem::replace(
                    &mut self.server_requests,
                    stream::empty().boxed(),
                ),
            });
        }
        self.detached = true;
        self.handles.lock().expect("handles lock").terminals = Some(Control {
            client: Arc::downgrade(client),
            thread: thread.into(),
            processes: items
                .iter()
                .map(|t| (t.item_id.clone(), t.process_id.clone()))
                .collect(),
        });
        self.terminals = items.into_iter().map(update).collect();
        self.pending.pop_back_if(|event| {
            matches!(
                event,
                ProviderEvent::Completed | ProviderEvent::WaitingOnTasks(true)
            )
        });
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
        let (Some(client), Some(thread)) = (&self.client, self.turn.thread_id()) else {
            self.done = true;
            return;
        };
        tokio::select! {
            frame=self.notifications.next()=>{
                let Some(frame)=frame else {self.done=true;return;};
                self.pending.extend(self.turn.background_children(&frame));
                for task in &mut self.terminals {
                    if command_frame(task,&frame){self.pending.push_back(ProviderEvent::TaskUpdated(task.clone()));}
                }
            }
            _=tokio::time::sleep(Duration::from_millis(500)), if !self.terminals.is_empty()=>{
                let result=timeout(EXIT_WAIT,list(client,thread)).await;
                for task in &mut self.terminals {
                    let status=match &result {
                        Ok(Ok(items)) if items.iter().any(|item|task.process_id.as_ref()==Some(&item.process_id))=>continue,
                        Ok(Ok(_))=>TaskStatus::Completed,
                        _=>TaskStatus::Failed,
                    };
                    task.status=status;
                    task.completed_at=Some(jiff::Timestamp::now());
                    self.pending.push_back(ProviderEvent::TaskUpdated(task.clone()));
                }
            }
        }
        self.terminals.retain(|task| {
            if task.status == TaskStatus::Running {
                return true;
            }
            self.carry
                .lock()
                .expect("carry lock")
                .watching
                .remove(&task.native_task_id);
            false
        });
        if self.terminals.is_empty() && !self.turn.has_children_running() {
            self.pending.push_back(ProviderEvent::Completed);
            self.done = true;
        }
    }
}

fn command_frame(task: &mut TaskUpdate, frame: &ServerNotification) -> bool {
    use codex_app_server::{
        generated::servernotification::ThreadItem,
        view::{Event, event},
    };
    match event(frame) {
        Event::Other(ServerNotification::Variant41 { params, .. })
            if params.item_id == task.native_task_id =>
        {
            let mut output = task.summary.take().unwrap_or_default();
            output.push_str(&params.delta);
            task.summary = Some(cap_task_text(&output));
            true
        }
        Event::ItemCompleted(p) => {
            let ThreadItem::Variant6 {
                id,
                exit_code,
                aggregated_output,
                ..
            } = &p.item
            else {
                return false;
            };
            if *id != task.native_task_id {
                return false;
            }
            if let Some(output) = aggregated_output {
                task.summary = Some(cap_task_text(output));
            }
            task.exit_code = *exit_code;
            task.status = if exit_code.is_some_and(|c| c != 0) {
                TaskStatus::Failed
            } else {
                TaskStatus::Completed
            };
            task.completed_at = Some(jiff::Timestamp::now());
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_app_server::{
        generated::servernotification::ThreadItem,
        view::{Event, event},
    };

    #[test]
    fn command_completion_settles_the_recorded_process() {
        let frames = include_str!("../../../codex_app_server/testdata/contracts/turn.jsonl");
        let mut task = None;
        for frame in frames
            .lines()
            .filter_map(|line| serde_json::from_str::<ServerNotification>(line).ok())
        {
            if let Event::ItemStarted(p) = event(&frame)
                && let ThreadItem::Variant6 {
                    id,
                    command,
                    process_id: Some(process),
                    ..
                } = &p.item
            {
                task=Some(update(serde_json::from_value(serde_json::json!({"itemId":id,"command":command,"processId":process,"cwd":"/tmp"})).unwrap()));
            }
            if let Some(t) = task.as_mut()
                && command_frame(t, &frame)
                && t.status == TaskStatus::Completed
            {
                assert_eq!(t.exit_code, Some(0));
                assert!(t.summary.as_deref().is_some_and(|text| text.contains("hi")));
                assert!(t.completed_at.is_some());
                return;
            }
        }
        panic!("missing command completion");
    }
}
