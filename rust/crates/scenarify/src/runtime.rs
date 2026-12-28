use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::LazyLock;

use futures_util::FutureExt;
use tokio::runtime::{Builder, Handle, Runtime};

use crate::error::{Result, panic_message};

/// One runtime for the whole test process. With a runtime per test, whatever a shared fixture runs in the background
/// would stop when the test that started it ends.
static RUNTIME: LazyLock<Runtime> =
    LazyLock::new(|| Builder::new_multi_thread().enable_all().thread_name("scenarify").build().expect("a tokio runtime"));

/// Runs a future to its end on Scenarify's own runtime. Use it to call async helpers from a plain `#[test]`.
///
/// # Panics
/// When called from async code; await the future there instead.
#[track_caller]
pub fn block_on<F: Future>(future: F) -> F::Output {
    assert!(
        Handle::try_current().is_err(),
        "this blocks, so it cannot run inside async code: use a plain #[test] instead of #[tokio::test], or .run_async()"
    );
    RUNTIME.block_on(future)
}

/// Runs a future on Scenarify's runtime from any other.
pub(crate) async fn on_runtime<T: Send + 'static>(future: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    match RUNTIME.spawn(future).await {
        Ok(result) => result,
        Err(e) => Err(e.try_into_panic().map_or_else(|e| e.to_string().into(), |payload| panic_message(payload.as_ref()))),
    }
}

/// Turns a panic, such as a failed `assert_eq!`, into an error.
pub(crate) async fn catch<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    AssertUnwindSafe(future).catch_unwind().await.unwrap_or_else(|payload| Err(panic_message(payload.as_ref())))
}
