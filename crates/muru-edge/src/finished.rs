//! The requests as they finish, as the admin API's `WatchRequests`
//! streams them (design specification section 11.12): each record the
//! access log keeps, as a message with the fields of its JSON line, in a
//! batch every quarter of a second, with lists of request filters and
//! sampling, from which one of the lists keeps requests, and beside them, for a watcher that asks, what changed in
//! the requests in flight. The edge sends each record to a bounded
//! channel and never waits for a watcher, so one that is slow misses
//! records and is told how many.

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::Stream;
use muru_common::filters::{
    Defined, Kind, List, Listed, MAX_ENTRIES, PathOf, Reach, Set, Tried, parse_list,
};
use muru_proto::admin::v1 as pb;
use tokio::sync::broadcast;

use crate::access::{AccessLog, Finished, Query, Record};
use crate::told::{Changes, Told};

/// How often a batch is sent.
pub const INTERVAL: Duration = Duration::from_millis(250);

/// How much one batch holds of the requests that finished, in bytes or
/// so. A gRPC client that sets no limit of its own, the daemon's to its
/// edge among them, refuses a message over 4 MiB, and a batch has the
/// requests in flight besides.
const MOST_BYTES: usize = 2 * 1024 * 1024;

/// How long a request is in flight before a watcher that names no age is
/// told of it.
const IN_FLIGHT_AGE: Duration = Duration::from_secs(1);

/// The most requests in flight one batch tells of, whatever is asked
/// for: what is over it is in the next.
const IN_FLIGHT_MOST: usize = 1000;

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
    keep: Vec<Listed>,
    /// The most requests a second that match `keep`; 0 for no limit.
    keep_per_second: u32,
    strict: bool,
    /// What the lists may name.
    reach: Reach,
    /// The application whose filters they are, empty for the node's.
    of: String,
    /// The most requests in flight one batch tells of; 0 when the watcher
    /// does not ask for them.
    pub(crate) in_flight_limit: usize,
    /// How long a request is in flight before it is told of.
    pub(crate) in_flight_min_age: Duration,
}

/// The lists of a watch with their names resolved.
pub(crate) struct Lists {
    any_of: List,
    all_of: List,
    none_of: List,
    mark: List,
    keep: List,
}

impl Lists {
    /// Whether a request passes every list that is given.
    fn pass(&self, tried: &mut Tried<'_>) -> bool {
        (self.any_of.is_empty() || self.any_of.any(tried))
            && self.all_of.all(tried)
            && !self.none_of.any(tried)
    }

    /// The entries of `mark` that a request matches, the first as the
    /// lowest bit, or none when it does not pass the lists.
    pub(crate) fn marks(&self, tried: &mut Tried<'_>) -> Option<u64> {
        self.pass(tried).then(|| self.mark.matching(tried))
    }

    /// Whether a request that passed the lists is one that is not sampled
    /// with the rest.
    fn keeps(&self, tried: &mut Tried<'_>) -> bool {
        self.keep.any(tried)
    }
}

/// The lists of a watch resolved in each set of filters that a request
/// was tried against, until the definitions change.
#[derive(Default)]
pub(crate) struct Resolved(Vec<(Arc<Set>, Lists)>);

impl Resolved {
    /// The lists of `watch` as `set` has their names.
    pub(crate) fn of(&mut self, watch: &Watch, set: &Arc<Set>) -> &Lists {
        let place = match self.0.iter().position(|(of, _)| Arc::ptr_eq(of, set)) {
            Some(place) => place,
            None => {
                self.0.push((Arc::clone(set), watch.lists(set)));
                self.0.len() - 1
            }
        };

        &self.0[place].1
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
            keep: list("keep", &request.keep, Kind::Other)?,
            keep_per_second: request.keep_per_second,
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
            in_flight_limit: (request.in_flight_limit as usize).min(IN_FLIGHT_MOST),
            in_flight_min_age: match request.in_flight_min_age_ms {
                0 => IN_FLIGHT_AGE,
                least => Duration::from_millis(u64::from(least)).max(INTERVAL),
            },
        })
    }

    /// What is kept of a query string, on top of the log's own choice.
    pub(crate) fn query(&self) -> Query {
        self.query
    }

    /// The entries of `mark` that `bits` has, the first as the lowest.
    pub(crate) fn marked(&self, bits: u64) -> Vec<String> {
        self.mark
            .iter()
            .enumerate()
            .filter(|(place, _)| bits >> place & 1 == 1)
            .map(|(_, listed)| listed.entry.text.clone())
            .collect()
    }

    /// The lists with their names resolved in `set`.
    fn lists(&self, set: &Set) -> Lists {
        Lists {
            any_of: set.list(&self.any_of),
            all_of: set.list(&self.all_of),
            none_of: set.list(&self.none_of),
            mark: set.list(&self.mark),
            keep: set.list(&self.keep),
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
            ("keep", &lists.keep),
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

    /// Whether a request passes the filters by application, release,
    /// group and virtual host.
    pub(crate) fn takes(&self, app: &str, release: &str, group: &str, virtual_host: &str) -> bool {
        let passes = |wanted: &str, has: &str| wanted.is_empty() || wanted == has;

        passes(&self.app, app)
            && passes(&self.release, release)
            && passes(&self.group, group)
            && passes(&self.virtual_host, virtual_host)
    }

    /// What a record comes to in a message, or so: its texts, those of
    /// every entry of `mark`, and room for its numbers.
    fn size(&self, record: &Record) -> usize {
        let marks: usize = self.mark.iter().map(|mark| mark.entry.text.len()).sum();
        let sent_on: usize = record.redirects.iter().map(String::len).sum();
        let rewrites: usize = record.rewrites.iter().map(String::len).sum();

        let texts = [
            &record.request_id,
            &record.app,
            &record.release,
            &record.host,
            &record.virtual_host,
            &record.group,
            &record.mount,
            &record.method,
            &record.target,
            &record.listener,
            &record.reason,
            &record.client_class,
            &record.connection,
        ];

        400 + marks + sent_on + rewrites + texts.iter().map(|text| text.len()).sum::<usize>()
    }

    /// The most records one batch holds of the requests that are sampled:
    /// a batch's share of `max_per_second`; none without a limit.
    fn rest_limit(&self) -> Option<usize> {
        share(self.max_per_second, INTERVAL)
    }

    /// The most it holds of those that match `keep`. Without sampling
    /// there is nothing to keep them from, and every one is sent.
    fn keep_limit(&self) -> Option<usize> {
        if self.one_in == 1 && self.max_per_second == 0 {
            return None;
        }

        share(self.keep_per_second, INTERVAL)
    }
}

/// What `lasted` has of so many records a second, one at least; none for
/// no limit.
fn share(per_second: u32, lasted: Duration) -> Option<usize> {
    (per_second > 0).then(|| {
        let share = f64::from(per_second) * lasted.as_secs_f64();
        (share.ceil() as usize).max(1)
    })
}

/// A record as the stream gives it, with what the watcher asked to be
/// kept of its query string, the entries of its `mark` that the request
/// matches, and whether one of its `keep` does.
fn message(record: &Record, query: Query, marked: Vec<String>, kept: bool) -> pb::FinishedRequest {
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
        worker_pid: record.worker_pid,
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
        cpu_ms: millis(record.cpu),
        read_ms: millis(record.client_times.read),
        send_blocked_ms: millis(record.client_times.send_blocked),
        marked,
        kept,
    }
}

fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// A request chosen for a batch.
struct Chosen {
    /// Its place among those that matched.
    order: u64,
    finished: Arc<Finished>,
    /// The entries of `mark` it matches, the first as the lowest bit.
    marks: u64,
}

/// One of the two parts a batch's requests are chosen from, those that
/// match `keep` and the rest: at most its limit of them, each as likely
/// to be chosen as any other of the part (a reservoir).
#[derive(Default)]
struct Part {
    /// How many the limit was applied to.
    offered: u64,
    chosen: Vec<Chosen>,
}

impl Part {
    /// Take a request into the part, and give back the one it leaves out
    /// for it, which may be the same.
    fn offer(&mut self, one: Chosen, limit: Option<usize>, random: &mut Random) -> Option<Chosen> {
        self.offered += 1;

        match limit {
            Some(limit) if self.chosen.len() >= limit => {
                // The part is full: this one takes the place of another
                // with the chance that leaves each as likely.

                let place = (random.next() % self.offered) as usize;

                Some(match self.chosen.get_mut(place) {
                    Some(other) => std::mem::replace(other, one),
                    None => one,
                })
            }
            _ => {
                self.chosen.push(one);
                None
            }
        }
    }

    /// Leave out one, each as likely as any other.
    fn leave_out(&mut self, random: &mut Random) -> Option<Chosen> {
        let most = self.chosen.len() as u64;
        (most > 0).then(|| self.chosen.swap_remove((random.next() % most) as usize))
    }
}

/// A xorshift generator, which is all a fair choice among a batch's
/// requests needs.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// The requests of one interval that go in its batch: of those that
/// pass the filters, every `one_in`th up to the batch's limit, and beside
/// them those that match `keep`, up to a limit of their own.
struct Interval {
    from: SystemTime,
    began: tokio::time::Instant,
    /// The batch before was full, so this interval has only what was
    /// left of that one's quarter of a second.
    cut: bool,
    finished: u64,
    matched: u64,
    /// How many of those matched an entry of `keep` matches.
    keep_matched: u64,
    missed: u64,
    /// How many of those matched each entry of `mark` matches.
    marked: Vec<u64>,
    keep: Part,
    rest: Part,
    /// What is chosen comes to in a message, or so, of what no limit
    /// bounds and must therefore be sent.
    bytes: usize,
}

impl Interval {
    fn starting(from: SystemTime, cut: bool) -> Self {
        Self {
            from,
            began: tokio::time::Instant::now(),
            cut,
            finished: 0,
            matched: 0,
            keep_matched: 0,
            missed: 0,
            marked: Vec::new(),
            keep: Part::default(),
            rest: Part::default(),
            bytes: 0,
        }
    }

    /// Whether a batch has room for no more, so that it is sent before
    /// its interval has ended.
    fn is_full(&self) -> bool {
        self.bytes >= MOST_BYTES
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
    lists: Resolved,
    /// The requests in flight the watcher has been told of, when it asks
    /// for them.
    told: Option<Told>,
    records: broadcast::Receiver<Arc<Finished>>,
    ticks: tokio::time::Interval,
    /// The requests that passed the filters so far and do not match
    /// `keep`, for `one_in`.
    passed: u64,
    /// What chooses among the requests a limit has no room for.
    random: Random,
    interval: Interval,
}

impl Watching {
    /// Take a record into the interval, if it passes.
    fn consider(&mut self, finished: Arc<Finished>) {
        let record = &finished.record;

        if !self.watch.takes(
            &record.app,
            &record.release,
            &record.group,
            &record.virtual_host,
        ) {
            return;
        }

        self.interval.finished += 1;

        let set = &finished.set;
        let lists = self.lists.of(&self.watch, set);
        let mut tried = Tried::known(set, finished.record.facts(), &finished.answers);
        let marks = lists.marks(&mut tried);
        let keep = marks.is_some() && lists.keeps(&mut tried);
        finished.answers.learn(&tried);

        let Some(marks) = marks else {
            return;
        };

        self.interval.matched += 1;
        self.interval.marked.resize(self.watch.mark.len(), 0);

        for (place, count) in self.interval.marked.iter_mut().enumerate() {
            *count += marks >> place & 1;
        }

        if keep {
            self.interval.keep_matched += 1;
        } else {
            self.passed += 1;

            if !(self.passed - 1).is_multiple_of(self.watch.one_in) {
                return;
            }
        }

        let one = Chosen {
            order: self.interval.matched,
            finished,
            marks,
        };

        let (rest_limit, keep_limit) = (self.watch.rest_limit(), self.watch.keep_limit());

        // Every request of a part without a limit is sent, so what they
        // come to is counted, for a batch that is full to be sent early.
        // Beside a rest without a limit, those of `keep` are counted too,
        // and are not left out for it.

        let counted = rest_limit.is_none() || (keep && keep_limit.is_none());

        if counted {
            self.interval.bytes += self.watch.size(&one.finished.record);
        }

        let left_out = if keep {
            self.interval.keep.offer(one, keep_limit, &mut self.random)
        } else {
            self.interval.rest.offer(one, rest_limit, &mut self.random)
        };

        if counted && let Some(left_out) = left_out {
            self.interval.bytes -= self.watch.size(&left_out.finished.record);
        }
    }

    /// Leave out what a batch has no room for, of the parts that have a
    /// limit: each request of a part as likely as any other of it, and
    /// none of `keep` while there is one of the rest.
    fn fit(&mut self) {
        let (rest_limit, keep_limit) = (self.watch.rest_limit(), self.watch.keep_limit());
        let interval = &mut self.interval;

        // A batch that was full before its interval was over, and the one
        // that has what was left of it, have their part of the limits.

        if interval.cut || interval.is_full() {
            let lasted = interval.began.elapsed().min(INTERVAL);

            for (part, limit, per_second) in [
                (&mut interval.rest, rest_limit, self.watch.max_per_second),
                (&mut interval.keep, keep_limit, self.watch.keep_per_second),
            ] {
                let most = limit.and_then(|_| share(per_second, lasted));

                while most.is_some_and(|most| part.chosen.len() > most) {
                    part.leave_out(&mut self.random);
                }
            }
        }

        // What is in a batch without a limit on the rest was counted as
        // it came, and is no more than there is room for.

        if rest_limit.is_none() {
            return;
        }

        let size = |chosen: &Chosen| self.watch.size(&chosen.finished.record);
        let all = interval.keep.chosen.iter().chain(&interval.rest.chosen);
        let mut bytes: usize = all.map(size).sum();

        while bytes > MOST_BYTES && interval.keep.chosen.len() + interval.rest.chosen.len() > 1 {
            let left_out = match interval.rest.leave_out(&mut self.random) {
                Some(left_out) => Some(left_out),
                None if keep_limit.is_some() => interval.keep.leave_out(&mut self.random),
                None => None,
            };

            let Some(left_out) = left_out else {
                break;
            };

            bytes -= size(&left_out);
        }
    }

    /// Take the records that wait in the channel, without waiting for
    /// more, until the batch is full.
    fn take_waiting(&mut self) {
        while !self.interval.is_full() {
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
        self.fit();
        let now = SystemTime::now();
        let next = Interval::starting(now, self.interval.is_full());
        let interval = std::mem::replace(&mut self.interval, next);

        let mut requests: Vec<(bool, Chosen)> = Vec::new();
        requests.extend(interval.keep.chosen.into_iter().map(|one| (true, one)));
        requests.extend(interval.rest.chosen.into_iter().map(|one| (false, one)));
        requests.sort_unstable_by_key(|(_, one)| one.order);
        let marks = Listed::texts(&self.watch.mark);

        // What a name means follows the definitions: a reload, an apply
        // or a deploy since the last batch changed them.

        let log = self.log.upgrade();

        if let Some(defined) = log.as_ref().map(|log| log.defined())
            && !Arc::ptr_eq(&defined, &self.defined)
        {
            self.unresolved = self.watch.unresolved(&defined);
            self.defined = defined;
            self.lists = Resolved::default();
        }

        let in_flight = match (&mut self.told, &log) {
            (Some(told), Some(log)) => told.changes(
                std::time::Instant::now(),
                log,
                &self.watch,
                &self.defined,
                &mut self.lists,
            ),
            _ => Changes::default(),
        };

        pb::RequestBatch {
            in_flight: in_flight.entries,
            in_flight_left: in_flight.left,
            in_flight_waiting: in_flight.waiting,
            in_flight_min_age_ms: in_flight.min_age_ms,
            in_flight_reset: in_flight.reset,
            requests: requests
                .iter()
                .map(|(kept, one)| {
                    let marked = self.watch.marked(one.marks);
                    message(&one.finished.record, self.watch.query, marked, *kept)
                })
                .collect(),
            matched: interval.matched,
            keep_matched: (!self.watch.keep.is_empty()).then_some(interval.keep_matched),
            keep_per_second: self.watch.keep_per_second,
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
        lists: Resolved::default(),
        told: (watch.in_flight_limit > 0).then(Told::default),
        unresolved: watch.unresolved(&defined),
        defined,
        log: Arc::downgrade(log),
        watch,
        records: log.watch(),
        ticks,
        passed: 0,
        random: Random(unix_ms(now) | 1),
        interval: Interval::starting(now, false),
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
                    Ok(record) => {
                        watching.consider(record);

                        if watching.interval.is_full() {
                            let batch = watching.batch();
                            return Some((batch, watching));
                        }
                    }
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
        record.cpu = time;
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
        let sent =
            serde_json::to_value(message(&record, Query::Keep, Vec::new(), false)).expect("JSON");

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

        assert_eq!(
            message(&record, watch.query, Vec::new(), false).target,
            "/cart"
        );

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
    async fn the_requests_in_flight_are_told_of_when_they_are_asked_for() {
        let log = log();
        let live = log.begin(&quick("shop", "/"));

        // Without a limit a batch says nothing of them, and with one the
        // age in force, which is never under the time between batches.

        let mut plain = Box::pin(watch(&log, asking(pb::WatchRequestsRequest::default())));
        let batch = plain.next().await.expect("a batch");
        assert_eq!(
            (batch.in_flight_min_age_ms, batch.in_flight_reset),
            (0, false)
        );

        for (asked, in_force) in [(0, 1000), (100, 250), (4000, 4000)] {
            let mut batches = Box::pin(watch(
                &log,
                asking(pb::WatchRequestsRequest {
                    in_flight_limit: 1_000_000,
                    in_flight_min_age_ms: asked,
                    ..Default::default()
                }),
            ));

            let batch = batches.next().await.expect("a batch");
            assert_eq!(batch.in_flight_min_age_ms, in_force);
            assert!(batch.in_flight_reset && batch.in_flight.is_empty());
            assert!(!batches.next().await.expect("a batch").in_flight_reset);
        }

        drop(live);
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

    fn failed(target: &str) -> Record {
        record("shop", 500, target, Duration::from_millis(10))
    }

    /// How many of a batch's requests are kept, and how many are not.
    fn parts(batch: &pb::RequestBatch) -> (usize, usize) {
        let kept = batch.requests.iter().filter(|one| one.kept).count();
        (kept, batch.requests.len() - kept)
    }

    fn keeping(request: pb::WatchRequestsRequest) -> Watch {
        asking(pb::WatchRequestsRequest {
            keep: texts(&["errors"]),
            ..request
        })
    }

    #[tokio::test(start_paused = true)]
    async fn what_matches_keep_is_not_sampled_with_the_rest() {
        let log = log();

        let mut at_most = Box::pin(watch(
            &log,
            keeping(pb::WatchRequestsRequest {
                max_per_second: 8,
                ..Default::default()
            }),
        ));

        let mut every_tenth = Box::pin(watch(
            &log,
            keeping(pb::WatchRequestsRequest {
                one_in: 10,
                ..Default::default()
            }),
        ));

        let mut limited = Box::pin(watch(
            &log,
            keeping(pb::WatchRequestsRequest {
                max_per_second: 8,
                keep_per_second: 20,
                ..Default::default()
            }),
        ));

        let mut plain = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                max_per_second: 8,
                keep_per_second: 20,
                ..Default::default()
            }),
        ));

        for number in 0..100 {
            log.record(quick("shop", &format!("/{number}")));

            if number % 10 == 5 {
                log.record(failed(&format!("/{number}/failed")));
            }
        }

        // All ten that failed are sent, and beside them the two that
        // eight a second has room for, in the order they finished.

        let batch = at_most.next().await.expect("a batch");
        assert_eq!((batch.matched, batch.keep_matched), (110, Some(10)));
        assert_eq!(parts(&batch), (10, 2));
        assert!(
            batch
                .requests
                .iter()
                .all(|one| one.kept == (one.status == 500))
        );

        let numbers: Vec<u32> = batch
            .requests
            .iter()
            .map(|one| {
                one.target[1..]
                    .split('/')
                    .next()
                    .expect("n")
                    .parse()
                    .expect("n")
            })
            .collect();
        assert!(numbers.is_sorted(), "{numbers:?}");

        // `one_in` counts the others alone.

        let batch = every_tenth.next().await.expect("a batch");
        assert_eq!((batch.matched, batch.keep_matched), (110, Some(10)));
        assert_eq!(parts(&batch), (10, 10));

        let others: Vec<&str> = batch
            .requests
            .iter()
            .filter(|one| !one.kept)
            .map(|one| one.target.as_str())
            .collect();
        assert_eq!(others[..3], ["/0", "/10", "/20"]);

        // With a limit of its own, twenty a second is five in a batch, and
        // the count is of all there were. The others are as many as before.

        let batch = limited.next().await.expect("a batch");
        assert_eq!((batch.matched, batch.keep_matched), (110, Some(10)));
        assert_eq!(batch.keep_per_second, 20);
        assert_eq!(parts(&batch), (5, 2));

        // Without the list, the limit is nothing's.

        let batch = plain.next().await.expect("a batch");
        assert_eq!((batch.matched, batch.keep_matched), (110, None));
        assert_eq!(parts(&batch), (0, 2));

        // The counts begin again with each batch, and are there for none.

        let batch = at_most.next().await.expect("a batch");
        assert_eq!((batch.matched, batch.keep_matched), (0, Some(0)));
    }

    #[tokio::test(start_paused = true)]
    async fn keep_chooses_nothing_and_needs_sampling_to_do_anything() {
        let log = log();

        let mut slow = Box::pin(watch(
            &log,
            keeping(pb::WatchRequestsRequest {
                any_of: texts(&["slow:200ms"]),
                none_of: texts(&["path:/healthz"]),
                max_per_second: 4,
                ..Default::default()
            }),
        ));

        let mut every = Box::pin(watch(
            &log,
            keeping(pb::WatchRequestsRequest {
                keep_per_second: 4,
                ..Default::default()
            }),
        ));

        for number in 0..5 {
            let target = format!("/{number}");
            log.record(failed(&target));
            log.record(record("shop", 500, "/healthz", Duration::from_secs(1)));
            log.record(record("shop", 500, &target, Duration::from_secs(1)));
            log.record(record("shop", 200, &target, Duration::from_secs(1)));
        }

        // One that matches `keep` and not `any_of`, or that `none_of`
        // leaves out, is neither sent nor counted.

        let batch = slow.next().await.expect("a batch");
        assert_eq!((batch.finished, batch.matched), (20, 10));
        assert_eq!(batch.keep_matched, Some(5));
        assert_eq!(parts(&batch), (5, 1));

        assert!(
            batch
                .requests
                .iter()
                .all(|one| one.total_ms > 200.0 && one.target != "/healthz")
        );

        // Without sampling every request is sent, whatever the limit.

        let batch = every.next().await.expect("a batch");
        assert_eq!((batch.matched, batch.keep_matched), (20, Some(15)));
        assert_eq!(parts(&batch), (15, 5));
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_of_keep_that_nothing_defines_is_told_of() {
        let log = log();

        let asked = pb::WatchRequestsRequest {
            keep: texts(&["bots"]),
            max_per_second: 4,
            ..Default::default()
        };

        let mut batches = Box::pin(watch(&log, asking(asked.clone())));
        let batch = batches.next().await.expect("a batch");
        assert_eq!(batch.keep_matched, Some(0));
        assert_eq!(batch.unresolved[0].list, "keep");
        assert_eq!(batch.unresolved[0].entry, "bots");

        let strict = asking(pb::WatchRequestsRequest {
            strict: true,
            ..asked
        });
        assert!(strict.refuse_strict(&Defined::default()).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_without_room_leaves_out_the_rest_before_what_is_kept() {
        use prost::Message as _;

        let log = log();
        let long = format!("/{}", "x".repeat(8000));

        let mut both = Box::pin(watch(
            &log,
            keeping(pb::WatchRequestsRequest {
                max_per_second: 100_000,
                keep_per_second: 100_000,
                ..Default::default()
            }),
        ));

        for number in 0..1000 {
            log.record(quick("shop", &long));

            if number % 10 == 0 {
                log.record(failed(&long));
            }
        }

        let batch = both.next().await.expect("a batch");
        assert!(batch.encoded_len() < 3 * 1024 * 1024);
        assert_eq!((batch.matched, batch.keep_matched), (1100, Some(100)));
        let (kept, rest) = parts(&batch);
        assert_eq!(kept, 100);
        assert!((50..1000).contains(&rest), "{rest}");
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_kept_without_a_limit_fills_batches_and_none_is_left_out() {
        use prost::Message as _;

        let log = log();
        let long = format!("/{}", "x".repeat(8000));

        for (asked, name) in [
            (
                pb::WatchRequestsRequest {
                    max_per_second: 400,
                    ..Default::default()
                },
                "at most",
            ),
            (
                pb::WatchRequestsRequest {
                    one_in: 2,
                    ..Default::default()
                },
                "one in two",
            ),
        ] {
            let mut batches = Box::pin(watch(&log, keeping(asked)));

            for _ in 0..1000 {
                log.record(failed(&long));
                log.record(quick("shop", &long));
            }

            let (mut kept, mut rest, mut matched, mut keep_matched) = (0, 0, 0, 0);

            while matched < 2000 {
                let batch = batches.next().await.expect("a batch");
                assert!(batch.encoded_len() < 3 * 1024 * 1024, "{name}");
                let sent = parts(&batch);

                // The count of each batch is of what that batch sent.

                assert_eq!(batch.keep_matched, Some(sent.0 as u64), "{name}");
                kept += sent.0;
                rest += sent.1;
                matched += batch.matched;
                keep_matched += batch.keep_matched.unwrap_or_default();
            }

            assert_eq!((kept, keep_matched), (1000, 1000), "{name}");

            // The rest stay within the quarter of a second's hundred,
            // though it took several batches, with one a batch at least.

            match name {
                "at most" => assert!((1..=110).contains(&rest), "{rest}"),
                _ => assert_eq!(rest, 500),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reader_works_out_the_rate_of_both_parts() {
        let log = log();

        let mut batches = Box::pin(watch(
            &log,
            keeping(pb::WatchRequestsRequest {
                max_per_second: 40,
                keep_per_second: 20,
                ..Default::default()
            }),
        ));

        // A quarter of the failures and of the others are for `/a`, so an
        // estimate over many batches comes to a quarter of each part.

        let (mut failures, mut others) = (0.0, 0.0);

        for _ in 0..200 {
            for number in 0..100 {
                let target = if number % 4 == 0 { "/a" } else { "/b" };
                log.record(quick("shop", target));

                if number < 20 {
                    log.record(failed(target));
                }
            }

            let batch = batches.next().await.expect("a batch");
            let keep_matched = batch.keep_matched.expect("a count");
            let (kept, rest) = parts(&batch);
            let of = |keep: bool| {
                let wanted = |one: &&pb::FinishedRequest| one.kept == keep && one.target == "/a";
                batch.requests.iter().filter(wanted).count() as f64
            };
            failures += of(true) * keep_matched as f64 / kept as f64;
            others += of(false) * (batch.matched - keep_matched) as f64 / rest as f64;
        }

        assert!((failures / 1000.0 - 1.0).abs() < 0.2, "{failures}");
        assert!((others / 5000.0 - 1.0).abs() < 0.2, "{others}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_is_never_more_than_a_client_takes() {
        use prost::Message as _;

        let log = log();
        let long = format!("/{}", "x".repeat(8000));
        let mut every = Box::pin(watch(&log, asking(pb::WatchRequestsRequest::default())));

        let mut sampled = Box::pin(watch(
            &log,
            asking(pb::WatchRequestsRequest {
                max_per_second: 100_000,
                ..Default::default()
            }),
        ));

        for _ in 0..1000 {
            log.record(quick("shop", &long));
        }

        // Every request is in a batch, though it takes several.

        let mut sent = 0;

        while sent < 1000 {
            let batch = every.next().await.expect("a batch");
            assert!(batch.encoded_len() < 3 * 1024 * 1024);
            assert_eq!(batch.missed, 0);
            assert_eq!(batch.matched, batch.requests.len() as u64);
            assert!(!batch.requests.is_empty());
            sent += batch.requests.len();
        }

        assert_eq!(sent, 1000);

        // A sample is a smaller one, of all there were.

        let batch = sampled.next().await.expect("a batch");
        assert_eq!(batch.matched, 1000);
        assert!((100..1000).contains(&batch.requests.len()));
        assert!(batch.encoded_len() < 3 * 1024 * 1024);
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

        // They are more than one batch has room for.

        let (mut missed, mut matched) = (0, 0);

        while matched < crate::access::FINISHED_CAPACITY as u64 {
            let batch = batches.next().await.expect("a batch");
            missed += batch.missed;
            matched += batch.matched;
        }

        assert_eq!(missed, 100);
        assert_eq!(matched, crate::access::FINISHED_CAPACITY as u64);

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
                mark: vec!["http-errors".to_owned(), "missing-pages".to_owned()],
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
        assert_eq!(batch.requests[0].marked, ["http-errors", "missing-pages"]);

        // And it is gone again.

        log.set_choices(writing_nothing());
        log.record(record("shop", 404, "/gone", Duration::from_millis(1)));
        let batch = batches.next().await.expect("a batch");
        assert_eq!((batch.finished, batch.matched), (1, 0));
        assert_eq!(batch.unresolved.len(), 2);
    }
}
