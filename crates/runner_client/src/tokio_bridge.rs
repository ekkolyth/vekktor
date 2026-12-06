use std::future::Future;

use gpui_kit::{App, AppContext as _, Global, Task};
pub use tokio::task::JoinError;

/// Two worker threads, matching Zed: the app already runs GPUI's own executors.
pub fn init(cx: &mut App) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Failed to initialize Tokio");
    let handle = runtime.handle().clone();
    cx.set_global(GlobalTokio {
        owned_runtime: Some(runtime),
        handle,
    });
}

struct GlobalTokio {
    owned_runtime: Option<tokio::runtime::Runtime>,
    handle: tokio::runtime::Handle,
}

impl Global for GlobalTokio {}

impl Drop for GlobalTokio {
    fn drop(&mut self) {
        if let Some(runtime) = self.owned_runtime.take() {
            runtime.shutdown_background();
        }
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The tokio task is aborted when the returned GPUI task is dropped.
pub fn spawn<F>(cx: &App, f: F) -> Task<Result<F::Output, JoinError>>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let join_handle = cx.global::<GlobalTokio>().handle.spawn(f);
    let abort = AbortOnDrop(join_handle.abort_handle());
    cx.background_spawn(async move {
        let result = join_handle.await;
        drop(abort);
        result
    })
}

pub fn handle(cx: &App) -> tokio::runtime::Handle {
    cx.global::<GlobalTokio>().handle.clone()
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    async fn spawn_runs_inside_tokio(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(super::init);
        let task = cx.update(|cx| {
            super::spawn(cx, async {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                tokio::runtime::Handle::current().metrics().num_workers()
            })
        });
        assert_eq!(task.await.unwrap(), 2);
    }

    #[gpui_kit::test]
    async fn dropping_the_task_aborts_the_tokio_future(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(super::init);
        let (tx, rx) = futures::channel::oneshot::channel::<()>();
        let task = cx.update(|cx| {
            super::spawn(cx, async move {
                let _tx = tx;
                std::future::pending::<()>().await
            })
        });
        drop(task);
        assert!(
            rx.await.is_err(),
            "sender must drop when the tokio task is aborted"
        );
    }
}
