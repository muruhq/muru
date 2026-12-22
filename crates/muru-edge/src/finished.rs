//! The requests as they finish, as the admin API's `WatchRequests`
//! streams them (design specification section 11.12): each record the
//! access log keeps, as a message with the fields of its JSON line, in a
//! batch every quarter of a second, with lists of request filters and
//! sampling. The edge sends each record to a bounded channel and never
//! waits for a watcher, so one that is slow misses records and is told
//! how many.

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::Stream;
use muru_common::filters::{
    Defined, Kind, List, Listed, MAX_ENTRIES, PathOf, Reach, Set, Tried, parse_list,
};
use muru_proto::admin::v1 as pb;
use tokio::sync::broadcast;

use crate::access::{AccessLog, Finished, Query, Record};

/// How often a batch is sent.
pub const INTERVAL: Duration = Duration::from_millis(250);

/// What a watcher asked for, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    app: String,
    release: String,
    group: String,
    virtual_host: String,
    one_in: u64,
    max_per_second: u32,
    query: Query,
    any_of: Vec<Listed>,
    all_of: Vec<Listed>,
    none_of: Vec<Listed>,
    mark: Vec<Listed>,
    strict: bool,
    /// What the lists may name.
    reach: Reach,
    /// The application whose filters they are, empty for the node's.
    of: String,
}

/// The lists of a watch with their names resolved.
struct Lists {
    any_of: List,
    all_of: List,
    none_of: List,
    mark: List,
}

impl Lists {
    /// Whether a request passes every list that is given.
    fn pass(&self, tried: &mut Tried<'_>) -> bool {
        (self.any_of.is_empty() || self.any_of.any(tried))
            && self.all_of.all(tried)
            && !self.none_of.any(tried)
    }
}

impl Watch {
    /// The watch a request asks for, or why it is refused.
    pub fn parse(request: &pb::WatchRequestsRequest) -> Result<Self, String> {
        Self::parse_for(request, None)
    }

    /// The watch a request asks for where `only` is the one application
    /// there is, whose filters its lists may name without naming it.
    pub fn parse_for(
        request: &pb::WatchRequestsRequest,
        only: Option<&str>,
    ) -> Result<Self, String> {
        let query = match request.query.as_str() {
            "" => Query::Keep,
            word => Query::parse(word)
                .ok_or_else(|| format!("query = {word:?} is not keep, mask or drop"))?,
        };

        // A watch of one application may name its filters and compares the
        // path its releases see; one of the whole node, the node's and the
        // client's.

        let of = match only {
            Some(only) if request.app.is_empty() => only,
            _ => request.app.as_str(),
        };

        let (reach, path_of) = if of.is_empty() {
            (Reach::Operator, PathOf::Client)
        } else {
            (Reach::Every, PathOf::Application)
        };

        let list = |name: &str, texts: &[String], kind| {
            if texts.len() > MAX_ENTRIES {
                return Err(format!(
                    "{name} has {} entries; a list takes {MAX_ENTRIES} at most",
                    texts.len()
                ));
            }

            parse_list(texts, kind)
                .map(|entries| Listed::all(entries, reach, path_of))
                .map_err(|error| format!("{name}: {error}"))
        };

        Ok(Self {
            any_of: list("any_of", &request.any_of, Kind::Include)?,
            all_of: list("all_of", &request.all_of, Kind::Other)?,
            none_of: list("none_of", &request.none_of, Kind::Other)?,
            mark: list("mark", &request.mark, Kind::Other)?,
            strict: request.strict,
            reach,
            of: of.to_owned(),
            app: request.app.clone(),
            release: request.release.clone(),
            group: request.group.clone(),
            virtual_host: request.virtual_host.clone(),
            one_in: u64::from(request.one_in.max(1)),
            max_per_second: request.max_per_second,
            query,
        })
    }

    /// The lists with their names resolved in `set`.
    fn lists(&self, set: &Set) -> Lists {
        Lists {
            any_of: set.list(&self.any_of),
            all_of: set.list(&self.all_of),
            none_of: set.list(&self.none_of),
            mark: set.list(&self.mark),
        }
    }

    /// The entries that name a filter which is not defined, each with
    /// its warning: for a watch of one application, for each release of
    /// it that is served and that the watch takes.
    pub fn unresolved(&self, defined: &Defined) -> Vec<pb::UnresolvedFilter> {
        let releases: Vec<(String, &Arc<Set>)> = defined
            .releases(&self.of)
            .filter(|(release, _)| self.release.is_empty() || self.release == *release)
            .map(|(release, set)| (format!("{}@{release}", self.of), set))
            .collect();

        // One the edge serves no release of is judged by the node's.

        if releases.is_empty() {
            return self.unresolved_in(defined.of_node(), None);
        }

        releases
            .iter()
            .flat_map(|(release, set)| self.unresolved_in(set, Some(release)))
            .collect()
    }

    /// The entries that name a filter which `set` does not define, the
    /// set of the release `of`.
    fn unresolved_in(&self, set: &Set, of: Option<&str>) -> Vec<pb::UnresolvedFilter> {
        let lists = self.lists(set);

        [
            ("any_of", &lists.any_of),
            ("all_of", &lists.all_of),
            ("none_of", &lists.none_of),
            ("mark", &lists.mark),
        ]
        .into_iter()
        .flat_map(|(name, list)| list.missing.iter().map(move |missing| (name, missing)))
        .map(|(list, missing)| pb::UnresolvedFilter {
            entry: missing.entry.clone(),
            list: list.to_owned(),
            release: of.unwrap_or_default().to_owned(),
            message: format!(
                "{list} {}; the filters are {}",
                missing.describe(of),
                set.names(self.reach).join(", ")
            ),
        })
        .collect()
    }

    /// Why a watch that is `strict` is refused: the names that nothing
    /// defines. Whatever answers the admin API asks this once, when the
    /// stream starts. The edge does not, since the daemon asks an edge
    /// again whenever it is replaced.
    pub fn refuse_strict(&self, defined: &Defined) -> Result<(), String> {
        if !self.strict {
            return Ok(());
        }

        let unresolved = self.unresolved(defined);

        if unresolved.is_empty() {
            return Ok(());
        }

        let messages: Vec<String> = unresolved.into_iter().map(|entry| entry.message).collect();

        Err(messages.join("\n"))
    }

    /// Whether a record passes the filters by application, release,
    /// group and virtual host.
    fn takes(&self, record: &Record) -> bool {
        let passes = |wanted: &str, has: &str| wanted.is_empty() || wanted == has;

        passes(&self.app, &record.app)
            && passes(&self.release, &record.release)
            && passes(&self.group, &record.group)
            && passes(&self.virtual_host, &record.virtual_host)
    }

    /// The most records one batch holds: a batch's share of
    /// `max_per_second`, at least one; none without a limit.
    fn batch_limit(&self) -> Option<usize> {
        (self.max_per_second > 0).then(|| {
            let share = f64::from(self.max_per_second) * INTERVAL.as_secs_f64();
            (share.ceil() as usize).max(1)
        })
    }
}

/// A record as the stream gives it, with what the watcher asked to be
/// kept of its query string and the entries of its `mark` that the
/// request matches.
fn message(record: &Record, query: Query, marked: Vec<String>) -> pb::FinishedRequest {
    let millis = |time: Option<Duration>| time.map(|time| time.as_secs_f64() * 1000.0);
    let phases = &record.phases;

    pb::FinishedRequest {
        started_unix_ms: unix_ms(record.started),
        request_id: record.request_id.clone(),
        client: record.client.to_string(),
        app: record.app.clone(),
        release: record.release.clone(),
        host: record.host.clone(),
        virtual_host: record.virtual_host.clone(),
        group: record.group.clone(),
        mount: record.mount.clone(),
        method: record.method.clone(),
        target: query.apply(&record.target),
        version: record.version.clone(),
        listener: record.listener.clone(),
        status: u32::from(record.status),
        reason: record.reason.clone(),
        bytes: record.bytes,
        received: record.received,
        worker: record.worker.map(|worker| worker as u32),
        thread: record.thread,
        retried: record.retried,
        queue_ms: record.queue.as_secs_f64() * 1000.0,
        app_ms: record.application.as_secs_f64() * 1000.0,
        total_ms: record.total.as_secs_f64() * 1000.0,
        snapshot: record.snapshot,
        redirects: record
            .redirects
            .iter()
            .map(|target| query.apply(target))
            .collect(),
        rewrites: record.rewrites.clone(),
        client_class: record.client_class.clone(),
        websocket: record.websocket.as_ref().map(|end| pb::FinishedWebSocket {
            by: end.by.to_owned(),
            code: u32::from(end.code),
            close: end.close.to_owned(),
            received: end.received,
            sent: end.sent,
            received_bytes: end.received_bytes,
        }),
        handoff: record.handoff.unwrap_or_default().to_owned(),
        connection: record.connection.clone(),
        connection_requests: record.connection_requests,
        edge_ms: millis(phases.edge),
        connect_ms: millis(phases.connect),
        transit_ms: millis(phases.transit),
        pickup_ms: millis(phases.pickup),
        gil_ms: millis(phases.gil),
        prepare_ms: millis(phases.prepare),
        loop_ms: millis(phases.event_loop),
        handler_ms: millis(phases.handler),
        return_ms: millis(phases.returning),
        body_ms: millis(phases.body),
        gil_wait_ms: millis(record.waits.gil_wait),
        gil_waits: record.waits.gil_waits,
        gc_pause_ms: millis(record.waits.gc_pause),
        loop_held_ms: millis(record.waits.loop_held),
        read_ms: millis(record.client_times.read),
        send_blocked_ms: millis(record.client_times.send_blocked),
        marked,
    }
}

fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// A request kept for a batch.
struct Kept {
    /// Its place among those chosen.
    order: u64,
    finished: Arc<Finished>,
    /// The entries of `mark` it matches, the first as the lowest bit.
    marks: u64,
}

/// The requests of one interval that go in its batch: every `one_in`th
/// of those that pass the filters, and of those at most the batch's
/// limit, each as likely to be kept as any other (a reservoir).
struct Interval {
    from: SystemTime,
    finished: u64,
    matched: u64,
    missed: u64,
    /// How many of those matched each entry of `mark` matches.
    marked: Vec<u64>,
    chosen: u64,
    kept: Vec<Kept>,
}

impl Interval {
    fn starting(from: SystemTime) -> Self {
        Self {
            from,
            finished: 0,
            matched: 0,
            missed: 0,
            marked: Vec::new(),
            chosen: 0,
            kept: Vec::new(),
        }
    }
}

/// The state of one watcher's stream.
struct Watching {
    watch: Watch,
    /// The log, which a stream does not keep.
    log: Weak<AccessLog>,
    /// The filters in force when the last batch was made, and the names
    /// of the lists that they do not have.
    defined: Arc<Defined>,
    unresolved: Vec<pb::UnresolvedFilter>,
    /// The lists resolved in each set of filters met since.
    lists: Vec<(Arc<Set>, Lists)>,
    records: broadcast::Receiver<Arc<Finished>>,
    ticks: tokio::time::Interval,
    /// The requests that passed the filters so far, for `one_in`.
    passed: u64,
    /// The state of the generator that chooses what a full batch keeps.
    random: u64,
    interval: Interval,
}

impl Watching {
    /// One step of a xorshift generator, which is all a fair choice
    /// among a batch's requests needs.
    fn next_random(&mut self) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random
    }

    /// Take a record into the interval, if it passes.
    fn consider(&mut self, finished: Arc<Finished>) {
        if !self.watch.takes(&finished.record) {
            return;
        }

        self.interval.finished += 1;

        let set = &finished.set;

        let place = match self.lists.iter().position(|(of, _)| Arc::ptr_eq(of, set)) {
            Some(place) => place,
            None => {
                self.lists.push((Arc::clone(set), self.watch.lists(set)));
                self.lists.len() - 1
            }
        };

        let lists = &self.lists[place].1;
        let mut tried = Tried::known(set, finished.record.facts(), &finished.answers);
        let passes = lists.pass(&mut tried);

        let marks = if passes {
            lists.mark.matching(&mut tried)
        } else {
            0
        };

        finished.answers.learn(&tried);

        if !passes {
            return;
        }

        self.interval.matched += 1;
        self.interval.marked.resize(self.watch.mark.len(), 0);

        for (place, count) in self.interval.marked.iter_mut().enumerate() {
            *count += marks >> place & 1;
        }

        self.passed += 1;

        if !(self.passed - 1).is_multiple_of(self.watch.one_in) {
            return;
        }

        self.interval.chosen += 1;

        let kept = Kept {
            order: self.interval.chosen,
            finished,
            marks,
        };

        match self.watch.batch_limit() {
            Some(limit) if self.interval.kept.len() >= limit => {
                // The batch is full: this one takes the place of one
                // kept with the chance that leaves each as likely.

                let place = (self.next_random() % kept.order) as usize;

                if place < limit {
                    self.interval.kept[place] = kept;
                }
            }
            _ => self.interval.kept.push(kept),
        }
    }

    /// Take the records that wait in the channel, without waiting for
    /// more.
    fn take_waiting(&mut self) {
        loop {
            match self.records.try_recv() {
                Ok(record) => self.consider(record),
                Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                    self.interval.missed += missed;
                }
                Err(_) => return,
            }
        }
    }

    /// The batch of the interval that has just ended, and the start of
    /// the next.
    fn batch(&mut self) -> pb::RequestBatch {
        let now = SystemTime::now();
        let mut interval = std::mem::replace(&mut self.interval, Interval::starting(now));
        interval.kept.sort_by_key(|kept| kept.order);
        let marks = Listed::texts(&self.watch.mark);

        // What a name means follows the definitions: a reload, an apply
        // or a deploy since the last batch changed them.

        if let Some(defined) = self.log.upgrade().map(|log| log.defined())
            && !Arc::ptr_eq(&defined, &self.defined)
        {
            self.unresolved = self.watch.unresolved(&defined);
            self.defined = defined;
            self.lists.clear();
        }

        let marked = |bits: u64| {
            marks
                .iter()
                .enumerate()
                .filter(|(place, _)| bits >> place & 1 == 1)
                .map(|(_, entry)| entry.clone())
                .collect()
        };

        pb::RequestBatch {
            requests: interval
                .kept
                .iter()
                .map(|kept| message(&kept.finished.record, self.watch.query, marked(kept.marks)))
                .collect(),
            matched: interval.matched,
            missed: interval.missed,
            from_unix_ms: unix_ms(interval.from),
            until_unix_ms: unix_ms(now),
            one_in: self.watch.one_in as u32,
            max_per_second: self.watch.max_per_second,
            finished: interval.finished,
            marked: marks
                .iter()
                .enumerate()
                .map(|(place, entry)| pb::MarkCount {
                    entry: entry.clone(),
                    requests: interval.marked.get(place).copied().unwrap_or(0),
                })
                .collect(),
            unresolved: self.unresolved.clone(),
        }
    }
}

/// The batches of a watch, from now on, until the watcher drops the
/// stream or the access log is gone.
pub fn watch(
    log: &Arc<AccessLog>,
    watch: Watch,
) -> impl Stream<Item = pb::RequestBatch> + Send + use<> {
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + INTERVAL, INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let now = SystemTime::now();

    let defined = log.defined();

    let watching = Watching {
        lists: Vec::new(),
        unresolved: watch.unresolved(&defined),
        defined,
        log: Arc::downgrade(log),
        watch,
        records: log.watch(),
        ticks,
        passed: 0,
        random: unix_ms(now) | 1,
        interval: Interval::starting(now),
    };

    futures::stream::unfold(watching, |mut watching| async move {
        loop {
            tokio::select! {
                biased;

                _ = watching.ticks.tick() => {
                    // What finished in the interval and has not been
                    // taken yet belongs to its batch: a stream that was
                    // not read for a while comes here first.

                    watching.take_waiting();
                    let batch = watching.batch();
                    return Some((batch, watching));
                }
                record = watching.records.recv() => match record {
                    Ok(record) => watching.consider(record),
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        watching.interval.missed += missed;
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use futures::StreamExt as _;

    use super::*;
    use crate::access::tests::record;
    use crate::access::{Config, WebSocketEnd, json_line, tests::writing_nothing};

    fn log() -> Arc<AccessLog> {
        let log = Arc::new(AccessLog::new(Config::default()).expect("no file to open"));

        log.set_choices(writing_nothing());

        log
    }

    fn asking(request: pb::WatchRequestsRequest) -> Watch {
        Watch::parse(&request).expect("a watch")
    }

    fn quick(app: &str, target: &str) -> Record {
        record(app, 200, target, Duration::from_millis(10))
    }

    #[test]
    fn a_message_has_each_field_of_the_json_line() {
        let time = Some(Duration::from_micros(1500));
        let mut record = quick("shop", "/cart?token=abc");
        record.thread = Some(3);
        record.bytes = 512;
        record.application = Duration::from_millis(7);
        record.redirects = vec!["/basket".to_owned()];
        record.handoff = Some("file");
        record.phases.edge = time;
        record.phases.connect = time;
        record.phases.transit = time;
        record.phases.pickup = time;
        record.phases.gil = time;
        record.phases.prepare = time;
        record.phases.event_loop = time;
        record.phases.handler = time;
        record.phases.returning = time;
        record.phases.body = time;
        record.waits.gil_wait = time;
        record.waits.gil_waits = Some(2);
        record.waits.gc_pause = time;
        record.waits.loop_held = time;
        record.client_times.read = time;
        record.client_times.send_blocked = time;

        record.websocket = Some(WebSocketEnd {
            by: "client",
            code: 1000,
            close: "normal",
            received: 4,
            sent: 5,
            received_bytes: 64,
        });

        let line: serde_json::Value = serde_json::from_str(&json_line(&record)).expect("JSON");
        let sent = serde_json::to_value(message(&record, Query::Keep, Vec::new())).expect("JSON");

        for (name, written) in line.as_object().expect("an object") {
            if name == "time" {
                assert!(sent["started_unix_ms"].as_u64().expect("a time") > 0);
                continue;
            }

            let value = sent
                .get(name)
                .unwrap_or_else(|| panic!("the message has no {name}"));

            match (written.as_f64(), value.as_f64()) {
                (Some(written), Some(value)) => {
                    assert!((written - value).abs() < 0.001, "{name}: {written} {value}");
                }
                _ if written.is_object() => {
                    for (inner, written) in written.as_object().expect("an object") {
                        // Always `closed`: that the message has a
                        // `websocket` says the same.

                        if inner == "event" {
                            continue;
                        }

                        assert_eq!(&value[inner], written, "{name}.{inner}");
                    }
                }
                _ => assert_eq!(value, written, "{name}"),
            }
        }

        assert_eq!(sent["thread"], 3);
        assert_eq!(sent["target"], "/cart?token=abc");
    }

    #[test]
    fn a_watch_can_ask_for_less_of_a_query_string_and_nothing_unknown() {
        let record = quick("shop", "/cart?token=abc");

        let watch = asking(pb::WatchRequestsRequest {
            query: "drop".to_owned(),
            ..Default::default()
        });

        assert_eq!(message(&record, watch.query, Vec::new()).target, "/cart");

        let refused = Watch::parse(&pb::WatchRequestsRequest {
            query: "all".to_owned(),
            ..Default::default()
        });

        assert!(refused.expect_err("refused").contains("keep, mask or drop"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_has_the_requests_that_pass_the_filters() {
        let log = log();

        let mut batches = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                app: "shop".to_owned(),
                virtual_host: "main".to_owned(),
                ..Default::default()
            }),
        ));

        let mut wanted = quick("shop", "/a");
        wanted.virtual_host = "main".to_owned();
        log.record(wanted);
        log.record(quick("shop", "/other-host"));
        log.record(quick("blog", "/b"));
        let batch = batches.next().await.expect("a batch");
        assert_eq!(batch.matched, 1);
        assert_eq!(batch.missed, 0);
        assert_eq!(batch.one_in, 1);
        assert_eq!(batch.requests.len(), 1);
        assert_eq!(batch.requests[0].target, "/a");
        assert!(batch.until_unix_ms >= batch.from_unix_ms);

        // A batch is sent for an interval in which nothing finished.

        let batch = batches.next().await.expect("a batch");
        assert_eq!((batch.matched, batch.requests.len()), (0, 0));
    }

    fn texts(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn the_lists_choose_before_sampling() {
        let log = log();

        let mut batches = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                any_of: texts(&["errors", "slow:200ms"]),
                none_of: texts(&["path:/healthz"]),
                max_per_second: 8,
                ..Default::default()
            }),
        ));

        for _ in 0..50 {
            log.record(quick("shop", "/"));
        }

        log.record(record("shop", 503, "/healthz/x", Duration::from_millis(10)));
        log.record(record("shop", 503, "/failed", Duration::from_millis(10)));
        log.record(record("shop", 200, "/slow", Duration::from_millis(200)));

        // Both are in the batch, though two is all it has room for.

        let batch = batches.next().await.expect("a batch");
        let targets: Vec<&str> = batch.requests.iter().map(|r| r.target.as_str()).collect();
        assert_eq!(targets, ["/failed", "/slow"]);
        assert_eq!((batch.finished, batch.matched), (53, 2));
        assert!(batch.unresolved.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_path_is_the_applications_when_the_watch_names_one() {
        let log = log();

        let asked = |app: &str| pb::WatchRequestsRequest {
            app: app.to_owned(),
            all_of: texts(&["path:/cart"]),
            ..Default::default()
        };

        let mut node = Box::pin(watch(&log, asking(asked(""))));
        let mut shop = Box::pin(watch(&log, asking(asked("shop"))));

        log.record(Record {
            app_path: Some("/cart".to_owned()),
            ..quick("shop", "/shop/cart")
        });

        assert_eq!(node.next().await.expect("a batch").matched, 0);
        assert_eq!(shop.next().await.expect("a batch").matched, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_that_nothing_defines_matches_nothing_and_is_told_of() {
        let log = log();

        let watching = asking(pb::WatchRequestsRequest {
            any_of: texts(&["errors", "bots"]),
            none_of: texts(&["probes"]),
            ..Default::default()
        });

        let mut batches = Box::pin(watch(&log, watching.clone()));
        log.record(record("shop", 500, "/", Duration::from_millis(10)));
        let batch = batches.next().await.expect("a batch");
        assert_eq!(batch.matched, 1);

        let told: Vec<(&str, &str)> = batch
            .unresolved
            .iter()
            .map(|entry| (entry.list.as_str(), entry.entry.as_str()))
            .collect();

        assert_eq!(told, [("any_of", "bots"), ("none_of", "probes")]);

        assert_eq!(
            batch.unresolved[0].message,
            "any_of names the request filter bots, which is not defined, so it matches no \
             request; the filters are errors, http-errors, websocket-errors, slow"
        );

        // Only a strict watch is refused for it.

        assert!(watching.refuse_strict(&Defined::default()).is_ok());

        let strict = asking(pb::WatchRequestsRequest {
            all_of: texts(&["bots"]),
            strict: true,
            ..Default::default()
        });

        let refused = strict
            .refuse_strict(&Defined::default())
            .expect_err("refused");
        assert!(refused.contains("all_of names the request filter bots"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_mark_chooses_nothing_and_is_counted_before_sampling() {
        let log = log();

        let mut batches = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                mark: texts(&["errors", "slow:200ms", "bots"]),
                none_of: texts(&["path:/healthz"]),
                one_in: 2,
                ..Default::default()
            }),
        ));

        for (status, target, millis) in [
            (503, "/slow-error", 300),
            (200, "/not-sampled", 300),
            (200, "/plain", 10),
            (503, "/healthz", 10),
        ] {
            log.record(record(
                "shop",
                status,
                target,
                Duration::from_millis(millis),
            ));
        }

        let batch = batches.next().await.expect("a batch");
        assert_eq!((batch.finished, batch.matched), (4, 3));

        let counts: Vec<(&str, u64)> = batch
            .marked
            .iter()
            .map(|count| (count.entry.as_str(), count.requests))
            .collect();

        assert_eq!(counts, [("errors", 1), ("slow:200ms", 2), ("bots", 0)]);
        assert_eq!(batch.unresolved[0].list, "mark");

        assert_eq!(batch.requests.len(), 2);
        assert_eq!(batch.requests[0].marked, ["errors", "slow:200ms"]);
        assert!(batch.requests[1].marked.is_empty());

        // The counts begin again with each batch.

        let batch = batches.next().await.expect("a batch");
        assert!(batch.marked.iter().all(|count| count.requests == 0));
        assert_eq!(batch.marked.len(), 3);
    }

    #[test]
    fn a_list_that_is_wrong_in_itself_is_refused() {
        let refused = |request: pb::WatchRequestsRequest| Watch::parse(&request).expect_err("no");

        let message = refused(pb::WatchRequestsRequest {
            none_of: texts(&["all"]),
            ..Default::default()
        });
        assert!(message.starts_with("none_of: "), "{message}");

        let message = refused(pb::WatchRequestsRequest {
            any_of: vec!["errors".to_owned(); 17],
            ..Default::default()
        });
        assert_eq!(message, "any_of has 17 entries; a list takes 16 at most");
    }

    #[tokio::test(start_paused = true)]
    async fn sampling_keeps_some_and_says_how_many_there_were() {
        let log = log();

        let mut every_third = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                one_in: 3,
                ..Default::default()
            }),
        ));

        let mut at_most = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                max_per_second: 8,
                ..Default::default()
            }),
        ));

        for number in 0..30 {
            log.record(quick("shop", &format!("/{number}")));
        }

        let batch = every_third.next().await.expect("a batch");
        assert_eq!(batch.matched, 30);
        assert_eq!(batch.one_in, 3);
        let targets: Vec<&str> = batch.requests.iter().map(|r| r.target.as_str()).collect();
        assert_eq!(targets.len(), 10);
        assert_eq!(&targets[..3], ["/0", "/3", "/6"]);

        // Eight a second is two in a quarter of a second, in the order
        // they finished.

        let batch = at_most.next().await.expect("a batch");
        assert_eq!(batch.matched, 30);
        assert_eq!(batch.max_per_second, 8);
        assert_eq!(batch.requests.len(), 2);
        let number = |index: usize| batch.requests[index].target[1..].parse::<u32>().expect("n");
        assert!(number(0) < number(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_watcher_that_falls_behind_is_told_how_many_it_missed() {
        let log = log();
        let mut batches = Box::pin(watch(&log, asking(pb::WatchRequestsRequest::default())));

        // Nothing waits for the watcher: every record is taken at once,
        // whether or not the stream is read.

        for _ in 0..crate::access::FINISHED_CAPACITY + 100 {
            log.record(quick("shop", "/"));
        }

        let batch = batches.next().await.expect("a batch");
        assert_eq!(batch.missed, 100);
        assert_eq!(batch.matched, crate::access::FINISHED_CAPACITY as u64);

        // With no watcher left, a record is sent to no one.

        drop(batches);
        assert!(!log.is_watched());
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_follows_what_is_defined_while_a_stream_runs() {
        use muru_common::filters::Filter;

        let log = log();

        let mut batches = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                any_of: vec!["missing-pages".to_owned()],
                mark: vec!["errors".to_owned(), "missing-pages".to_owned()],
                ..Default::default()
            }),
        ));

        log.record(record("shop", 404, "/gone", Duration::from_millis(1)));
        let batch = batches.next().await.expect("a batch");
        assert_eq!((batch.finished, batch.matched), (1, 0));
        assert_eq!(batch.unresolved.len(), 2);

        // The filter is defined, and the request that finishes after is
        // judged by it, where the log's own list asks for it too.

        let mut choices = writing_nothing();
        choices.filters.node = vec![Filter {
            name: "missing-pages".to_owned(),
            status: vec![404..=404, 410..=410],
            ..Filter::default()
        }];
        log.set_choices(choices);
        log.record(record("shop", 404, "/gone", Duration::from_millis(1)));
        log.record(record("shop", 500, "/", Duration::from_millis(1)));

        let batch = batches.next().await.expect("a batch");
        assert_eq!((batch.finished, batch.matched), (2, 1));
        assert!(batch.unresolved.is_empty());
        assert_eq!(batch.requests[0].marked, ["errors", "missing-pages"]);

        // And it is gone again.

        log.set_choices(writing_nothing());
        log.record(record("shop", 404, "/gone", Duration::from_millis(1)));
        let batch = batches.next().await.expect("a batch");
        assert_eq!((batch.finished, batch.matched), (1, 0));
        assert_eq!(batch.unresolved.len(), 2);
    }
}
