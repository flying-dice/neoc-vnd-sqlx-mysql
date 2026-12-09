//! The runtime under every call: the one place this module waits.
//!
//! A native module is built without mlua's `async` and `send` (module mode refuses both), so a call cannot yield the
//! script's coroutine as the linked `vnd:sqlx_mysql` did, and the module links its own tokio, which has no reactor
//! in neoc's threads. A call therefore **blocks the calling thread until the server answers or sqlx's own limit
//! passes** (connecting and waiting for a free connection of the pool give up after 30 seconds). The pools' background
//! tasks run on two worker threads of this runtime (`neoc-sqlx-mysql`), started on the first `open` and kept for
//! the life of the process.

use std::sync::OnceLock;

use tokio::runtime::{Builder, Runtime};

/// The module's runtime, built on the first call.
pub(crate) fn runtime() -> Result<&'static Runtime, String> {
    static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
    started(&RUNTIME, start)
}

/// The runtime two worker threads drive.
fn start() -> std::io::Result<Runtime> {
    Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("neoc-sqlx-mysql")
        .enable_all()
        .build()
}

/// What `start` made the first time it was asked for: the runtime, or the reason it could not start (a refusal that is
/// kept: the module does not try again).
pub(crate) fn started(
    cell: &'static OnceLock<Result<Runtime, String>>,
    start: fn() -> std::io::Result<Runtime>,
) -> Result<&'static Runtime, String> {
    cell.get_or_init(|| start().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|reason| format!("the database runtime could not start: {reason}"))
}

#[cfg(all(test, not(feature = "module")))]
#[path = "runtime_tests.rs"]
mod tests;
