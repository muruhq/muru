//! The requests in flight, as `WatchRequests` tells a watcher of them
//! (design specification section 11.12): not a list in each batch, which
//! would repeat what has not changed four times a second, but what is new
//! to the watcher, what changed and what left since the batch before.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use muru_common::filters::{Defined, Tried};
use muru_proto::admin::v1 as pb;

use crate::access::{AccessLog, Live, Progress};
use crate::finished::{Resolved, Watch};

/// How much one batch tells of requests in flight, in bytes or so,
/// whatever the number of them. A client that sets no limit of its own
/// takes a message of 4 MiB, which a few hundred long URLs would pass.
const MOST_BYTES: usize = 1024 * 1024;

/// What an entry comes to besides its texts, or so.
const ENTRY_BYTES: usize = 256;

/// A request in flight as the watcher was last told of it. While this
/// stands there is nothing more to say of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Row {
    /// Its number in the access log. A request sent on inside the edge
    /// keeps its ID and has another number for each hop.
    number: u64,
    progress: Progress,
    /// The entries of `mark` it matches, the first as the lowest bit.
    marks: u64,
}

/// What a watcher has been told of the requests in flight.
#[derive(Default)]
pub(crate) struct Told {
    /// By request ID.
    rows: HashMap<String, Row>,
    /// Whether a batch has been made, which the first says was not.
    begun: bool,
}

/// What a batch says of the requests in flight.
#[derive(Default)]
pub(crate) struct Changes {
    pub entries: Vec<pb::InFlightRequest>,
    pub left: Vec<pb::InFlightLeft>,
    pub waiting: u32,
    pub min_age_ms: u32,
    pub reset: bool,
}

impl Told {
    /// What there is to tell the watcher at `now` since the last time,
    /// the requests that arrived first coming first, which is taken as
    /// told.
    pub(crate) fn changes(
        &mut self,
        now: Instant,
        log: &AccessLog,
        watch: &Watch,
        defined: &Defined,
        lists: &mut Resolved,
    ) -> Changes {
        let live = log.live_since(now, watch.in_flight_min_age);
        let passing = passing(&live, now, watch, defined, lists);

        let mut changes = Changes {
            left: self.left(log, now, &passing),
            min_age_ms: u32::try_from(watch.in_flight_min_age.as_millis()).unwrap_or(u32::MAX),
            reset: !std::mem::replace(&mut self.begun, true),
            ..Changes::default()
        };

        let mut bytes = 0;

        for (number, live) in &live {
            // Of two that have one ID, as a request and one the edge made
            // for it, the later is the one that is told of.

            let id = live.request_id();
            let Some(row) = passing.get(id).filter(|row| row.number == *number) else {
                continue;
            };

            if self.rows.get(id) == Some(row) {
                continue;
            }

            if changes.entries.len() >= watch.in_flight_limit || bytes >= MOST_BYTES {
                changes.waiting += 1;
                continue;
            }

            let mut listed = live.listed(
                row.progress,
                live.age(now),
                log.query_of(live.virtual_host()),
            );
            listed.target = watch.query().apply(&listed.target);
            bytes += ENTRY_BYTES
                + listed.target.len()
                + listed.app_path.as_ref().map_or(0, String::len)
                + listed.host.len();

            changes.entries.push(crate::requests::admin_message(
                listed,
                watch.marked(row.marks),
            ));
            self.rows.insert(id.to_owned(), *row);
        }

        changes
    }

    /// Those told of that are not in `passing` any more, which are
    /// forgotten: each says whether the request is in flight no longer.
    fn left(
        &mut self,
        log: &AccessLog,
        now: Instant,
        passing: &HashMap<&str, Row>,
    ) -> Vec<pb::InFlightLeft> {
        let mut gone: HashSet<String> = self
            .rows
            .extract_if(|id, _| !passing.contains_key(id.as_str()))
            .map(|(id, _)| id)
            .collect();

        if gone.is_empty() {
            return Vec::new();
        }

        // One that is in flight still no longer passes the lists, or was
        // sent on and is not old enough yet as it is now.

        let mut left = Vec::with_capacity(gone.len());

        for (_, live) in log.live_since(now, std::time::Duration::ZERO) {
            if let Some(request_id) = gone.take(live.request_id()) {
                left.push(pb::InFlightLeft {
                    request_id,
                    finished: false,
                });
            }
        }

        left.extend(gone.into_iter().map(|request_id| pb::InFlightLeft {
            request_id,
            finished: true,
        }));
        left
    }
}

/// Those of `live` that the watcher asks for, by request ID, as they are
/// now.
fn passing<'a>(
    live: &'a [(u64, Arc<Live>)],
    now: Instant,
    watch: &Watch,
    defined: &Defined,
    lists: &mut Resolved,
) -> HashMap<&'a str, Row> {
    let mut passing = HashMap::with_capacity(live.len());

    for (number, live) in live {
        if !watch.takes(
            live.app(),
            live.release(),
            live.group(),
            live.virtual_host(),
        ) {
            continue;
        }

        let set = defined.of(live.app(), live.release());
        let mut tried = Tried::new(set, live.facts(live.age(now)));

        if let Some(marks) = lists.of(watch, set).marks(&mut tried) {
            let row = Row {
                number: *number,
                progress: live.progress(),
                marks,
            };
            passing.insert(live.request_id(), row);
        }
    }

    passing
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use muru_proto::worker::v1 as worker;
    use worker::progress::Stage;

    use super::*;
    use crate::access::tests::record;
    use crate::access::{Choices, Config, InFlight, Node, Query, Record};

    fn arriving(id: &str, target: &str) -> Record {
        Record {
            request_id: id.to_owned(),
            ..record("shop", 0, target, Duration::ZERO)
        }
    }

    /// What a worker says of a request whose application is on a thread.
    fn on(thread: u32) -> worker::Progress {
        worker::Progress {
            stage: Stage::Handler as i32,
            thread: Some(thread),
            pickup_us: Some(1500),
            gil_us: Some(0),
            prepare_us: Some(250),
            cpu_us: Some(40),
            at_us: 200_000,
            ..Default::default()
        }
    }

    /// The response head of a request that ran on a thread.
    fn head(thread: u32) -> worker::ResponseHead {
        worker::ResponseHead {
            thread: Some(thread),
            ..Default::default()
        }
    }

    /// A watcher that is told of a request as soon as it arrives, and the
    /// table it keeps from what it is told.
    struct Watcher {
        log: Arc<AccessLog>,
        watch: Watch,
        told: Told,
        table: HashMap<String, pb::InFlightRequest>,
        /// How far ahead of the clock its batches are made.
        ahead: Duration,
    }

    impl Watcher {
        fn new(log: &Arc<AccessLog>, request: pb::WatchRequestsRequest) -> Self {
            let mut watch = Watch::parse(&request).expect("a watch");
            watch.in_flight_min_age = Duration::ZERO;

            Self {
                log: Arc::clone(log),
                watch,
                told: Told::default(),
                table: HashMap::new(),
                ahead: Duration::ZERO,
            }
        }

        fn next(&mut self) -> Changes {
            let changes = self.told.changes(
                Instant::now() + self.ahead,
                &self.log,
                &self.watch,
                &self.log.defined(),
                &mut Resolved::default(),
            );

            if changes.reset {
                self.table.clear();
            }

            for left in &changes.left {
                assert!(self.table.remove(&left.request_id).is_some(), "{left:?}");
            }

            for entry in &changes.entries {
                self.table.insert(entry.request_id.clone(), entry.clone());
            }

            changes
        }

        /// Whether the table is what a listing has.
        fn agrees(&self) -> bool {
            let brief = |entry: &pb::InFlightRequest| {
                (
                    entry.request_id.clone(),
                    entry.state.clone(),
                    entry.kind.clone(),
                    entry.worker,
                    entry.target.clone(),
                    entry.thread,
                    entry.status,
                    entry.dispatched_unix_ms,
                    entry.stage.clone(),
                )
            };

            let mut kept: Vec<_> = self.table.values().map(brief).collect();
            let mut listed: Vec<_> = self
                .log
                .requests()
                .into_iter()
                .map(|request| brief(&crate::requests::admin_message(request, Vec::new())))
                .collect();
            kept.sort();
            listed.sort();
            kept == listed
        }
    }

    fn log() -> Arc<AccessLog> {
        Arc::new(AccessLog::new(Config::default()).expect("no file to open"))
    }

    fn asking(limit: u32) -> pb::WatchRequestsRequest {
        pb::WatchRequestsRequest {
            in_flight_limit: limit,
            ..Default::default()
        }
    }

    fn ids(changes: &Changes) -> Vec<&str> {
        changes
            .entries
            .iter()
            .map(|entry| entry.request_id.as_str())
            .collect()
    }

    #[test]
    fn a_watcher_is_told_of_what_is_new_what_changed_and_what_left() {
        let log = log();
        let mut watcher = Watcher::new(&log, asking(10));
        let first = log.begin(&arriving("a", "/slow?token=abc"));
        let changes = watcher.next();
        assert!(changes.reset);
        assert_eq!(ids(&changes), ["a"]);
        let entry = &changes.entries[0];
        assert_eq!((entry.state.as_str(), entry.worker), ("queued", -1));
        assert_eq!(entry.target, "/slow?token=abc");
        assert_eq!(entry.client_class, "default");

        // What has not changed is not said again.

        let changes = watcher.next();
        assert!(!changes.reset && changes.entries.is_empty() && changes.left.is_empty());

        let second = log.begin(&arriving("b", "/"));
        first.dispatched(3, Some(77), false, Duration::ZERO);
        let changes = watcher.next();
        assert_eq!(ids(&changes), ["a", "b"]);
        assert_eq!(changes.entries[0].state, "running");
        assert_eq!(changes.entries[0].worker, 3);
        first.streaming();
        assert_eq!(watcher.next().entries[0].kind, "wsgi streaming");

        drop(second);
        let changes = watcher.next();
        assert!(changes.entries.is_empty());
        assert_eq!(changes.left[0].request_id, "b");
        assert!(changes.left[0].finished);
        assert!(watcher.agrees());

        // One that came and went between two batches is in neither.

        drop(log.begin(&arriving("c", "/")));
        let changes = watcher.next();
        assert!(changes.entries.is_empty() && changes.left.is_empty());
    }

    #[test]
    fn a_watcher_is_told_of_the_thread_the_dispatch_and_the_head() {
        let log = log();
        let mut watcher = Watcher::new(&log, asking(10));
        let live = log.begin(&arriving("a", "/slow"));

        // Queued, it has no time of dispatch and no wait, which is not a
        // wait of nothing.

        let entry = watcher.next().entries.remove(0);
        assert_eq!(entry.phase, "queued");
        assert_eq!((entry.queue_ms, entry.dispatched_unix_ms), (None, None));
        assert_eq!(
            (entry.thread, entry.status, entry.app_ms),
            (None, None, None)
        );
        assert_eq!(
            (entry.route_path.as_str(), entry.mount.as_str()),
            ("/", "default")
        );

        live.dispatched(1, Some(77), false, Duration::from_millis(1500));
        let entry = watcher.next().entries.remove(0);
        assert_eq!(entry.phase, "waiting for head");
        assert_eq!((entry.queue_ms, entry.thread), (Some(1500.0), None));
        assert!(entry.dispatched_unix_ms >= Some(entry.started_unix_ms));

        // Thread 0 is a thread. The same frame is not a change.

        live.progressed(&on(0));
        assert_eq!(watcher.next().entries[0].thread, Some(0));
        live.progressed(&on(0));
        assert!(watcher.next().entries.is_empty());

        live.responding(206, Duration::from_millis(40), Some(&head(0)));
        let entry = watcher.next().entries.remove(0);
        assert_eq!(entry.phase, "sending body");
        assert_eq!((entry.status, entry.app_ms), (Some(206), Some(40.0)));
        assert_eq!(entry.thread, Some(0));

        // The bytes grow without a word, and go with the next change.

        live.sent(4096);
        assert!(watcher.next().entries.is_empty());
        live.sent_by_edge();
        let entry = watcher.next().entries.remove(0);
        assert_eq!((entry.bytes, entry.sent_by_edge), (4096, true));
        assert!(watcher.agrees());
    }

    #[test]
    fn a_watcher_is_told_of_each_stage_and_each_reading() {
        let log = log();
        let mut watcher = Watcher::new(&log, asking(10));
        let live = log.begin(&arriving("a", "/"));
        live.dispatched(0, Some(77), false, Duration::ZERO);
        let entry = watcher.next().entries.remove(0);
        assert_eq!((entry.stage.as_str(), entry.progress_at_ms), ("", None));
        assert_eq!((entry.pickup_ms, entry.cpu_ms), (None, None));

        // Held at the GIL, it has the time of the step before it only.

        live.progressed(&worker::Progress {
            stage: Stage::Gil as i32,
            gil_us: None,
            prepare_us: None,
            ..on(0)
        });
        let entry = watcher.next().entries.remove(0);
        assert_eq!(entry.stage, "gil");
        assert_eq!((entry.pickup_ms, entry.gil_ms), (Some(1.5), None));
        assert_eq!(
            (entry.cpu_ms, entry.progress_at_ms),
            (Some(0.04), Some(200.0))
        );

        live.progressed(&on(0));
        let entry = watcher.next().entries.remove(0);
        assert_eq!((entry.stage.as_str(), entry.gil_ms), ("handler", Some(0.0)));
        assert_eq!((entry.prepare_ms, entry.loop_ms), (Some(0.25), None));

        // A later reading is told of though it is the same: the request
        // has used no CPU time since.

        let later = worker::Progress {
            at_us: 500_000,
            ..on(0)
        };
        live.progressed(&later);
        let entry = watcher.next().entries.remove(0);
        assert_eq!(
            (entry.cpu_ms, entry.progress_at_ms),
            (Some(0.04), Some(500.0))
        );

        // One whose stage has a name of a later version has none here.

        live.progressed(&worker::Progress { stage: 99, ..later });
        assert_eq!(watcher.next().entries[0].stage, "");

        // The head has the steps too, and leaves the CPU time as it was
        // last read. A worker that gives no times leaves all of it.

        live.responding(200, Duration::ZERO, Some(&head(0)));
        assert_eq!(watcher.next().entries[0].stage, "");
        let timed = worker::ResponseHead {
            pickup_us: Some(3000),
            handler_us: Some(7000),
            ..head(0)
        };
        live.responding(200, Duration::ZERO, Some(&timed));
        let entry = watcher.next().entries.remove(0);
        assert_eq!(
            (entry.stage.as_str(), entry.pickup_ms),
            ("handler", Some(3.0))
        );
        assert_eq!((entry.gil_ms, entry.cpu_ms), (None, Some(0.04)));

        // And one said to be on no thread is on none.

        live.progressed(&worker::Progress {
            thread: None,
            ..later
        });
        assert_eq!(watcher.next().entries[0].thread, None);
        assert!(watcher.agrees());
    }

    #[test]
    fn a_request_has_a_thread_only_while_it_is_on_one() {
        let log = log();
        let mut watcher = Watcher::new(&log, asking(10));

        // Handed from its thread to the event loop it is on none, and the
        // head, which names the thread it began on, does not bring it back.

        let live = log.begin(&arriving("a", "/"));
        live.dispatched(0, Some(77), false, Duration::ZERO);
        live.progressed(&on(3));
        assert_eq!(watcher.next().entries[0].thread, Some(3));
        live.handed(true);
        assert_eq!(watcher.next().entries[0].thread, None);
        live.responding(200, Duration::ZERO, Some(&head(3)));
        assert_eq!(watcher.next().entries[0].thread, None);
        drop(live);

        // Handed from the event loop, it has the thread that took it, told
        // before or after the handoff.

        let live = log.begin(&arriving("b", "/"));
        live.dispatched(0, Some(77), true, Duration::ZERO);
        live.progressed(&on(2));
        live.handed(false);
        assert_eq!(watcher.next().entries[0].thread, Some(2));

        // Its worker stopped without starting it: it waits again, and what
        // the first said of it is gone.

        live.queued_again();
        let entry = watcher.next().entries.remove(0);
        assert_eq!((entry.state.as_str(), entry.worker), ("queued", -1));
        assert_eq!((entry.thread, entry.queue_ms), (None, None));
        live.dispatched(1, Some(77), false, Duration::ZERO);
        assert_eq!(watcher.next().entries[0].thread, None);

        // A response head is the first word of a quick request's thread.

        live.responding(200, Duration::ZERO, Some(&head(0)));
        assert_eq!(watcher.next().entries[0].thread, Some(0));
    }

    #[test]
    fn what_a_batch_has_no_room_for_waits_for_the_next() {
        let log = log();
        let mut watcher = Watcher::new(&log, asking(2));
        let mut live: Vec<InFlight> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|id| log.begin(&arriving(id, "/")))
            .collect();

        let changes = watcher.next();
        assert_eq!((ids(&changes), changes.waiting), (vec!["a", "b"], 3));

        // The first of them changes, one that waits is gone unheard of.

        live[0].dispatched(0, Some(77), true, Duration::ZERO);
        live.remove(2);
        let changes = watcher.next();
        assert_eq!((ids(&changes), changes.waiting), (vec!["a", "d"], 1));
        let changes = watcher.next();
        assert_eq!((ids(&changes), changes.waiting), (vec!["e"], 0));
        assert!(changes.left.is_empty() && watcher.agrees());

        // Long targets fill a batch before the limit does.

        drop(live);
        let long = format!("/{}", "x".repeat(MOST_BYTES / 2));
        let mut watcher = Watcher::new(&log, asking(1000));
        let live: Vec<InFlight> = ["a", "b", "c"]
            .iter()
            .map(|id| log.begin(&arriving(id, &long)))
            .collect();
        let changes = watcher.next();
        assert_eq!((ids(&changes), changes.waiting), (vec!["a", "b"], 1));
        assert_eq!(ids(&watcher.next()), ["c"]);
        drop(live);
    }

    #[test]
    fn the_lists_read_what_is_known_of_a_request_in_flight() {
        let texts = |entries: &[&str]| -> Vec<String> {
            entries.iter().map(|entry| (*entry).to_owned()).collect()
        };
        let log = log();
        let live = log.begin(&arriving("a", "/report"));

        let passes = |ahead: u64, request: pb::WatchRequestsRequest| -> bool {
            let mut watcher = Watcher::new(&log, request);
            watcher.ahead = Duration::from_secs(ahead);
            !watcher.next().entries.is_empty()
        };

        // An age stands for the time. A status is not known, so no filter
        // that asks for one matches, and nothing is left out by it.

        let slow = pb::WatchRequestsRequest {
            any_of: texts(&["slow:1h"]),
            ..asking(10)
        };
        assert!(!passes(0, slow.clone()));
        assert!(passes(3600, slow));

        let errors = pb::WatchRequestsRequest {
            none_of: texts(&["errors"]),
            ..asking(10)
        };
        assert!(passes(0, errors));

        let errors = pb::WatchRequestsRequest {
            all_of: texts(&["errors"]),
            ..asking(10)
        };
        assert!(!passes(3600, errors));

        let another = pb::WatchRequestsRequest {
            app: "blog".to_owned(),
            ..asking(10)
        };
        assert!(!passes(0, another));

        // What it matches as it ages is a change, and one that the lists
        // leave out from then on is not finished.

        let mut watcher = Watcher::new(
            &log,
            pb::WatchRequestsRequest {
                mark: texts(&["errors", "slow:1h", "path:/report"]),
                none_of: texts(&["slow:2h"]),
                ..asking(10)
            },
        );
        assert_eq!(watcher.next().entries[0].marked, ["path:/report"]);
        watcher.ahead = Duration::from_secs(3600);
        let entry = &watcher.next().entries[0];
        assert_eq!(entry.marked, ["slow:1h", "path:/report"]);
        assert!(entry.age_ms >= 3_600_000);
        watcher.ahead = Duration::from_secs(7200);
        let changes = watcher.next();
        assert!(!changes.left[0].finished);
        drop(live);
        assert!(watcher.next().left.is_empty());
    }

    #[test]
    fn a_target_shows_no_more_than_its_record_will() {
        let log = Arc::new(
            AccessLog::new(Config {
                node: Node {
                    query: Query::Mask,
                    ..Node::default()
                },
                ..Config::default()
            })
            .expect("no file to open"),
        );
        let live = log.begin(&arriving("a", "/reset?token=abc&page=2"));
        let shown = |query: &str| {
            let request = pb::WatchRequestsRequest {
                query: query.to_owned(),
                ..asking(10)
            };
            Watcher::new(&log, request).next().entries[0].target.clone()
        };
        assert_eq!(shown(""), "/reset?token=***&page=2");
        assert_eq!(shown("keep"), "/reset?token=***&page=2");
        assert_eq!(shown("drop"), "/reset");
        assert_eq!(log.requests()[0].target, "/reset?token=***&page=2");
        log.set_choices(Choices::node(Node::default()));
        assert_eq!(shown("mask"), "/reset?token=***&page=2");
        drop(live);
    }

    #[test]
    fn a_request_sent_on_is_told_of_once_by_its_id() {
        let log = log();
        let mut watcher = Watcher::new(&log, asking(10));
        let first = log.begin(&arriving("a", "/old"));
        watcher.next();
        drop(first);
        let second = log.begin(&arriving("a", "/new"));
        let changes = watcher.next();
        assert_eq!(changes.entries[0].target, "/new");
        assert!(changes.left.is_empty() && watcher.agrees());

        // Not old enough yet to be told of as it is now: it left, and has
        // not finished.

        watcher.watch.in_flight_min_age = Duration::from_secs(60);
        let changes = watcher.next();
        assert_eq!(changes.left.len(), 1);
        assert!(!changes.left[0].finished);
        drop(second);
    }

    #[test]
    fn the_table_a_watcher_keeps_agrees_with_the_listing() {
        let log = log();
        let mut watcher = Watcher::new(&log, asking(7));
        let mut live: Vec<InFlight> = Vec::new();
        let mut random = 88_172_645_463_325_252_u64;
        let mut next = |most: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random % most as u64) as usize
        };

        for round in 0..400 {
            for step in 0..next(12) {
                match next(6) {
                    0 if !live.is_empty() => {
                        let place = next(live.len());
                        live.swap_remove(place);
                    }
                    1 | 2 if !live.is_empty() => {
                        let place = next(live.len());
                        live[place].dispatched(next(4), Some(77), next(2) == 0, Duration::ZERO);
                    }
                    3 if !live.is_empty() => {
                        let place = next(live.len());

                        match next(3) {
                            0 => live[place].progressed(&on(0)),
                            1 => live[place].handed(next(2) == 0),
                            _ => live[place].responding(200, Duration::ZERO, Some(&head(1))),
                        }
                    }
                    _ => live.push(log.begin(&arriving(&format!("{round}-{step}"), "/"))),
                }
            }

            assert!(watcher.next().entries.len() <= 7);

            if round % 20 == 19 {
                while watcher.next().waiting > 0 {}

                assert!(!live.is_empty());
                assert!(watcher.agrees());
            }
        }
    }
}
