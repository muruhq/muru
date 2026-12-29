//! The thread that starts ASGI requests (design specification section 6.6).
//!
//! Starting a request takes the GIL, which another thread may keep for as
//! long as the worker lives, so the link does not do it itself (issue 842).
//! It puts a [`Start`] in the queue here, and one thread starts all that
//! have gathered each time it has the GIL. That thread keeps its Python
//! thread state, where one of tokio's blocking pool would make and destroy
//! one for every request (issue 1503).

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pyo3::prelude::*;

use crate::asgi::{Asgi, Reply, Start};
use crate::wakes::Wake;

/// The most requests started before the thread lets go of the GIL.
const BATCH: usize = 16;

/// When the thread was there to start a request, and began to wait for the
/// GIL for it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ready {
    pub at: Instant,
    /// The same moment by the monotonic clock the edge reads too (section
    /// 5.3).
    pub mono_ns: u64,
}

impl Ready {
    fn now() -> Self {
        Self {
            at: Instant::now(),
            mono_ns: muru_proto::clock::monotonic_ns(),
        }
    }
}

/// What the thread is doing, for a request that is put in the queue.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Doing {
    /// Starting requests: a new one waits until it has done those.
    #[default]
    Starting,
    /// Sleeping until there is a request.
    Sleeping,
    /// Waiting for the GIL, for a new request as well.
    Attaching,
}

struct State<T> {
    waiting: VecDeque<(T, Option<Ready>)>,
    doing: Doing,
    closed: bool,
}

/// The requests that wait to be started. The queue is told what to do as a
/// wait for the GIL begins for one of them.
struct Queue<T> {
    state: Mutex<State<T>>,
    wake: Condvar,
    taken: fn(&T, Ready),
}

impl<T> Queue<T> {
    fn new(taken: fn(&T, Ready)) -> Self {
        Self {
            state: Mutex::new(State {
                waiting: VecDeque::new(),
                doing: Doing::default(),
                closed: false,
            }),
            wake: Condvar::new(),
            taken,
        }
    }

    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().expect("starts poisoned")
    }

    /// Add a request. It is dropped once the queue is closed.
    fn put(&self, item: T) {
        let mut state = self.state();

        if state.closed {
            return;
        }

        let ready = (state.doing == Doing::Attaching).then(|| {
            let ready = Ready::now();
            (self.taken)(&item, ready);
            ready
        });

        state.waiting.push_back((item, ready));

        // The lock is let go first, so that the thread woken does not find
        // it held and sleep again.

        let sleeping = state.doing == Doing::Sleeping;
        drop(state);

        if sleeping {
            self.wake.notify_one();
        }
    }

    /// Wait until there are requests, and begin the wait for the GIL for
    /// them. Returns false once the queue is closed and empty.
    fn wait(&self) -> bool {
        let mut state = self.state();

        while state.waiting.is_empty() {
            if state.closed {
                return false;
            }

            state.doing = Doing::Sleeping;
            state = self.wake.wait(state).expect("starts poisoned");
        }

        state.doing = Doing::Attaching;
        let now = Ready::now();

        for (item, ready) in &mut state.waiting {
            if ready.is_none() {
                (self.taken)(item, now);
                *ready = Some(now);
            }
        }

        true
    }

    /// The requests to start now that the thread has the GIL, the oldest
    /// first, each with when it began to wait for that.
    fn take(&self) -> Vec<(T, Ready)> {
        let mut state = self.state();
        state.doing = Doing::Starting;
        let most = state.waiting.len().min(BATCH);

        state
            .waiting
            .drain(..most)
            .map(|(item, ready)| (item, ready.unwrap_or_else(Ready::now)))
            .collect()
    }

    fn close(&self) {
        self.state().closed = true;
        self.wake.notify_all();
    }
}

/// The requests waiting to be started on the worker's event loop, and the
/// thread that starts them.
pub struct Starts {
    queue: Arc<Queue<Start>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Starts {
    /// Start the thread.
    pub fn new() -> std::io::Result<Self> {
        let queue = Arc::new(Queue::new(|start: &Start, ready| {
            start.request.timing.taken(ready.mono_ns);
        }));
        let served = Arc::clone(&queue);
        let thread = std::thread::Builder::new()
            .name("muru-start".to_owned())
            .spawn(move || serve(&served))?;

        Ok(Self {
            queue,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Have the thread start a request. Its reply is dropped unanswered once
    /// the worker is stopping.
    pub(crate) fn put(&self, start: Start) {
        self.queue.put(start);
    }

    /// Start what is waiting and nothing more, and wait for the thread to
    /// end, until `deadline`. Must be called with the interpreter detached,
    /// since the thread needs it. A thread that cannot have it is left to
    /// end with the process.
    pub fn stop(&self, deadline: Instant) {
        self.queue.close();
        let Some(thread) = self.thread.lock().expect("starts poisoned").take() else {
            return;
        };

        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }

        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

impl Drop for Starts {
    /// Let the thread end.
    fn drop(&mut self) {
        self.queue.close();
    }
}

/// Start requests until the queue is closed.
fn serve(queue: &Queue<Start>) {
    crate::pool::name_this_thread("muru-start");

    Python::attach(|py| {
        let mut answers: Vec<(Reply, _)> = Vec::new();

        loop {
            // The requests' tasks on the link go on without the GIL, so they
            // are answered once this thread has let go of it.

            let waiting = py.detach(|| {
                for (reply, answer) in answers.drain(..) {
                    let _ = reply.send(answer);
                }

                queue.wait()
            });

            if !waiting {
                return;
            }

            let attached = Instant::now();
            let mut wakes: Vec<Arc<dyn Wake>> = Vec::new();
            let mut shared = None;

            for (Start { request, reply }, ready) in queue.take() {
                shared.get_or_insert_with(|| Arc::clone(&request.shared));
                let waited = attached.saturating_duration_since(ready.at);

                // A panic is the end of its own request and no other.

                let started = catch_unwind(AssertUnwindSafe(|| request.start(py, ready, waited)))
                    .unwrap_or_else(|_| Err("a panic".to_owned()));

                answers.push((
                    reply,
                    started.map(|started| {
                        let channel = started.channel(py);
                        wakes.push(Arc::new(started));
                        channel
                    }),
                ));
            }

            // The loop is told of them together, as this thread is about to
            // let go of the GIL, which it needs.

            if let Some(Asgi { wakes: queue, .. }) = shared.as_ref().and_then(|s| s.asgi.as_ref()) {
                queue.get().push_all(wakes);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    const LONG: Duration = Duration::from_secs(20);

    fn numbers(taken: Vec<(usize, Ready)>) -> Vec<usize> {
        taken.into_iter().map(|(number, _)| number).collect()
    }

    #[test]
    fn requests_are_started_in_order_and_a_batch_at_a_time() {
        let queue = Queue::new(|_: &usize, _| {});

        for number in 0..BATCH + 2 {
            queue.put(number);
        }

        assert!(queue.wait());
        assert_eq!(numbers(queue.take()), (0..BATCH).collect::<Vec<_>>());
        assert!(queue.wait());
        assert_eq!(numbers(queue.take()), [BATCH, BATCH + 1]);
    }

    #[test]
    fn a_request_waits_for_the_gil_from_when_the_thread_does() {
        static TAKEN: AtomicUsize = AtomicUsize::new(0);

        let queue = Queue::new(|_: &usize, _| {
            TAKEN.fetch_add(1, Ordering::Relaxed);
        });

        // Nobody waits for the GIL for one that is only in the queue.

        queue.put(1);
        assert_eq!(TAKEN.load(Ordering::Relaxed), 0);
        assert!(queue.wait());
        assert_eq!(TAKEN.load(Ordering::Relaxed), 1);

        // One that comes during the wait waits from then on.

        let before = Instant::now();
        queue.put(2);
        assert_eq!(TAKEN.load(Ordering::Relaxed), 2);
        let taken = queue.take();
        assert!(taken[0].1.at <= before && before <= taken[1].1.at);

        // One that comes while others are started waits for the thread.

        queue.put(3);
        assert_eq!(TAKEN.load(Ordering::Relaxed), 2);
        assert!(queue.wait());
        assert_eq!(TAKEN.load(Ordering::Relaxed), 3);
        assert_eq!(numbers(queue.take()), [3]);
    }

    #[test]
    fn a_request_wakes_the_thread_and_closing_ends_it() {
        let queue = Arc::new(Queue::new(|_: &usize, _| {}));
        let (told, served) = mpsc::channel();
        let thread = thread::spawn({
            let queue = Arc::clone(&queue);

            move || {
                while queue.wait() {
                    for number in numbers(queue.take()) {
                        told.send(number).unwrap();
                    }
                }
            }
        });

        for number in 0..100 {
            queue.put(number);
            assert_eq!(served.recv_timeout(LONG), Ok(number));
        }

        // What is waiting is served, and nothing after.

        queue.close();
        thread.join().unwrap();
        queue.put(100);
        assert!(!queue.wait());
    }
}
