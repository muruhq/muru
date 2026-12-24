//! The event stream (design specification section 11.5): every state
//! change is stored and broadcast to watchers.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use futures::Stream;
use tokio::sync::broadcast;

use crate::model::Event;
use crate::store::{NewEvent, Store, StoreError};

/// The levels of an event, the least serious first.
pub const LEVELS: [&str; 4] = ["info", "notice", "warning", "error"];

/// Which events a reader wants (issue 511): those that pass every part
/// that is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
    types: Vec<String>,
    app: String,
    level: usize,
    since_unix_ms: u64,
}

impl EventFilter {
    /// The filter a request asks for; every event when it asks for none.
    pub fn from_request(
        filter: Option<muru_proto::admin::v1::EventFilter>,
    ) -> Result<Self, String> {
        let filter = filter.unwrap_or_default();

        let level = match filter.level.as_str() {
            "" => 0,
            named => LEVELS
                .iter()
                .position(|level| *level == named)
                .ok_or_else(|| {
                    format!(
                        "{named:?} is not a level: expected one of {}",
                        LEVELS.join(", ")
                    )
                })?,
        };

        Ok(Self {
            types: filter.types,
            app: filter.app,
            level,
            since_unix_ms: filter.since_unix_ms,
        })
    }

    /// The filter of a sink: by type, and by the least serious level it
    /// takes (issue 1448).
    pub fn of_sink(types: &[String], level: Option<muru_config::EventLevel>) -> Self {
        let level = level.map_or(LEVELS[0], muru_config::EventLevel::as_str);

        Self {
            types: types.to_vec(),
            level: seriousness(level),
            ..Self::default()
        }
    }

    /// Whether the filter lets an event through.
    pub fn lets_through(&self, event: &Event) -> bool {
        self.passes(&event.kind, &event.subject, event.level, event.time_unix_ms)
    }

    /// Whether the filter lets through an event of this type, subject,
    /// level and time.
    pub fn passes(&self, kind: &str, subject: &str, level: &str, time_unix_ms: u64) -> bool {
        // A subject is an application or one of its releases, APP@RELEASE.

        let about = self.app.is_empty()
            || subject == self.app
            || subject
                .split_once('@')
                .is_some_and(|(app, _)| app == self.app);

        (self.types.is_empty() || self.types.iter().any(|pattern| type_matches(pattern, kind)))
            && about
            && seriousness(level) >= self.level
            && time_unix_ms >= self.since_unix_ms
    }

    /// What a listing says is past retention for a filter that reaches
    /// back in time: the events before the oldest kept, when that one,
    /// given by its sequence and time, is later than the filter's start.
    pub fn removed_since(&self, oldest: Option<(u64, u64)>) -> Option<(u64, u64)> {
        let (sequence, time_unix_ms) = oldest?;
        (self.since_unix_ms > 0 && sequence > 1 && time_unix_ms > self.since_unix_ms)
            .then(|| (1, sequence - 1))
    }
}

/// Where a level is among [`LEVELS`]; one that is not known is the least
/// serious.
fn seriousness(level: &str) -> usize {
    LEVELS.iter().position(|known| *known == level).unwrap_or(0)
}

/// Whether an event's type matches a pattern where `*` matches any run
/// of characters and `?` exactly one.
fn type_matches(pattern: &str, kind: &str) -> bool {
    fn step(pattern: &[char], kind: &[char]) -> bool {
        match pattern.split_first() {
            None => kind.is_empty(),
            Some(('*', rest)) => (0..=kind.len()).any(|skip| step(rest, &kind[skip..])),
            Some(('?', rest)) => !kind.is_empty() && step(rest, &kind[1..]),
            Some((literal, rest)) => kind.first() == Some(literal) && step(rest, &kind[1..]),
        }
    }

    let pattern: Vec<char> = pattern.chars().collect();
    let kind: Vec<char> = kind.chars().collect();
    step(&pattern, &kind)
}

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
        self.emit_new(&NewEvent {
            kind,
            subject,
            level,
            message,
            data: None,
            happened_unix_ms: None,
        });
    }

    /// Record an event with its data and the time it happened, and tell
    /// the watchers: an event a host held while no daemon was connected
    /// carries the time it was raised (section 11.5).
    pub fn emit_new(&self, event: &NewEvent<'_>) {
        let appended = self.in_order(|| self.store.append_new_event(event).map(Some));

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
    /// [`past_retention`] in their place before the oldest kept. Only the
    /// events the filter lets through are sent, and counted by `last`.
    pub fn watch(
        &self,
        after: u64,
        last: usize,
        filter: EventFilter,
    ) -> impl Stream<Item = Result<Event, StoreError>> + Send + 'static {
        // Subscribe first, then read the store, so nothing recorded
        // between the two is missed; an event in both is sent once, by
        // its sequence.

        let feed = Feed {
            store: Arc::clone(&self.store),
            live: self.sender.subscribe(),
            after,
            last,
            filter,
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
        data: None,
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

/// Where a watcher is: the last sequence sent or passed over, and whether it reads the
/// store or the live events.
struct Feed {
    store: Arc<Store>,
    live: broadcast::Receiver<Event>,
    after: u64,
    last: usize,
    filter: EventFilter,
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

                // An empty page has passed over every event up to the
                // newest there was before it was read, so the watcher
                // goes on from there and is not told later that those
                // its filter left out are past retention.

                let page = self.store.last_event_sequence().and_then(|newest| {
                    let page = match std::mem::take(&mut self.last) {
                        0 => self
                            .store
                            .events_after_matching(self.after, Self::PAGE, &self.filter),
                        last => self
                            .store
                            .events_latest_matching(self.after, last, &self.filter),
                    }?;
                    Ok((newest, page))
                });

                match page {
                    Ok((newest, page)) if page.is_empty() => {
                        self.after = self.after.max(newest);
                        self.reading = false;
                    }
                    Ok((_, page)) => self.pending.extend(page),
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

                    if self.filter.lets_through(&event) {
                        return Some((Ok(event), self));
                    }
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

    /// A filter with the parts given; an empty one lets every event through.
    fn filter(types: &[&str], app: &str, level: &str, since_unix_ms: u64) -> EventFilter {
        EventFilter::from_request(Some(muru_proto::admin::v1::EventFilter {
            types: types.iter().map(|&kind| kind.to_owned()).collect(),
            app: app.to_owned(),
            level: level.to_owned(),
            since_unix_ms,
        }))
        .unwrap()
    }

    #[test]
    fn a_type_is_matched_by_a_pattern() {
        assert!(type_matches("worker.*", "worker.exited"));
        assert!(type_matches("*.failed", "release.failed"));
        assert!(type_matches("release.ready", "release.ready"));
        assert!(!type_matches("release.ready", "release.ready.again"));
        assert!(!type_matches("worker.*", "release.ready"));
        assert!(type_matches("overlay.?nded", "overlay.ended"));
        assert!(!type_matches("overlay.?", "overlay.ended"));
    }

    #[test]
    fn a_filter_lets_through_what_passes_every_part_of_it() {
        let passes = |filter: &EventFilter| {
            [
                ("worker.exited", "shop@r3", "error", 100),
                ("worker.recycled", "shop@r2", "info", 200),
                ("release.ready", "shop@r3", "notice", 300),
                ("traffic.switched", "shop", "warning", 400),
                ("worker.exited", "shopping@r3", "warning", 500),
            ]
            .iter()
            .filter(|(kind, subject, level, at)| filter.passes(kind, subject, level, *at))
            .map(|(.., at)| *at)
            .collect::<Vec<u64>>()
        };

        assert_eq!(passes(&filter(&[], "", "", 0)), [100, 200, 300, 400, 500]);
        assert_eq!(passes(&filter(&["worker.*"], "", "", 0)), [100, 200, 500]);
        assert_eq!(
            passes(&filter(&["*.exited", "release.read?"], "", "", 0)),
            [100, 300, 500]
        );
        assert_eq!(passes(&filter(&[], "shop", "", 0)), [100, 200, 300, 400]);
        assert_eq!(passes(&filter(&[], "shop@r3", "", 0)), [100, 300]);
        assert_eq!(passes(&filter(&[], "", "warning", 0)), [100, 400, 500]);
        assert_eq!(passes(&filter(&[], "", "", 300)), [300, 400, 500]);
        assert_eq!(passes(&filter(&["worker.*"], "shop", "warning", 50)), [100]);

        let wrong = muru_proto::admin::v1::EventFilter {
            level: "loud".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            EventFilter::from_request(Some(wrong)).unwrap_err(),
            "\"loud\" is not a level: expected one of info, notice, warning, error"
        );
    }

    #[test]
    fn a_period_from_before_the_oldest_event_kept_says_what_is_gone() {
        let since = filter(&[], "", "", 500);
        assert_eq!(since.removed_since(Some((41, 900))), Some((1, 40)));
        assert_eq!(since.removed_since(Some((41, 400))), None);
        assert_eq!(since.removed_since(Some((1, 900))), None);
        assert_eq!(since.removed_since(None), None);
        assert_eq!(EventFilter::default().removed_since(Some((41, 900))), None);
    }

    #[tokio::test]
    async fn a_filtered_watch_sends_only_what_matches_and_loses_no_place() {
        let store = Arc::new(Store::in_memory().unwrap());
        let events = Events::new(Arc::clone(&store));

        for number in 0..10 {
            let kind = if number % 2 == 0 {
                "worker.exited"
            } else {
                "release.ready"
            };
            events.emit(kind, "shop@r1", "info", "");
        }

        // The newest two that match, not those of the newest two.

        let wanted = filter(&["worker.*"], "", "", 0);
        let mut watch = Box::pin(events.watch(0, 2, wanted));
        assert_eq!(sequences(&mut watch, 2).await, [7, 9]);

        events.emit("release.ready", "shop@r1", "info", "");
        events.emit("worker.exited", "shop@r1", "info", "");
        assert_eq!(sequences(&mut watch, 1).await, [12]);

        // The watcher falls behind and the oldest events it has not seen
        // are removed: any of them may have been one it asked for, so it
        // is told, whatever its filter.

        store.set_event_max_count(5);

        for _ in 0..300 {
            events.emit("release.ready", "shop@r1", "info", "");
        }

        events.emit("worker.exited", "shop@r1", "info", "");
        let next = watch.next().await.unwrap().unwrap();
        assert_eq!(next.kind, "events.past_retention");
        assert_eq!(sequences(&mut watch, 1).await, [313]);
    }

    #[tokio::test]
    async fn a_watch_sends_every_stored_event_then_the_new_ones() {
        let events = Events::new(Arc::new(Store::in_memory().unwrap()));

        for number in 0..2500 {
            events.emit("release.ready", "shop@r1", "info", &number.to_string());
        }

        // Past a page of stored events, none is skipped.

        let mut watch = Box::pin(events.watch(0, 0, EventFilter::default()));
        assert_eq!(
            sequences(&mut watch, 2500).await,
            (1..=2500).collect::<Vec<u64>>()
        );

        events.emit("release.ready", "shop@r1", "info", "new");
        assert_eq!(sequences(&mut watch, 1).await, [2501]);

        // With a count, the newest that many, then the new ones.

        let mut watch = Box::pin(events.watch(0, 3, EventFilter::default()));
        assert_eq!(sequences(&mut watch, 3).await, [2499, 2500, 2501]);

        events.emit("release.ready", "shop@r1", "info", "newer");
        assert_eq!(sequences(&mut watch, 1).await, [2502]);

        let mut watch = Box::pin(events.watch(2500, 0, EventFilter::default()));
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

        let mut watch = Box::pin(events.watch(1, 0, EventFilter::default()));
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
            let mut watch = Box::pin(events.watch(after, 0, EventFilter::default()));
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
            let mut watch = Box::pin(events.watch(0, 0, EventFilter::default()));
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
