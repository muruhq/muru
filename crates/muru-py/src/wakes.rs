//! Waking the event loop from the link, without the GIL (section 6.6).
//!
//! What arrives for a request whose application waits in `receive()`, and
//! room for one that waits in `send()`, completes a future, which only the
//! loop's thread may do. A link thread that called into Python to schedule
//! that would wait for the GIL, and the rest of the link with it, for as
//! long as another thread kept it (issue 1488). It puts a [`Wake`] in a
//! queue here instead, and makes a descriptor that the loop watches
//! readable. The loop runs all that have gathered at once.

use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use pyo3::prelude::*;

/// What the event loop is to do for a request.
pub(crate) trait Wake: Send + Sync {
    /// Do it, on the loop's thread.
    fn run(&self, py: Python<'_>);
}

/// The wakes that wait for the event loop, called by the loop when its
/// descriptor is readable.
#[pyclass(frozen, module = "muru._native")]
pub struct Wakes {
    waiting: Mutex<Vec<Arc<dyn Wake>>>,
    /// Written to when the queue stops being empty.
    bell: UnixStream,
    /// The end the loop watches.
    heard: UnixStream,
}

impl Wakes {
    pub fn new() -> std::io::Result<Self> {
        let (bell, heard) = UnixStream::pair()?;
        bell.set_nonblocking(true)?;
        heard.set_nonblocking(true)?;

        Ok(Self {
            waiting: Mutex::new(Vec::new()),
            bell,
            heard,
        })
    }

    /// The descriptor for the loop to watch.
    pub fn descriptor(&self) -> RawFd {
        self.heard.as_raw_fd()
    }

    /// Have the loop run a wake. Called with or without the GIL.
    pub(crate) fn push(&self, wake: Arc<dyn Wake>) {
        self.push_all([wake]);
    }

    /// Have the loop run wakes, which it is told of once for all of them.
    pub(crate) fn push_all(&self, wakes: impl IntoIterator<Item = Arc<dyn Wake>>) {
        let first = {
            let mut waiting = self.waiting.lock().expect("wakes poisoned");
            let empty = waiting.is_empty();
            waiting.extend(wakes);
            empty && !waiting.is_empty()
        };

        // The loop takes the whole queue, so it has been told already of
        // one that was not empty. A full socket has told it too.

        if first {
            let _ = (&self.bell).write(&[1]);
        }
    }
}

#[pymethods]
impl Wakes {
    /// Run what waits, on the event loop.
    fn __call__(&self, py: Python<'_>) {
        // The descriptor is emptied before the queue: a wake put in between
        // the two makes it readable again, for nothing at worst.

        let _ = (&self.heard).read(&mut [0; 64]);
        let ready = std::mem::take(&mut *self.waiting.lock().expect("wakes poisoned"));

        for wake in ready {
            wake.run(py);
        }
    }
}
