//! The queue a pool's threads take their work from (section 6.5).

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};

/// Items in the order they were put in, for several threads to take from.
///
/// An item put in wakes one waiting thread and no other. A channel behind a
/// mutex, which the standard library's single receiver needs for this, wakes
/// two: the thread that takes the item, and the one that then takes the
/// mutex from it to wait on the channel in its place (issue 1486).
#[derive(Debug)]
pub(crate) struct Queue<T> {
    state: Mutex<State<T>>,
    ready: Condvar,
}

#[derive(Debug)]
struct State<T> {
    items: VecDeque<T>,
    closed: bool,
}

impl<T> Queue<T> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                items: VecDeque::new(),
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().expect("queue poisoned")
    }

    /// Add an item for the next idle thread. Returns false, and drops the
    /// item, once the queue is closed.
    pub fn put(&self, item: T) -> bool {
        let mut state = self.state();

        if state.closed {
            return false;
        }

        // The lock is let go first, so that the thread woken does not find
        // it held and sleep again.

        state.items.push_back(item);
        drop(state);
        self.ready.notify_one();
        true
    }

    /// Take the oldest item, waiting for one. Returns None once the queue
    /// is closed and what was in it has been taken.
    pub fn take(&self) -> Option<T> {
        let mut state = self.state();

        loop {
            if let Some(item) = state.items.pop_front() {
                return Some(item);
            }

            if state.closed {
                return None;
            }

            state = self.ready.wait(state).expect("queue poisoned");
        }
    }

    /// Take no more items. Those already in the queue are still given out.
    pub fn close(&self) {
        self.state().closed = true;
        self.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::Duration;

    use super::Queue;

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn items_come_out_in_the_order_they_went_in() {
        let queue = Queue::new();

        for number in 0..5 {
            assert!(queue.put(number));
        }

        let taken: Vec<_> = (0..5).map(|_| queue.take()).collect();
        assert_eq!(taken, (0..5).map(Some).collect::<Vec<_>>());
    }

    #[test]
    fn a_closed_queue_gives_out_what_it_holds_and_takes_no_more() {
        let queue = Queue::new();
        assert!(queue.put("held"));
        queue.close();
        assert!(!queue.put("late"));
        assert_eq!(queue.take(), Some("held"));
        assert_eq!(queue.take(), None);
        assert_eq!(queue.take(), None);
    }

    #[test]
    fn closing_ends_every_thread_that_waits() {
        let queue = Arc::new(Queue::<()>::new());
        let (ended, seen) = mpsc::channel();

        for _ in 0..4 {
            let queue = Arc::clone(&queue);
            let ended = ended.clone();
            thread::spawn(move || ended.send(queue.take()));
        }

        queue.close();

        for _ in 0..4 {
            assert_eq!(seen.recv_timeout(LONG), Ok(None));
        }
    }

    #[test]
    fn several_threads_take_every_item_once() {
        let queue = Arc::new(Queue::new());
        let (taken, seen) = mpsc::channel();

        for _ in 0..4 {
            let queue = Arc::clone(&queue);
            let taken = taken.clone();

            thread::spawn(move || {
                while let Some(item) = queue.take() {
                    taken.send(item).expect("the test ended first");
                }
            });
        }

        drop(taken);

        for number in 0..10_000 {
            assert!(queue.put(number));
        }

        queue.close();

        let mut all = Vec::new();

        while let Ok(item) = seen.recv_timeout(LONG) {
            all.push(item);
        }

        all.sort_unstable();
        assert_eq!(all, (0..10_000).collect::<Vec<_>>());
    }
}
