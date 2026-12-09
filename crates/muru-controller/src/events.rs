//! The event stream (design specification section 11.5): every state
//! change is stored and broadcast to watchers.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use futures::Stream;
use tokio::sync::broadcast;

use crate::model::Event;
use crate::store::{Store, StoreError};

/// Records events in the store and hands them to watchers.
#[derive(Clone)]
pub struct Events {
    store: Arc<Store>,
    sender: broadcast::Sender<Event>,
    /// Held from an event's insert, which gives it its sequence, to its
    /// send, so watchers receive events in sequence order (issue 1126):
    /// one inserted later never overtakes another to a watcher, which
    /// would drop the earlier as sent.
    order: Arc<Mutex<()>>,
}

impl Events {
    /// Events are kept for watchers up to this far behind.
    const BACKLOG: usize = 256;

    /// Create the stream over a store.
    pub fn new(store: Arc<Store>) -> Self {
        let (sender, _) = broadcast::channel(Self::BACKLOG);

        Self {
            store,
            sender,
            order: Arc::new(Mutex::new(())),
        }
    }

    /// Record an event and tell the watchers. A store failure is logged,
    /// since an event must never stop the action it describes.
    pub fn emit(&self, kind: &str, subject: &str, level: &'static str, message: &str) {
        self.emit_at(kind, subject, level, message, None);
    }

    /// Record an event that happened at `time_unix_ms`, or now when none
    /// is given, and tell the watchers: an event a host held while no
    /// daemon was connected carries the time it was raised (section
    /// 11.5). A time ahead of the clock is taken as now.
    pub fn emit_at(
        &self,
        kind: &str,
        subject: &str,
        level: &'static str,
        message: &str,
        time_unix_ms: Option<u64>,
    ) {
        let appended = self.in_order(|| {
            self.store
                .append_event_at(kind, subject, level, message, time_unix_ms)
                .map(Some)
        });

        match appended {
            Ok(Some(event)) => log(&event),
            Ok(None) => {}
            Err(error) => tracing::error!(%error, "recording an event failed"),
        }
    }

    /// Record an event a release's host raised and numbered, and tell
    /// the watchers, unless it is recorded already (section 11.5, issue
    /// 982). Returns whether it was new, or none when the store failed,
    /// in which case the host is not told the event is recorded.
    pub fn emit_from_host(&self, raised: &crate::store::HostEvent<'_>) -> Option<bool> {
        let appended = self.in_order(|| self.store.append_host_event(raised));

        match appended {
            Ok(Some(event)) => {
                log(&event);
                Some(true)
            }
            Ok(None) => Some(false),
            Err(error) => {
                tracing::error!(%error, "recording an event failed");
                None
            }
        }
    }

    /// Record that the sink named was so far behind that events after
    /// its cursor were removed before it took them (issue 1256), as an
    /// `events.sink.lost` warning whose message `describe` makes of the
    /// first and last numbers lost, and tell the watchers. Nothing is
    /// recorded when nothing after the cursor has gone.
    pub fn emit_sink_lost(&self, sink: &str, describe: impl FnOnce(u64, u64) -> String) {
        match self.in_order(|| self.store.append_sink_lost(sink, describe)) {
            Ok(Some(event)) => log(&event),
            Ok(None) => {}
            Err(error) => tracing::error!(%error, "recording an event failed"),
        }
    }

    /// Record an event with `append` and hand what it recorded to the
    /// watchers, both under the order lock.
    fn in_order(
        &self,
        append: impl FnOnce() -> Result<Option<Event>, StoreError>,
    ) -> Result<Option<Event>, StoreError> {
        let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        let appended = append()?;

        if let Some(event) = &appended {
            let _ = self.sender.send(event.clone());
        }

        Ok(appended)
    }

    /// Watch for new events from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.sender.subscribe()
    }

    /// The events after a sequence number, then each as it is recorded:
    /// every stored one, read a page at a time until caught up, or with
    /// `last` only the newest that many of them. A watcher that falls
    /// behind the live events reads the store again from where it was,
    /// so it misses none that are kept. When events after a sequence
    /// number above 0 are past retention (issue 1256), the watch sends
    /// [`past_retention`] in their place before the oldest kept.
    pub fn watch(
        &self,
        after: u64,
        last: usize,
    ) -> impl Stream<Item = Result<Event, StoreError>> + Send + 'static {
        // Subscribe first, then read the store, so nothing recorded
        // between the two is missed; an event in both is sent once, by
        // its sequence.

        let feed = Feed {
            store: Arc::clone(&self.store),
            live: self.sender.subscribe(),
            after,
            last,
            pending: VecDeque::new(),
            reading: true,
            failed: false,
        };

        futures::stream::unfold(feed, Feed::next)
    }
}

/// What a watcher is sent in place of the events from `first` to `last`,
/// which it asked for and retention has removed (issue 1256): a warning
/// of type `events.past_retention` that is in no store, numbered `last`,
/// so a watcher that goes on from its number goes on from the oldest
/// kept.
pub fn past_retention(first: u64, last: u64) -> Event {
    Event {
        sequence: last,
        time_unix_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64),
        kind: "events.past_retention".to_owned(),
        subject: "events".to_owned(),
        level: "warning",
        message: past_retention_message(first, last),
    }
}

/// What a reader is told of the events from `first` to `last` that it
/// asked for and are no longer kept.
pub fn past_retention_message(first: u64, last: u64) -> String {
    if first == last {
        format!(
            "event {first} is past retention and was removed: the oldest kept is {}",
            last + 1
        )
    } else {
        format!(
            "events {first} to {last} are past retention and were removed: the oldest kept is {}",
            last + 1
        )
    }
}

/// Log an event that has been recorded.
fn log(event: &Event) {
    let subject = &event.subject;
    let message = &event.message;

    match event.level {
        "error" => tracing::error!(%subject, "{message}"),
        "warning" => tracing::warn!(%subject, "{message}"),
        _ => tracing::info!(%subject, "{message}"),
    }
}

/// Where a watcher is: the last sequence sent, and whether it reads the
/// store or the live events.
struct Feed {
    store: Arc<Store>,
    live: broadcast::Receiver<Event>,
    after: u64,
    last: usize,
    pending: VecDeque<Event>,
    reading: bool,
    failed: bool,
}

impl Feed {
    /// How many stored events are read at a time.
    const PAGE: usize = 1000;

    /// The next event to send, and the feed to go on from.
    async fn next(mut self) -> Option<(Result<Event, StoreError>, Self)> {
        loop {
            if self.failed {
                return None;
            }

            if let Some(event) = self.pending.pop_front() {
                self.after = event.sequence;
                return Some((Ok(event), self));
            }

            // The store is read until a page comes back empty, the first
            // read the newest `last` when that many were asked for.

            if self.reading {
                // Asked to go on from a number whose successors have
                // been removed, the watcher is told before anything else.

                if self.after > 0 {
                    match self.store.events_removed_after(self.after) {
                        Ok(Some((first, last))) => {
                            self.after = last;
                            return Some((Ok(past_retention(first, last)), self));
                        }
                        Ok(None) => {}
                        Err(error) => {
                            self.failed = true;
                            return Some((Err(error), self));
                        }
                    }
                }

                let page = match std::mem::take(&mut self.last) {
                    0 => self.store.events_after(self.after, Self::PAGE),
                    last => self.store.events_latest(self.after, last),
                };

                match page {
                    Ok(page) if page.is_empty() => self.reading = false,
                    Ok(page) => self.pending.extend(page),
                    Err(error) => {
                        self.failed = true;
                        return Some((Err(error), self));
                    }
                }

                continue;
            }

            match self.live.recv().await {
                Ok(event) if event.sequence > self.after => {
                    self.after = event.sequence;
                    return Some((Ok(event), self));
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => self.reading = true,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use super::*;

    /// The sequences of the next `count` events a watch sends.
    async fn sequences(
        watch: &mut (impl Stream<Item = Result<Event, StoreError>> + Unpin),
        count: usize,
    ) -> Vec<u64> {
        let mut sequences = Vec::new();

        for _ in 0..count {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), watch.next())
                .await
                .expect("an event in time")
                .expect("the stream goes on")
                .expect("the store reads");
            sequences.push(event.sequence);
        }

        sequences
    }

    #[tokio::test]
    async fn a_watch_sends_every_stored_event_then_the_new_ones() {
        let events = Events::new(Arc::new(Store::in_memory().unwrap()));

        for number in 0..2500 {
            events.emit("release.ready", "shop@r1", "info", &number.to_string());
        }

        // Past a page of stored events, none is skipped.

        let mut watch = Box::pin(events.watch(0, 0));
        assert_eq!(
            sequences(&mut watch, 2500).await,
            (1..=2500).collect::<Vec<u64>>()
        );

        events.emit("release.ready", "shop@r1", "info", "new");
        assert_eq!(sequences(&mut watch, 1).await, [2501]);

        // With a count, the newest that many, then the new ones.

        let mut watch = Box::pin(events.watch(0, 3));
        assert_eq!(sequences(&mut watch, 3).await, [2499, 2500, 2501]);

        events.emit("release.ready", "shop@r1", "info", "newer");
        assert_eq!(sequences(&mut watch, 1).await, [2502]);

        let mut watch = Box::pin(events.watch(2500, 0));
        assert_eq!(sequences(&mut watch, 2).await, [2501, 2502]);
    }

    #[tokio::test]
    async fn a_watch_from_before_the_oldest_kept_is_told_what_has_gone() {
        // Issue 1256: of 8 events a store that keeps 5 has 4 to 8.

        let store = Arc::new(Store::in_memory().unwrap());
        store.set_event_max_count(5);
        let events = Events::new(Arc::clone(&store));

        for number in 0..8 {
            events.emit("release.ready", "shop@r1", "info", &number.to_string());
        }

        let mut watch = Box::pin(events.watch(1, 0));
        let told = watch.next().await.unwrap().unwrap();
        assert_eq!((told.sequence, told.level), (3, "warning"));
        assert_eq!(told.kind, "events.past_retention");
        assert_eq!(
            told.message,
            "events 2 to 3 are past retention and were removed: the oldest kept is 4"
        );
        assert_eq!(sequences(&mut watch, 5).await, [4, 5, 6, 7, 8]);

        // From the oldest kept, from 0 and from the newest, nothing is
        // said.

        for after in [0, 3] {
            let mut watch = Box::pin(events.watch(after, 0));
            assert_eq!(sequences(&mut watch, 1).await, [4]);
        }

        assert_eq!(
            past_retention_message(2, 2),
            "event 2 is past retention and was removed: the oldest kept is 3"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn watchers_receive_events_from_many_threads_in_sequence_order() {
        // Issue 1126: events emitted at once from many threads reach a
        // watch and a raw subscriber in sequence order, so the watch,
        // which drops what it has already passed, misses none. Each round
        // stays within the broadcast backlog, so no receiver lags into
        // the store, which would hide a reordering.

        const THREADS: usize = 16;
        const EACH: usize = 15;
        let expected: Vec<u64> = (1..=(THREADS * EACH) as u64).collect();

        for _ in 0..50 {
            let events = Events::new(Arc::new(Store::in_memory().unwrap()));
            let mut raw = events.subscribe();
            let mut watch = Box::pin(events.watch(0, 0));
            let count = expected.len();
            let watched = tokio::spawn(async move { sequences(&mut watch, count).await });
            let barrier = Arc::new(std::sync::Barrier::new(THREADS));

            let emitters: Vec<_> = (0..THREADS)
                .map(|_| {
                    let events = events.clone();
                    let barrier = Arc::clone(&barrier);

                    std::thread::spawn(move || {
                        barrier.wait();

                        for _ in 0..EACH {
                            events.emit("worker.started", "shop@r1", "info", "started");
                        }
                    })
                })
                .collect();

            for emitter in emitters {
                emitter.join().unwrap();
            }

            let mut received = Vec::new();

            while let Ok(event) = raw.try_recv() {
                received.push(event.sequence);
            }

            assert_eq!(received, expected);
            assert_eq!(watched.await.unwrap(), expected);
        }
    }
}
