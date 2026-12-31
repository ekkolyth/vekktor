use super::*;
use futures::channel::mpsc;
use std::collections::HashMap;

type Sender = mpsc::UnboundedSender<claude_agent_sdk::Result<Message>>;

#[derive(Default)]
pub(super) struct Routes {
    current: Option<Sender>,
    background: HashMap<String, Sender>,
    ended: bool,
}

impl Routes {
    pub fn start(mut messages: Messages) -> Arc<Mutex<Self>> {
        let routes = Arc::new(Mutex::new(Self::default()));
        let reader = routes.clone();
        tokio::spawn(async move {
            while let Some(frame) = messages.next().await {
                reader.lock().expect("Claude routes").dispatch(frame);
            }
            let mut routes = reader.lock().expect("Claude routes");
            routes.current = None;
            routes.background.clear();
            routes.ended = true;
        });
        routes
    }

    pub fn subscribe(&mut self) -> Messages {
        let (tx, rx) = mpsc::unbounded();
        if !self.ended {
            self.current = Some(tx);
        }
        rx.boxed()
    }

    pub fn detach(&mut self, ids: impl Iterator<Item = String>) {
        if let Some(tx) = self.current.take() {
            for id in ids {
                self.background.insert(id, tx.clone());
            }
        }
    }

    fn dispatch(&mut self, mut frame: claude_agent_sdk::Result<Message>) {
        self.background.retain(|_, tx| !tx.is_closed());
        let id = match &mut frame {
            Ok(Message::System(system)) => match system {
                SystemMessage::TaskProgress(t) => Some(&t.task_id),
                SystemMessage::TaskNotification(t) => Some(&t.task_id),
                SystemMessage::TaskUpdated(t) => Some(&t.task_id),
                SystemMessage::TaskStarted(t) => Some(&t.task_id),
                SystemMessage::BackgroundTasksChanged(t) => {
                    t.tasks
                        .retain(|task| !self.background.contains_key(&task.task_id));
                    None
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(target) = id
            .and_then(|id| self.background.get(id))
            .or(self.current.as_ref())
        {
            let _ = target.unbounded_send(frame);
        }
    }
}
