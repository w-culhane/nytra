//! Shared Tokio runtime for background tasks (Subsonic HTTP, keyring, MPRIS,
//! offline sync, cover decoding, and desktop theme watching).

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::{Handle, Runtime};

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
type LocalJob = Box<dyn FnOnce() + Send + 'static>;
static LOCAL_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<LocalJob>> = OnceLock::new();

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

/// Spawns a `!Send` task (such as playlist mutations holding form serializers)
/// on a dedicated single-threaded Tokio `LocalSet`.
pub fn spawn_local<F, Fut>(make: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + 'static,
{
    let tx = LOCAL_TX.get_or_init(|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<LocalJob>();
        std::thread::Builder::new()
            .name("nytra-local-tokio".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("local tokio runtime");
                let local = tokio::task::LocalSet::new();
                rt.block_on(local.run_until(async move {
                    while let Some(job) = rx.recv().await {
                        job();
                    }
                }));
            })
            .expect("spawn local tokio thread");
        tx
    });
    let _ = tx.send(Box::new(move || {
        tokio::task::spawn_local(make());
    }));
}
