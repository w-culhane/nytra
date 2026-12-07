//! Shared Tokio runtime for background tasks (Subsonic HTTP, keyring, MPRIS,
//! offline sync, cover decoding, and desktop theme watching).

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::{Handle, Runtime};

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Initializes (if needed) and returns the shared multi-threaded Tokio runtime.
pub fn init() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("nytra-tokio")
            .build()
            .expect("tokio runtime")
    })
}

pub fn handle() -> &'static Handle {
    init().handle()
}

pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle().spawn(fut)
}
