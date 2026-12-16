use futures::{FutureExt as _, future::BoxFuture};
use providers::questions::{AskHandler, AskReply, AskRequest};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// An `AskHandler` that answers every question with `reply` after `delay` and keeps what it saw.
#[derive(Debug)]
pub struct Reply {
    reply: AskReply,
    delay: Duration,
    pub seen: Mutex<Vec<AskRequest>>,
}

impl Reply {
    pub fn new(reply: AskReply) -> Arc<Self> {
        Self::after(reply, Duration::ZERO)
    }

    pub fn after(reply: AskReply, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            reply,
            delay,
            seen: Mutex::default(),
        })
    }
}

impl AskHandler for Reply {
    fn ask(&self, request: AskRequest) -> BoxFuture<'static, AskReply> {
        self.seen.lock().unwrap().push(request);
        let (reply, delay) = (self.reply.clone(), self.delay);
        async move {
            tokio::time::sleep(delay).await;
            reply
        }
        .boxed()
    }
}
