use crate::{
    ProcessIdentity, Prompt, Provider, ProviderEvent, Session, SessionConfig,
    questions::{AskReply, AskRequest},
};
use futures::{
    FutureExt as _, StreamExt as _,
    future::{self, BoxFuture},
    stream::{self, BoxStream},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::Notify;

enum Script {
    Events(Vec<ProviderEvent>),
    UntilInterrupt {
        notify: Arc<Notify>,
        before: Vec<ProviderEvent>,
        after: Vec<ProviderEvent>,
    },
    UntilSteer {
        before: Vec<ProviderEvent>,
        after: Vec<ProviderEvent>,
    },
    Ask {
        before: Vec<ProviderEvent>,
        request: AskRequest,
        after: Vec<ProviderEvent>,
    },
    AskAfterInterrupt {
        request: AskRequest,
        after: Vec<ProviderEvent>,
    },
    FromPrompt(Box<dyn FnOnce(&Prompt) -> Vec<ProviderEvent> + Send>),
}

#[derive(Default)]
struct State {
    scripts: VecDeque<Script>,
    open_failure: Option<String>,
    retire: bool,
    process_group_id: Option<ProcessIdentity>,
    sends: Vec<Prompt>,
    steers: Vec<Prompt>,
    refused_steers: usize,
    asks: Vec<AskReply>,
    opened: Vec<SessionConfig>,
    interrupts: usize,
    closed: usize,
}

/// A provider that plays scripted events, for the tests of whatever drives a session.
pub struct FakeProvider {
    kind: protocol::Provider,
    state: Arc<Mutex<State>>,
}

impl FakeProvider {
    pub fn new(kind: protocol::Provider) -> Arc<Self> {
        Arc::new(Self {
            kind,
            state: Arc::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("fake provider lock")
    }

    /// The events of the next `send`; a send with no script yields `Completed`.
    pub fn script(&self, events: Vec<ProviderEvent>) {
        self.state().scripts.push_back(Script::Events(events));
    }

    /// Emits `after` when interrupted or when the caller releases the stream.
    pub fn script_until_interrupt(
        &self,
        before: Vec<ProviderEvent>,
        after: Vec<ProviderEvent>,
    ) -> Arc<Notify> {
        let notify = Arc::new(Notify::new());
        self.state().scripts.push_back(Script::UntilInterrupt {
            before,
            after,
            notify: notify.clone(),
        });
        notify
    }

    /// Emits `before`, holds the stream open until `steer()`, then emits `after`.
    pub fn script_until_steer(&self, before: Vec<ProviderEvent>, after: Vec<ProviderEvent>) {
        self.state()
            .scripts
            .push_back(Script::UntilSteer { before, after });
    }

    /// Emits `before`, asks the prompt's handler `request` (`Expired` when it has none), records
    /// the reply, then emits `after`.
    pub fn script_ask(
        &self,
        before: Vec<ProviderEvent>,
        request: AskRequest,
        after: Vec<ProviderEvent>,
    ) {
        self.state().scripts.push_back(Script::Ask {
            before,
            request,
            after,
        });
    }

    /// Holds the stream open until `interrupt()`, then asks the prompt's handler `request`
    /// (`Expired` when it has none), records the reply, and emits `after`.
    pub fn script_ask_after_interrupt(&self, request: AskRequest, after: Vec<ProviderEvent>) {
        self.state()
            .scripts
            .push_back(Script::AskAfterInterrupt { request, after });
    }

    /// The replies to the questions the scripts asked, oldest first.
    pub fn asks(&self) -> Vec<AskReply> {
        self.state().asks.clone()
    }

    /// The next `steer` fails; the prompt is still recorded.
    pub fn refuse_next_steer(&self) {
        self.state().refused_steers += 1;
    }

    /// The prompts written into a running turn, oldest first.
    pub fn steers(&self) -> Vec<Prompt> {
        self.state().steers.clone()
    }

    /// The events of the next `send`, built from its prompt, for events that carry ids the
    /// daemon chooses per turn (a checklist update's writer).
    pub fn script_from(&self, events: impl FnOnce(&Prompt) -> Vec<ProviderEvent> + Send + 'static) {
        self.state()
            .scripts
            .push_back(Script::FromPrompt(Box::new(events)));
    }

    /// The next `open` fails with `message`.
    pub fn fail_open(&self, message: &str) {
        self.state().open_failure = Some(message.to_owned());
    }

    /// Every session of this provider reports `id` from `process_group_id()`.
    pub fn set_process_group_id(&self, id: Option<ProcessIdentity>) {
        self.state().process_group_id = id;
    }

    /// The next `send` on any session leaves that session no longer reusable.
    pub fn retire_next(&self) {
        self.state().retire = true;
    }

    pub fn sends(&self) -> Vec<Prompt> {
        self.state().sends.clone()
    }

    pub fn opened(&self) -> Vec<SessionConfig> {
        self.state().opened.clone()
    }

    pub fn interrupts(&self) -> usize {
        self.state().interrupts
    }

    /// Counted when `close()` is called, before the returned future runs.
    pub fn closed(&self) -> usize {
        self.state().closed
    }
}

impl Provider for FakeProvider {
    fn kind(&self) -> protocol::Provider {
        self.kind
    }

    fn open(&self, config: SessionConfig) -> BoxFuture<'static, anyhow::Result<Box<dyn Session>>> {
        let mut state = self.state();
        let opened = match state.open_failure.take() {
            Some(message) => Err(anyhow::anyhow!(message)),
            None => {
                state.opened.push(config);
                Ok(Box::new(FakeSession {
                    state: Arc::clone(&self.state),
                    reusable: true,
                    interrupt: None,
                    steer: None,
                }) as Box<dyn Session>)
            }
        };
        future::ready(opened).boxed()
    }
}

struct FakeSession {
    state: Arc<Mutex<State>>,
    reusable: bool,
    /// fired by `interrupt()` for the stream a `script_until_interrupt` script opened
    interrupt: Option<Arc<Notify>>,
    /// fired by `steer()` for the stream a `script_until_steer` script opened
    steer: Option<Arc<Notify>>,
}

impl FakeSession {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("fake provider lock")
    }
}

impl Session for FakeSession {
    fn send(
        &mut self,
        prompt: Prompt,
    ) -> BoxFuture<'_, anyhow::Result<BoxStream<'static, ProviderEvent>>> {
        let mut state = self.state();
        state.sends.push(prompt.clone());
        let retire = std::mem::take(&mut state.retire);
        let script = state.scripts.pop_front();
        drop(state);
        if retire {
            self.reusable = false;
        }
        let events = match script {
            None => stream::iter([ProviderEvent::Completed]).boxed(),
            Some(Script::Events(events)) => stream::iter(events).boxed(),
            Some(Script::UntilSteer { before, after }) => {
                let notify = Arc::new(Notify::new());
                self.steer = Some(Arc::clone(&notify));
                let held = stream::once(async move {
                    notify.notified().await;
                    stream::iter(after)
                })
                .flatten();
                stream::iter(before).chain(held).boxed()
            }
            Some(Script::Ask {
                before,
                request,
                after,
            }) => {
                let handler = prompt.questions.clone();
                let state = Arc::clone(&self.state);
                let asked = stream::once(async move {
                    let reply = match handler {
                        Some(handler) => handler.ask(request).await,
                        None => AskReply::Expired,
                    };
                    state.lock().expect("fake provider lock").asks.push(reply);
                    stream::iter(after)
                })
                .flatten();
                stream::iter(before).chain(asked).boxed()
            }
            Some(Script::AskAfterInterrupt { request, after }) => {
                let notify = Arc::new(Notify::new());
                self.interrupt = Some(Arc::clone(&notify));
                let handler = prompt.questions.clone();
                let state = Arc::clone(&self.state);
                stream::once(async move {
                    notify.notified().await;
                    let reply = match handler {
                        Some(handler) => handler.ask(request).await,
                        None => AskReply::Expired,
                    };
                    state.lock().expect("fake provider lock").asks.push(reply);
                    stream::iter(after)
                })
                .flatten()
                .boxed()
            }
            Some(Script::FromPrompt(events)) => stream::iter(events(&prompt)).boxed(),
            Some(Script::UntilInterrupt {
                before,
                after,
                notify,
            }) => {
                self.interrupt = Some(Arc::clone(&notify));
                let held = stream::once(async move {
                    notify.notified().await;
                    stream::iter(after)
                })
                .flatten();
                stream::iter(before).chain(held).boxed()
            }
        };
        future::ready(Ok(events)).boxed()
    }

    fn task_control(&self) -> crate::StopTasks {
        let state = self.state.clone();
        let interrupt = self.interrupt.clone();
        Box::new(move |_| {
            state.lock().expect("fake state lock").interrupts += 1;
            if let Some(notify) = &interrupt {
                notify.notify_one();
            }
            future::ready(Ok(())).boxed()
        })
    }

    fn interrupt(&mut self) -> BoxFuture<'_, anyhow::Result<()>> {
        self.state().interrupts += 1;
        if let Some(notify) = &self.interrupt {
            notify.notify_one();
        }
        future::ready(Ok(())).boxed()
    }

    fn steer(&mut self, prompt: Prompt) -> BoxFuture<'_, anyhow::Result<()>> {
        {
            let mut state = self.state();
            state.steers.push(prompt);
            if state.refused_steers > 0 {
                state.refused_steers -= 1;
                return future::ready(Err(anyhow::anyhow!("steer refused"))).boxed();
            }
        }
        if let Some(notify) = &self.steer {
            notify.notify_one();
        }
        future::ready(Ok(())).boxed()
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        self.state().closed += 1;
        future::ready(()).boxed()
    }

    fn is_reusable(&self) -> bool {
        self.reusable
    }

    fn process_group_id(&self) -> Option<ProcessIdentity> {
        self.state().process_group_id.clone()
    }
}
