//! One tokio runtime for hop I/O. Never `block_on` on the NSH engine thread.

use std::sync::LazyLock;

use nsh_core::prelude::*;

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("stackchan-link")
        .build()
        .expect("tokio runtime")
});

pub fn runtime() -> &'static tokio::runtime::Runtime {
    &RUNTIME
}

/// Run `work` on the hop runtime and await it as an NSH Promise.
pub async fn on_link<T, F>(work: F) -> Result<T, JsError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, JsError>> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    runtime().spawn(async move {
        let _ = tx.send(work.await);
    });
    match rx.await {
        Ok(result) => result,
        Err(_) => Err(crate::session::hop_err("device")),
    }
}
