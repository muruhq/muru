//! Memory the edge has freed, given back to the system (issue 1557).
//!
//! glibc keeps what is freed in the middle of its heaps, for as long as
//! anything after it is in use. That is right for memory that is soon wanted
//! again, and not for the buffers of large messages on connections that have
//! gone quiet.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long after it is asked for a pass is made, and so the least time
/// between two of them. What is freed meanwhile goes back in the same pass.
const WAIT: Duration = Duration::from_secs(5);

/// A pass has been asked for and has not begun.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Have the memory that has been freed given back to the system, soon.
pub(crate) fn give_back() {
    if cfg!(not(all(target_os = "linux", target_env = "gnu")))
        || ASKED.swap(true, Ordering::Relaxed)
    {
        return;
    }

    tokio::spawn(async {
        tokio::time::sleep(WAIT).await;
        ASKED.store(false, Ordering::Relaxed);
        let _ = tokio::task::spawn_blocking(trim).await;
    });
}

/// One pass over every heap of the process.
fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let started = std::time::Instant::now();

        // SAFETY: malloc_trim takes no pointer and may be called from any
        // thread: it holds each heap's own lock while it looks at it.

        let gave = unsafe { libc::malloc_trim(0) } != 0;
        tracing::debug!(gave, took = ?started.elapsed(), "gave freed memory back to the system");
    }
}
