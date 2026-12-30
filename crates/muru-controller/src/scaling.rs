//! The autoscaler (design specification sections 7.2 to 7.4): one scaler
//! per worker group, fed the edge's slot and queue signals each second,
//! deciding how many workers the group should have. Scale-out is quick
//! and bounded; scale-in is slow, one worker at a time, held off after
//! growth and by a churn budget, so load that comes and goes never turns
//! into workers that come and go. The clock is passed in, so the
//! decisions can be driven through synthetic load shapes in tests.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use muru_config::ScalingMode;
use muru_edge::metrics::Sample;

use crate::model::ScalingSpec;

/// A cumulative histogram: by the bound's bits, the bound in seconds and
/// the count at or below it.
pub type Buckets = BTreeMap<u64, (f64, f64)>;

/// The hour the churn budget counts reaps over.
const BUDGET_WINDOW: Duration = Duration::from_secs(3600);

/// The floor of the default minimum lifetime, with 30 times the measured
/// time to ready.
const MIN_LIFETIME_FLOOR: Duration = Duration::from_secs(15 * 60);

/// What the edge and the host say about one worker group at one instant.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Signals {
    /// Slots busy with a request across the workers the edge routes to.
    pub busy: f64,
    /// Slots across the workers the edge routes to.
    pub total: f64,
    /// Of the busy slots, those of an event loop that a connection
    /// which stays open holds: a WebSocket or an event stream. They may
    /// do no work, so they are not counted as load (issue 1364).
    pub held_open: f64,
    /// Whether the group's workers hold requests on an event loop.
    pub on_loop: bool,
    /// The share of the event loops' slots taken, whatever holds them.
    /// A connection that stays open is not load, but its slot is taken
    /// all the same, and a loop has only so many (issue 1384).
    pub loop_taken: f64,
    /// Whether connections that stay open hold some of those.
    pub loop_held_open: bool,
    /// Requests waiting at the edge for a slot in the group.
    pub queue_depth: f64,
    /// Requests the edge has refused so far because as many waited as
    /// may (section 4.18).
    pub refused: f64,
    /// Workers the edge routes to.
    pub ready: u32,
    /// Slots each worker offers when none is routed to yet: its threads,
    /// or its event loop's concurrency.
    pub slots_per_worker: f64,
    /// The cumulative queue wait histogram.
    pub queue_buckets: Buckets,
    /// The cumulative histogram of the requests' waits for their
    /// workers' event loops, the loop phase (section 5.3); empty for a
    /// group whose requests wait for none.
    pub loop_buckets: Buckets,
    /// The cumulative histogram of how late the edge's heartbeat woke
    /// (section 11.1), which is the edge's and so the same for every
    /// group.
    pub edge_lag_buckets: Buckets,
    /// How long the youngest worker that serves has been ready.
    pub youngest: Option<Duration>,
}

impl Signals {
    /// The group's signals in a set of edge samples: the slot gauges and
    /// the queue histogram labeled with the application, release and
    /// group.
    pub fn from_samples(
        samples: &[Sample],
        app: &str,
        release: &str,
        group: &str,
        ready: u32,
        slots_per_worker: f64,
        youngest: Option<Duration>,
    ) -> Self {
        let mut signals = Signals {
            ready,
            slots_per_worker,
            youngest,
            ..Signals::default()
        };
        let label = |sample: &Sample, name: &str| -> Option<String> {
            sample
                .labels
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };

        // Section 5.1: a group's workers hold requests on their threads
        // and on their event loops, each side with slots of its own, so
        // the slots are sampled by side: the total, then the busy ones.

        let mut sides: Vec<(String, [f64; 3])> = Vec::new();
        let mut side = |sample: &Sample| -> usize {
            let name = label(sample, "side").unwrap_or_default();

            match sides.iter().position(|(side, _)| *side == name) {
                Some(index) => index,
                None => {
                    sides.push((name, [0.0; 3]));
                    sides.len() - 1
                }
            }
        };

        // Each is a side, which of its total, busy and held open slots
        // it is, and the count.

        const TOTAL: usize = 0;
        const BUSY: usize = 1;
        const HELD_OPEN: usize = 2;
        let mut slots: Vec<(usize, usize, f64)> = Vec::new();

        // Section 9.13: a detour's requests never scale a release.

        for sample in samples {
            // The edge's own lag carries no labels: there is one edge.

            if sample.name == "muru_edge_loop_lag_seconds_bucket" {
                let bound = match label(sample, "le").as_deref() {
                    Some("+Inf") => f64::INFINITY,
                    Some(text) => text.parse().unwrap_or(f64::INFINITY),
                    None => continue,
                };

                let entry = signals
                    .edge_lag_buckets
                    .entry(bound.to_bits())
                    .or_insert((bound, 0.0));
                entry.1 += sample.value;
                continue;
            }

            if label(sample, "app").as_deref() != Some(app)
                || label(sample, "release").as_deref() != Some(release)
                || label(sample, "group").as_deref() != Some(group)
                || sample.of_a_detour()
            {
                continue;
            }

            let phase = match sample.name.as_str() {
                "muru_request_duration_seconds_bucket" | "muru_request_phase_seconds_bucket" => {
                    label(sample, "phase")
                }
                _ => None,
            };

            let buckets = match (sample.name.as_str(), phase.as_deref()) {
                ("muru_slots_busy", _) => {
                    slots.push((side(sample), BUSY, sample.value));
                    continue;
                }
                ("muru_slots_total", _) => {
                    slots.push((side(sample), TOTAL, sample.value));
                    continue;
                }
                ("muru_slots_held_open", _) => {
                    slots.push((side(sample), HELD_OPEN, sample.value));
                    continue;
                }
                ("muru_queue_depth", _) => {
                    signals.queue_depth += sample.value;
                    continue;
                }
                ("muru_queue_refused_total", _) => {
                    signals.refused += sample.value;
                    continue;
                }
                ("muru_request_duration_seconds_bucket", Some("queue")) => {
                    &mut signals.queue_buckets
                }
                ("muru_request_phase_seconds_bucket", Some("loop")) => &mut signals.loop_buckets,
                _ => continue,
            };

            let bound = match label(sample, "le").as_deref() {
                Some("+Inf") => f64::INFINITY,
                Some(text) => text.parse().unwrap_or(f64::INFINITY),
                None => continue,
            };

            let entry = buckets.entry(bound.to_bits()).or_insert((bound, 0.0));
            entry.1 += sample.value;
        }

        for (index, which, value) in slots {
            sides[index].1[which] += value;
        }

        // Section 7.4: the group is as busy as its busier side, the one
        // with the larger share of its slots in use, which is the one
        // that runs out first; the first of two that are level. The
        // slots a connection holds open are not in use for this.

        for (name, [total, busy, held_open]) in sides {
            let working = (busy - held_open).max(0.0);
            let busier =
                signals.total <= 0.0 || working * signals.total > signals.working() * total;

            if total > 0.0 && name == "loop" {
                signals.on_loop = true;
                signals.loop_taken = busy / total;
                signals.loop_held_open = held_open > 0.0;
            }

            if total > 0.0 && busier {
                signals.total = total;
                signals.busy = busy;
                signals.held_open = held_open.min(busy);
            }
        }

        signals
    }

    /// The busy slots that count as load: all but those a connection
    /// holds open.
    pub fn working(&self) -> f64 {
        (self.busy - self.held_open).max(0.0)
    }
}

/// Section 7.3: what a group's workers say about themselves between two
/// of their host's reports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkerSignals {
    /// CPU seconds per wall second, averaged over the workers, as a share
    /// of what a worker can use: one core with a GIL, a core per thread
    /// without.
    pub worker_cpu: Option<f64>,
    /// CPU seconds per wall second, averaged over the workers: the cores
    /// a worker uses, for the node's budget (section 7.4).
    pub cores: Option<f64>,
    /// The 95th percentile wait for the GIL, in milliseconds.
    pub gil_wait_p95_ms: Option<f64>,
    /// The GIL switch interval the workers run with, in milliseconds,
    /// the longest where they differ (section 6.4); none when none said.
    pub switch_interval_ms: Option<f64>,
    /// The 95th percentile lateness of the event loop, in milliseconds.
    pub loop_lag_p95_ms: Option<f64>,
    /// The 95th percentile wait for a thread of the requests handed
    /// from ASGI to WSGI (section 6.14), in milliseconds; none when no
    /// request was handed over between the reports.
    pub handoff_queue_wait_p95_ms: Option<f64>,
    /// The share of a worker's wall time spent in garbage collection,
    /// averaged over the workers (section 11.1).
    pub gc_share: Option<f64>,
    /// The objects a young collection freed, on average over the
    /// workers' young collections (generations 0 and 1, or every
    /// collection of a collector that takes the whole heap); none
    /// without any. Many means short-lived reference cycles.
    pub gc_freed_per_young: Option<f64>,
    /// The share of the last minute's enforcement periods in which the
    /// CPU quota of the cgroup the workers run in stopped it (section
    /// 11.1); none without a quota. It is the cgroup's and so the same
    /// for every group, set by what reads the cgroup.
    pub throttled_share: Option<f64>,
    /// The 95th percentile of how late the edge's heartbeat woke over
    /// the scale-out window, in milliseconds (section 11.1); none
    /// before it has woken twice. It is the edge's and so the same for
    /// every group, set by the scaler from the edge's samples.
    pub edge_lag_p95_ms: Option<f64>,
}

impl WorkerSignals {
    /// The group's signals from two reports `elapsed` apart, each worker
    /// compared with itself by pid; a worker in only one is left out.
    /// `threads` is what a worker without a GIL can run at once.
    pub fn between(
        before: &[crate::host::WorkerStatus],
        after: &[crate::host::WorkerStatus],
        group: &str,
        elapsed: Duration,
        threads: u32,
    ) -> Self {
        let mut cpu = Vec::new();
        let mut cores = Vec::new();
        let mut gil_wait = Vec::new();
        let mut switch_interval_us = None;
        let mut loop_lag = Vec::new();
        let mut handoff_wait = Vec::new();
        let mut gc = Vec::new();
        let mut young = (0u64, 0u64);
        let wall_ms = elapsed.as_millis() as f64;

        for worker in after.iter().filter(|worker| worker.group == group) {
            let Some(earlier) = before.iter().find(|earlier| earlier.pid == worker.pid) else {
                continue;
            };

            if let (Some(now), Some(then)) = (worker.cpu_ms, earlier.cpu_ms)
                && wall_ms > 0.0
            {
                let used = now.saturating_sub(then) as f64 / wall_ms;

                let usable = if worker.gil_enabled {
                    1.0
                } else {
                    threads.max(1) as f64
                };
                cores.push(used);
                cpu.push(used / usable);
            }

            switch_interval_us = switch_interval_us.max(worker.switch_interval_us);
            add_growth(&mut gil_wait, &worker.gil_wait, &earlier.gil_wait);
            add_growth(&mut loop_lag, &worker.loop_lag, &earlier.loop_lag);
            add_growth(
                &mut handoff_wait,
                &worker.handoff_wait,
                &earlier.handoff_wait,
            );

            // Time collecting since the earlier report, over every
            // generation, as a share of the wall time.

            if wall_ms > 0.0 {
                let nanos = |status: &crate::host::WorkerStatus| -> u64 {
                    status.gc.iter().map(|generation| generation.nanos).sum()
                };
                let spent = nanos(worker).saturating_sub(nanos(earlier)) as f64;
                gc.push(spent / 1_000_000.0 / wall_ms);
            }

            // The young collections since the earlier report, and the
            // objects they freed.

            for generation in worker
                .gc
                .iter()
                .filter(|generation| matches!(generation.generation.as_str(), "0" | "1" | "full"))
            {
                let Some(then) = earlier
                    .gc
                    .iter()
                    .find(|then| then.generation == generation.generation)
                else {
                    continue;
                };

                young.0 += generation.collections.saturating_sub(then.collections);
                young.1 += generation.collected.saturating_sub(then.collected);
            }
        }

        Self {
            worker_cpu: mean(&cpu),
            cores: mean(&cores),
            gil_wait_p95_ms: p95_ms(&gil_wait),
            switch_interval_ms: switch_interval_us.map(|us| us as f64 / 1000.0),
            loop_lag_p95_ms: p95_ms(&loop_lag),
            handoff_queue_wait_p95_ms: p95_ms(&handoff_wait),
            gc_share: mean(&gc),
            gc_freed_per_young: (young.0 > 0).then_some(young.1 as f64 / young.0 as f64),
            throttled_share: None,
            edge_lag_p95_ms: None,
        }
    }
}

/// The mean of some values, or none without any.
fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// Add one worker's histogram growth to a group's. Counts over other
/// bounds than the group's so far cannot be added to them.
fn add_growth(sum: &mut Vec<u64>, now: &[u64], then: &[u64]) {
    if now.len() != then.len() || !(sum.is_empty() || sum.len() == now.len()) {
        return;
    }

    sum.resize(sum.len().max(now.len()), 0);

    for (index, (now, then)) in now.iter().zip(then).enumerate() {
        sum[index] += now.saturating_sub(*then);
    }
}

/// The 95th percentile of a histogram over the signal bounds, in
/// milliseconds: the bound of the first count holding 95 percent of all,
/// infinity for what lies beyond the last, or none without observations.
pub fn p95_ms(counts: &[u64]) -> Option<f64> {
    let bounds = muru_proto::worker::v1::signal_bounds(counts)?;
    let total = *counts.last()?;

    if total == 0 {
        return None;
    }

    let target = total as f64 * 0.95;
    let index = counts.iter().position(|count| *count as f64 >= target)?;
    Some(
        bounds
            .get(index)
            .map_or(f64::INFINITY, |bound| *bound as f64 / 1000.0),
    )
}

/// The largest of the signal bounds, in milliseconds.
pub const SIGNAL_LARGEST_MS: f64 = muru_proto::worker::v1::SIGNAL_BOUNDS_US
    [muru_proto::worker::v1::SIGNAL_BOUNDS_US.len() - 1] as f64
    / 1000.0;

/// The largest bound of the edge's queue wait histogram, in milliseconds.
pub const QUEUE_LARGEST_MS: f64 = muru_edge::metrics::LARGEST_BUCKET_SECONDS * 1000.0;

/// A 95th percentile read from a histogram, in words. It is the upper
/// bound of the bucket it fell in, not a measurement, so it reads as
/// `under 250 ms`, or as `over 5 s` past the largest bound.
pub fn describe_p95(ms: f64, largest_ms: f64) -> String {
    if ms.is_infinite() || ms > largest_ms {
        format!("over {}", describe_ms(largest_ms))
    } else {
        format!("under {}", describe_ms(ms))
    }
}

/// Milliseconds in words: `0.5 ms`, `250 ms`, `2.5 s`.
fn describe_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{} s", ms / 1000.0)
    } else {
        format!("{ms} ms")
    }
}

/// A worker's CPU share as a percentage. The figure counts every thread
/// of the process, the ones running C code that released the GIL and
/// Muru's own among them, so it can pass what a worker can use; it is
/// shown as at most 100%.
pub fn describe_cpu(share: f64) -> String {
    format!("{:.0}%", share.min(1.0) * 100.0)
}

/// Section 7.3: what holds a group back, and what would help the next
/// release, from its slots, its queue and its workers' own signals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    /// The bottleneck: cpu, gil, io, heavy, loop, backlog, handoff,
    /// memory, gc, throttled, edge, idle, none, or waiting before the
    /// workers' first report.
    pub bottleneck: &'static str,
    /// The bottleneck in words.
    pub summary: &'static str,
    /// The tuning it suggests, when any.
    pub advice: &'static str,
}

/// The objects a young collection frees, on average, from which the
/// garbage it collects is taken to be short-lived reference cycles.
/// Measured on CPython 3.15: about 2000 for a page that makes cycles,
/// none for one that keeps a cache of long-lived objects.
const GC_CYCLES_FREED: f64 = 100.0;

/// The loop phase's p95, in milliseconds, from which a group's requests
/// are taken to wait behind one another on their workers' event loops.
/// Measured with 1 ms of Python per request on four loops (issue 1291):
/// 1 to 2 ms up to three quarters of capacity, over 10 ms from nine
/// tenths.
pub const LOOP_BACKLOG_MS: f64 = 10.0;

/// How far under `min_spare` the idle workers of a group with an event
/// loop may fall before it is short: a tenth of a worker (issue 1364).
pub const LOOP_SPARE_SLACK: f64 = 0.1;

/// The share of the event loops' slots taken at which a spare group that
/// holds connections open is short (issue 1384).
pub const LOOP_SLOTS_FULL: f64 = 0.9;

/// How many readings of the cores the workers use are averaged for
/// [`Scaler::loop_in_use`]. One is taken every four seconds or so, so
/// they cover the 30 seconds the edge averages the slots over.
const CORES_KEPT: usize = 7;

/// The edge's loop lag p95, in milliseconds, from which the edge is
/// taken to be behind: the bucket above the 50 ms one, so a heartbeat
/// in twenty woke more than 50 ms late, as an event loop is taken to
/// be held from. A healthy edge reads a millisecond or two, tokio's
/// timer granularity, and one on a busy machine some tens.
pub const EDGE_BEHIND_MS: f64 = 100.0;

/// The queue wait's p95, in milliseconds, up to which the edge's queue
/// is taken to be empty: the lowest bound of its histogram.
pub const QUEUE_EMPTY_MS: f64 = 1.0;

/// Python's own GIL switch interval, in milliseconds, taken for workers
/// whose runtime library does not say theirs.
const PYTHON_SWITCH_INTERVAL_MS: f64 = 5.0;

/// The longest wait for the GIL, in milliseconds, that is never taken to
/// be contention, however short the switch interval: a busy machine
/// starts a thread that much late with no other holding the GIL.
const GIL_WAIT_LEAST_MS: f64 = 0.5;

/// Classify a group's bottleneck. `utilization` is busy slots over all,
/// `loop_wait_p95_ms` the p95 of its requests' waits for their workers'
/// event loops, and `memory_near_limit` whether its workers are within
/// 10 percent of their soft memory limit.
pub fn diagnose(
    utilization: f64,
    queue_wait_p95_ms: Option<f64>,
    loop_wait_p95_ms: Option<f64>,
    signals: &WorkerSignals,
    memory_near_limit: bool,
) -> Diagnosis {
    let cpu = signals.worker_cpu.unwrap_or(0.0);
    let gil_wait = signals.gil_wait_p95_ms.unwrap_or(0.0);
    let queued = queue_wait_p95_ms.unwrap_or(0.0);
    let diagnosis = |bottleneck, summary, advice| Diagnosis {
        bottleneck,
        summary,
        advice,
    };

    if memory_near_limit {
        return diagnosis(
            "memory",
            "memory bound",
            "fewer threads per worker, or a higher memory limit",
        );
    }

    // Issue 1295: a cgroup stopped by its CPU quota stops every worker
    // in it mid-request, so the queue, the GIL wait, the loop lag and
    // the busy slots all rise together and each rule below would name
    // its own. The quota is named before them, for a group that has
    // work, and more workers are not suggested: they share the quota.

    let working = utilization >= 0.1 || queued >= 1.0;

    if working && signals.throttled_share.unwrap_or(0.0) >= crate::cgroup::THROTTLED_SHARE {
        return diagnosis(
            "throttled",
            "throttled by the cgroup's CPU quota",
            "a higher CPU quota; more workers under the same quota are throttled more",
        );
    }

    // A collection stops every thread, so time spent collecting shows up
    // as GIL wait and loop lag too; it is named first when it is a tenth
    // of the workers' time or more.

    // Young collections that each free many objects are clearing
    // short-lived reference cycles; time collecting that frees few is
    // spent going over long-lived objects.

    if signals.gc_share.unwrap_or(0.0) >= 0.1 {
        if signals.gc_freed_per_young.unwrap_or(0.0) >= GC_CYCLES_FREED {
            return diagnosis(
                "gc",
                "paused by garbage collection of short-lived reference cycles",
                "break the cycles, or use weakref for the references back",
            );
        }

        return diagnosis(
            "gc",
            "paused by garbage collection",
            "fewer long-lived objects created after the fork, or gc.freeze() once the worker has warmed up",
        );
    }

    // Issue 1291: an ASGI worker is sent as many requests at once as its
    // event loop's concurrency allows, so when they do CPU work they
    // wait behind one another on the loop and never at the edge. The
    // loop's heartbeat is late then too, as it is behind a blocking
    // call, so this is named first: the loop's thread uses a core here,
    // and next to none while a call blocks it. With a queue at the edge
    // as well the slots are full, and the rules below say why.

    if loop_wait_p95_ms.unwrap_or(0.0) >= LOOP_BACKLOG_MS
        && queued <= QUEUE_EMPTY_MS
        && signals.cores.unwrap_or(0.0) >= 0.8
    {
        return diagnosis(
            "backlog",
            "CPU bound on the event loop, with requests waiting on it",
            "more processes, or the requests that compute moved off the event loop, to WSGI or to a worker group of their own",
        );
    }

    if signals.loop_lag_p95_ms.unwrap_or(0.0) >= 100.0 {
        return diagnosis(
            "loop",
            "event loop held by blocking code",
            "await blocking calls, or run them in a thread, so the loop keeps serving",
        );
    }

    // Issue 533: a thread behind one that is computing waits about one
    // switch interval, so what counts as a long wait goes with it. The
    // wait is its bucket's upper bound: a wait of just over Python's own
    // 5 ms reads as the next bound, 10 ms.

    let switch_interval = signals
        .switch_interval_ms
        .unwrap_or(PYTHON_SWITCH_INTERVAL_MS)
        .max(GIL_WAIT_LEAST_MS);

    if gil_wait > switch_interval {
        return diagnosis("gil", "GIL bound", "more processes with fewer threads each");
    }

    if cpu >= 0.8 {
        return diagnosis(
            "cpu",
            "CPU bound",
            "more processes, up to the node's cores; more threads will not help",
        );
    }

    // Section 6.14: requests handed from ASGI to WSGI wait inside the
    // worker for a thread, where the edge's queue does not see them.

    if signals.handoff_queue_wait_p95_ms.unwrap_or(0.0) >= 100.0 {
        return diagnosis(
            "handoff",
            "requests handed to WSGI wait for a thread",
            "more threads for the requests handed over, or a mount for the paths that are",
        );
    }

    // Busy slots alone do not say whether the workers wait on I/O or
    // on the CPU, and the workers have not reported a CPU figure yet.

    if utilization >= 0.8 && signals.worker_cpu.is_none() {
        return diagnosis("waiting", "waiting for the workers' first report", "");
    }

    if utilization >= 0.8 {
        return diagnosis(
            "io",
            "I/O bound with exhausted slots",
            "more threads per worker, or more concurrency for an ASGI application",
        );
    }

    // Issue 1297: an edge whose runtime wakes late times every request's
    // phases late and passes requests and responses on late. It is
    // named for a group that has work when nothing above accounts for
    // the group by its own workers: a machine busy enough to make the
    // edge a little late is one whose workers are busy, and what holds
    // them is the more useful thing to say.

    if working && signals.edge_lag_p95_ms.unwrap_or(0.0) >= EDGE_BEHIND_MS {
        return diagnosis(
            "edge",
            "the edge is behind",
            "more CPU for the edge; its own lateness is in every request's times meanwhile",
        );
    }

    if queued >= 100.0 && utilization < 0.5 {
        return diagnosis(
            "heavy",
            "a few heavy requests",
            "a worker group of their own for the slow paths",
        );
    }

    if utilization < 0.1 && queued < 1.0 {
        return diagnosis("idle", "idle", "");
    }

    diagnosis("none", "within capacity", "")
}

/// Keep a cumulative histogram as it is `now` among the readings of the
/// last `window`, and give the p95 of what it counted over them, in
/// milliseconds: the bound of the bucket it falls in, none when it
/// counted nothing.
fn p95_over(
    kept: &mut VecDeque<(Instant, Buckets)>,
    now: Instant,
    window: Duration,
    buckets: &Buckets,
) -> Option<f64> {
    kept.push_back((now, buckets.clone()));

    while kept.len() > 1
        && kept
            .get(1)
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= window)
    {
        kept.pop_front();
    }

    let (_, start) = kept.front()?;
    let mut delta: Vec<(f64, f64)> = buckets
        .iter()
        .map(|(key, (bound, count))| {
            let before = start.get(key).map_or(0.0, |(_, count)| *count);
            (*bound, (count - before).max(0.0))
        })
        .collect();
    delta.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let counted = delta.last().map(|(_, count)| *count).unwrap_or(0.0);

    if counted <= 0.0 {
        return None;
    }

    let target = counted * 0.95;
    delta
        .iter()
        .find(|(_, count)| *count >= target)
        .map(|(bound, _)| bound * 1000.0)
}

/// What the autoscaler decided for a group.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Fork workers up to this count.
    ScaleOut {
        /// The count to reach.
        to: u32,
        /// Why.
        reason: String,
    },
    /// Drain one worker, down to this count.
    ScaleIn {
        /// The count to reach.
        to: u32,
        /// Why.
        reason: String,
    },
    /// Scale-in is suspended until the churn budget recovers.
    Suspended {
        /// Why.
        reason: String,
    },
}

/// Section 7.5: what schedules and overlays set over a group's policy
/// while they last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capacity {
    /// The fewest workers; none below the policy's when 0.
    pub floor: u32,
    /// The most workers; none above the policy's when 0.
    pub ceiling: u32,
    /// Whether scale-in waits until they are over.
    pub hold: bool,
    /// The overlays that set the floor, ceiling or hold, for the reasons.
    pub sources: Vec<String>,
    /// Issue 712: the most workers whatever the policy, the floor and
    /// the autoscaler say; none when 0.
    pub cap: u32,
    /// The overlays whose cap is the one in force.
    pub cap_from: Vec<String>,
}

/// One observation kept for the windows.
#[derive(Debug, Clone, Copy)]
struct Point {
    at: Instant,
    idle: f64,
    /// Every busy slot, the ones a connection holds open among them.
    busy: f64,
    /// How much of the group was in use, in slots.
    in_use: f64,
    /// The workers whose slots a group that holds connections open had
    /// taken, whatever held them; none for any other.
    full: f64,
    /// The waits in the edge's queue so far, and those for the workers'
    /// event loops.
    waits: [Waits; 2],
}

/// How many requests a cumulative histogram has counted, and how many of
/// them waited longer than the group's `wait_p95`; nothing without one.
#[derive(Debug, Clone, Copy, Default)]
struct Waits {
    counted: f64,
    over: f64,
}

impl Waits {
    /// The bound of the bucket a wait is counted in stands for the wait,
    /// as it does in a percentile read from the histogram.
    fn read(buckets: &Buckets, limit_ms: Option<u64>) -> Self {
        let Some(limit) = limit_ms else {
            return Self::default();
        };
        let counted = buckets.values().map(|(_, count)| *count);
        let within = buckets
            .values()
            .filter(|(bound, _)| bound * 1000.0 <= limit as f64)
            .map(|(_, count)| *count);
        let counted = counted.fold(0.0, f64::max);

        Self {
            counted,
            over: counted - within.fold(0.0, f64::max),
        }
    }

    /// Whether the 95th percentile of the waits counted since `before`
    /// is over the limit.
    fn p95_over_since(&self, before: &Self) -> bool {
        // An edge that restarted counts from nothing again.

        let over = (self.over - before.over).max(0.0);
        over > 0.05 * (self.counted - before.counted).max(0.0)
    }
}

/// The autoscaler of one worker group.
#[derive(Debug)]
pub struct Scaler {
    spec: ScalingSpec,
    desired: u32,
    pinned: Option<u32>,
    capacity: Option<Capacity>,
    points: VecDeque<Point>,
    queue: VecDeque<(Instant, Buckets)>,
    out_since: Option<Instant>,
    /// Whether, at the last observation, the signals asked for more
    /// workers than the ceiling allows.
    short_at_ceiling: bool,
    last_out: Option<Instant>,
    last_step: u32,
    last_in: Option<Instant>,
    reaps: VecDeque<Instant>,
    suspended: bool,
    lengthened: bool,
    requested_at: Option<Instant>,
    time_to_ready: Option<Duration>,
    last: Option<(Instant, String)>,
    signals: Signals,
    sampled: bool,
    queue_wait_p95_ms: Option<f64>,
    loop_wait: VecDeque<(Instant, Buckets)>,
    loop_wait_p95_ms: Option<f64>,
    edge_lag: VecDeque<(Instant, Buckets)>,
    edge_lag_p95_ms: Option<f64>,
    decisions: (u64, u64),
    workers: WorkerSignals,
    /// The last readings of the cores a worker uses.
    cores: VecDeque<f64>,
    memory_near_limit: bool,
}

/// The scaler's state for the admin API and the dashboard.
#[derive(Debug, Clone, PartialEq)]
pub struct ScaleStatus {
    /// The policy.
    pub spec: ScalingSpec,
    /// The count the group is being brought to.
    pub desired: u32,
    /// The count pinned by an operator, when one is.
    pub pinned: Option<u32>,
    /// What schedules and overlays set over the policy, when any do.
    pub capacity: Option<Capacity>,
    /// The fewest workers, with what they set.
    pub floor: u32,
    /// The most workers, with what they set.
    pub ceiling: u32,
    /// Workers the edge routes to.
    pub ready: u32,
    /// Slots busy across them; none until the group's first sample.
    pub busy: Option<f64>,
    /// Slots across them; none until the group's first sample.
    pub total: Option<f64>,
    /// Idle worker equivalents, counting workers still starting; none
    /// until the group's first sample.
    pub idle: Option<f64>,
    /// The p95 queue wait over the scale-out window, in milliseconds.
    pub queue_wait_p95_ms: Option<f64>,
    /// The p95 of the requests' waits for their workers' event loops
    /// over the same window, in milliseconds; none for a group whose
    /// requests wait for no loop.
    pub loop_wait_p95_ms: Option<f64>,
    /// The last decision and how long ago it was made.
    pub last: Option<(Duration, String)>,
    /// Reaps in the last hour.
    pub reaps: u32,
    /// Whether scale-in is suspended by the churn budget.
    pub suspended: bool,
    /// Scale-outs and scale-ins decided since the scaler began.
    pub decisions: (u64, u64),
    /// What the workers say about themselves (section 7.3).
    pub workers: WorkerSignals,
    /// What holds the group back.
    pub diagnosis: Diagnosis,
}

impl Scaler {
    /// A scaler for a group that has `current` workers.
    pub fn new(spec: ScalingSpec, current: u32) -> Self {
        Self {
            spec,
            desired: current,
            pinned: None,
            capacity: None,
            points: VecDeque::new(),
            queue: VecDeque::new(),
            out_since: None,
            short_at_ceiling: false,
            last_out: None,
            last_step: 1,
            last_in: None,
            reaps: VecDeque::new(),
            suspended: false,
            lengthened: false,
            requested_at: None,
            time_to_ready: None,
            last: None,
            signals: Signals {
                ready: current,
                ..Signals::default()
            },
            sampled: false,
            queue_wait_p95_ms: None,
            loop_wait: VecDeque::new(),
            loop_wait_p95_ms: None,
            edge_lag: VecDeque::new(),
            edge_lag_p95_ms: None,
            decisions: (0, 0),
            workers: WorkerSignals::default(),
            cores: VecDeque::new(),
            memory_near_limit: false,
        }
    }

    /// The policy.
    pub fn spec(&self) -> &ScalingSpec {
        &self.spec
    }

    /// The count the group is being brought to.
    pub fn desired(&self) -> u32 {
        self.desired
    }

    /// The operator's pin, when there is one.
    pub fn pinned(&self) -> Option<u32> {
        self.pinned
    }

    /// Pin the count: the autoscaler stands aside until `unpin`.
    pub fn pin(&mut self, count: u32, now: Instant) {
        self.pinned = Some(count);
        self.desired = count;
        self.out_since = None;
        self.last = Some((now, format!("pinned to {count}")));
    }

    /// Let the autoscaler decide again, from the count the group has.
    pub fn unpin(&mut self, now: Instant) {
        self.pinned = None;
        self.last = Some((now, "unpinned".to_owned()));
    }

    /// Issue 964: keep the group at the count its release started with,
    /// which it stays at while the release takes no traffic. A pin
    /// stands over it. Returns whether the count wanted changed.
    pub fn hold_at(&mut self, count: u32, now: Instant) -> bool {
        if self.pinned.is_some() || self.desired == count {
            return false;
        }

        self.desired = count;
        self.out_since = None;
        self.requested_at = None;
        self.last = Some((
            now,
            format!("held at its initial count of {count}: the release takes no traffic"),
        ));
        true
    }

    /// Section 7.5: the floor, ceiling and scale-in hold that schedules
    /// and overlays set now, or none.
    pub fn set_capacity(&mut self, capacity: Option<Capacity>) {
        self.capacity = capacity.filter(|capacity| *capacity != Capacity::default());
    }

    /// The fewest workers: the policy's, a static group's count, or a
    /// schedule's floor, the highest, and never over a cap (issue 712).
    pub fn floor(&self) -> u32 {
        let own = if self.spec.is_static() {
            self.spec.max_workers
        } else {
            self.spec.min_workers
        };
        let floor = self
            .capacity
            .as_ref()
            .map_or(own, |capacity| own.max(capacity.floor));

        match self.cap() {
            Some(cap) => floor.min(cap),
            None => floor,
        }
    }

    /// The most workers: the policy's, or a schedule's ceiling or floor
    /// above it, and never over a cap.
    pub fn ceiling(&self) -> u32 {
        let raised = self
            .capacity
            .as_ref()
            .map_or(0, |capacity| capacity.ceiling);
        let ceiling = self.spec.max_workers.max(raised).max(self.floor());

        match self.cap() {
            Some(cap) => ceiling.min(cap),
            None => ceiling,
        }
    }

    /// Issue 712: the cap an overlay or a schedule sets now, when one does.
    pub fn cap(&self) -> Option<u32> {
        self.capacity
            .as_ref()
            .map(|capacity| capacity.cap)
            .filter(|cap| *cap > 0)
    }

    /// Take the count the group has as the one wanted: in advisory mode
    /// nothing is carried out, so each recommendation starts from what
    /// is there.
    pub fn sync(&mut self, current: u32) {
        if self.pinned.is_none() {
            self.desired = current;
        }
    }

    /// Whether the count wanted is the most the group may have while its
    /// signals ask for more, as of the last observation.
    pub fn at_max_wanting_more(&self) -> bool {
        self.short_at_ceiling
    }

    /// Reaps in the last hour, for the budget and the metrics.
    pub fn reaps(&self) -> u32 {
        self.reaps.len() as u32
    }

    /// The state for reports.
    pub fn status(&self, now: Instant) -> ScaleStatus {
        ScaleStatus {
            spec: self.spec.clone(),
            desired: self.desired,
            pinned: self.pinned,
            capacity: self.capacity.clone(),
            floor: self.floor(),
            ceiling: self.ceiling(),
            ready: self.signals.ready,
            busy: self.sampled.then_some(self.signals.busy),
            total: self.sampled.then_some(self.signals.total),
            idle: self.sampled.then(|| self.idle(&self.signals)),
            queue_wait_p95_ms: self.queue_wait_p95_ms,
            loop_wait_p95_ms: self.loop_wait_p95_ms,
            last: self
                .last
                .as_ref()
                .map(|(at, what)| (now.saturating_duration_since(*at), what.clone())),
            reaps: self.reaps(),
            suspended: self.suspended,
            decisions: self.decisions,
            workers: self.signals_with_the_edge(),
            diagnosis: self.diagnosis(),
        }
    }

    /// Section 7.3: take what the group's workers last said about
    /// themselves, and whether they are near their memory limit.
    pub fn set_workers(&mut self, workers: WorkerSignals, memory_near_limit: bool) {
        match workers.cores {
            Some(cores) => self.cores.push_back(cores),
            None => self.cores.clear(),
        }

        if self.cores.len() > CORES_KEPT {
            self.cores.pop_front();
        }

        self.workers = workers;
        self.memory_near_limit = memory_near_limit;
    }

    /// How much of its workers' event loops a group uses, as the share of
    /// a core each uses over the last half a minute; none for a group
    /// without a loop, and before its workers have said (issue 1381).
    pub fn loop_in_use(&self) -> Option<f64> {
        if !self.signals.on_loop || self.cores.is_empty() {
            return None;
        }

        let mean = self.cores.iter().sum::<f64>() / self.cores.len() as f64;
        Some(mean.clamp(0.0, 1.0))
    }

    /// What the group's workers last said about themselves.
    pub fn worker_signals(&self) -> &WorkerSignals {
        &self.workers
    }

    /// Section 7.4: the node's budget admitted only `to` of the workers
    /// the last scale-out asked for from `from`; hold the group there. A
    /// scale-out given nothing is not counted as one.
    pub fn limit(&mut self, from: u32, to: u32, now: Instant, reason: &str) {
        if to >= self.desired {
            return;
        }

        if to <= from {
            self.decisions.0 = self.decisions.0.saturating_sub(1);
            self.requested_at = None;
        }

        self.last_step = to.saturating_sub(from).max(1);
        self.desired = to.max(from);
        self.last = Some((now, format!("held at {}: {reason}", self.desired)));
    }

    /// Sections 7.7 and 13.9: the memory guard scaled the group in by a
    /// worker, from `from` to `to`, rather than replacing it; the count
    /// it is brought to follows, and it counts as a scale-in.
    pub fn shrink(&mut self, from: u32, to: u32, now: Instant, reason: &str) {
        if self.pinned.is_some() || to >= from {
            return;
        }

        self.desired = to;
        self.out_since = None;
        self.last_in = Some(now);
        self.decisions.1 += 1;
        self.last = Some((
            now,
            format!("scale in from {from} to {to} workers: {reason}"),
        ));
    }

    /// What holds the group back, from the latest signals.
    pub fn diagnosis(&self) -> Diagnosis {
        let utilization = if self.signals.total > 0.0 {
            self.signals.busy / self.signals.total
        } else {
            0.0
        };

        diagnose(
            utilization,
            self.queue_wait_p95_ms,
            self.loop_wait_p95_ms,
            &self.signals_with_the_edge(),
            self.memory_near_limit,
        )
    }

    /// What the workers last said of themselves, with what the scaler
    /// reads of the edge itself beside it.
    fn signals_with_the_edge(&self) -> WorkerSignals {
        WorkerSignals {
            edge_lag_p95_ms: self.edge_lag_p95_ms,
            ..self.workers.clone()
        }
    }

    /// Take one observation and decide; none means hold.
    pub fn observe(&mut self, now: Instant, mut signals: Signals) -> Option<Decision> {
        // Issue 1509: a request refused since the last observation wanted
        // a worker as one that waits does, though none may wait now, as
        // when those of another application have every place in the edge.

        if self.sampled && signals.refused > self.signals.refused {
            signals.queue_depth = signals.queue_depth.max(1.0);
        }

        self.note_queue(now, &signals);
        self.signals = signals;
        self.sampled = true;

        if self.pinned.is_some() {
            return None;
        }

        if let Some(decision) = self.lower_to_cap(now) {
            return Some(decision);
        }

        if self.spec.is_static() {
            return self.raise_to_floor(now).or_else(|| self.settle(now));
        }

        // Starting workers have all arrived: how long that took sets the
        // default minimum lifetime.

        if let Some(requested) = self.requested_at
            && self.signals.ready >= self.desired
        {
            self.time_to_ready = Some(now.saturating_duration_since(requested));
            self.requested_at = None;
        }

        let idle = self.idle(&self.signals);
        self.points.push_back(Point {
            at: now,
            idle,
            busy: self.signals.busy,
            in_use: self.in_use(&self.signals),
            full: if self.signals.loop_held_open {
                self.signals.loop_taken * self.signals.ready as f64
            } else {
                0.0
            },
            waits: [&self.signals.queue_buckets, &self.signals.loop_buckets]
                .map(|buckets| Waits::read(buckets, self.spec.wait_p95_ms)),
        });

        // Observations are kept a little past the longest window, so the
        // window is always covered whole whatever the tick's jitter.

        let keep = self
            .scale_in_window()
            .max(Duration::from_millis(self.spec.idle_reap_after_ms))
            + Duration::from_secs(5);

        while self
            .points
            .front()
            .is_some_and(|point| now.saturating_duration_since(point.at) > keep)
        {
            self.points.pop_front();
        }

        while self
            .reaps
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= BUDGET_WINDOW)
        {
            self.reaps.pop_front();
        }

        if self.reaps.is_empty() {
            self.lengthened = false;
        }

        let exhausted = self.reaps.len() >= self.spec.churn_budget as usize;

        if let Some(decision) = self.raise_to_floor(now) {
            return Some(decision);
        }

        if (self.signals.queue_depth > 0.0 || self.signals.busy > 0.0)
            && let Some(decision) = self.wake(now)
        {
            return Some(decision);
        }

        if let Some(decision) = self.scale_out(now, idle) {
            return Some(decision);
        }

        if exhausted {
            if self.suspended {
                return None;
            }

            self.suspended = true;
            self.lengthened = true;
            let reason = format!(
                "{} workers reaped in the last hour, the churn budget; scale-in is suspended and the scale-in window doubled until it recovers",
                self.reaps.len()
            );
            self.last = Some((now, format!("suspended: {reason}")));
            return Some(Decision::Suspended { reason });
        }

        self.suspended = false;
        self.scale_in(now)
    }

    /// Section 7.4: a group scaled to zero that a request is waiting for
    /// gets a worker at once, without waiting out a window; none when it
    /// has workers or is pinned.
    pub fn wake(&mut self, now: Instant) -> Option<Decision> {
        if self.desired > 0 || self.pinned.is_some() || self.spec.is_static() {
            return None;
        }

        let reason = "a request is waiting for a group scaled to zero".to_owned();
        self.desired = 1;
        self.last_step = 1;
        self.last_out = Some(now);
        self.requested_at = Some(now);
        self.out_since = None;
        self.decisions.0 += 1;
        self.last = Some((now, format!("woken: {reason}")));
        Some(Decision::ScaleOut { to: 1, reason })
    }

    /// Issue 712: a group over a cap drains the excess at once, rather
    /// than one worker per reap interval, since the cap is there to take
    /// load off something; the churn budget does not count these drains.
    fn lower_to_cap(&mut self, now: Instant) -> Option<Decision> {
        let cap = self.cap()?;

        if self.desired <= cap {
            return None;
        }

        let from = self.capacity.as_ref()?.cap_from.join(", ");
        let workers = if cap == 1 { "worker" } else { "workers" };
        let reason = format!("capped at {cap} {workers} by {from}");
        self.desired = cap;
        self.out_since = None;
        self.last_in = Some(now);
        self.decisions.1 += 1;
        self.last = Some((now, format!("scaled in to {cap}: {reason}")));
        Some(Decision::ScaleIn { to: cap, reason })
    }

    /// Section 7.5: bring the group up to a schedule's floor in staggered
    /// batches of max_step_up, each once the last has arrived and no
    /// sooner than a scale-out window after it. A group a cap held under
    /// its own floor or static count comes back the same way once the
    /// cap ends.
    fn raise_to_floor(&mut self, now: Instant) -> Option<Decision> {
        let floor = self.floor();

        if self.desired >= floor || self.desired > self.signals.ready {
            return None;
        }

        let sources = self
            .capacity
            .as_ref()
            .map(|capacity| capacity.sources.join(", "))
            .unwrap_or_default();

        let window = Duration::from_millis(self.spec.scale_out_window_ms);

        if self
            .last_out
            .is_some_and(|last| now.saturating_duration_since(last) < window)
        {
            return None;
        }

        let to = (self.desired + self.spec.max_step_up.max(1)).min(floor);

        let reason = if !sources.is_empty() {
            format!("raising toward the floor of {floor} that {sources} sets")
        } else if self.spec.is_static() {
            format!("back toward the static count of {floor}")
        } else {
            format!("raising toward min_workers {floor}")
        };

        self.last_step = to - self.desired;
        self.desired = to;
        self.last_out = Some(now);
        self.requested_at = Some(now);
        self.out_since = None;
        self.decisions.0 += 1;
        self.last = Some((now, format!("scaled out to {to}: {reason}")));
        Some(Decision::ScaleOut { to, reason })
    }

    /// A static group above its count, once a floor is over or a pin
    /// lifted: back down one worker per reap interval.
    fn settle(&mut self, now: Instant) -> Option<Decision> {
        let count = self.floor();

        if self.desired <= count
            || self.desired > self.signals.ready
            || self.capacity.as_ref().is_some_and(|capacity| capacity.hold)
        {
            return None;
        }

        let interval = Duration::from_millis(self.spec.reap_interval_ms);

        if self
            .last_in
            .is_some_and(|last| now.saturating_duration_since(last) < interval)
        {
            return None;
        }

        let to = self.desired - 1;
        let reason = format!("back toward the static count of {count}");
        self.desired = to;
        self.last_in = Some(now);
        self.decisions.1 += 1;
        self.last = Some((now, format!("scaled in to {to}: {reason}")));
        Some(Decision::ScaleIn { to, reason })
    }

    /// Keep the queue histogram, and that of the waits for the event
    /// loop, for the scale-out window and read the p95 of what arrived
    /// over it.
    fn note_queue(&mut self, now: Instant, signals: &Signals) {
        let window = Duration::from_millis(self.spec.scale_out_window_ms);
        self.queue_wait_p95_ms = p95_over(&mut self.queue, now, window, &signals.queue_buckets);
        self.loop_wait_p95_ms = p95_over(&mut self.loop_wait, now, window, &signals.loop_buckets);
        self.edge_lag_p95_ms = p95_over(&mut self.edge_lag, now, window, &signals.edge_lag_buckets);
    }

    /// How much of the ready workers is in use, in slots: the ones that
    /// requests hold.
    ///
    /// Issue 1364: an event loop offers far more slots than it has
    /// capacity to compute, and runs on one core, so the free slots of
    /// a group with one say little. Its workers are also as much in use
    /// as the share of a core each uses, when that is the larger share.
    ///
    /// The slots a connection holds open do no work, and one of them must
    /// not cost a spare group a worker, so spare mode leaves them out.
    /// They do run out, so target mode keeps the share of them taken
    /// under its target as well (issue 1384).
    fn in_use(&self, signals: &Signals) -> f64 {
        let taken = match self.spec.mode {
            ScalingMode::Target => signals.loop_taken * signals.total,
            _ => 0.0,
        };

        signals.working().max(taken).max(self.computing(signals))
    }

    /// The cores the workers of a group with an event loop use, in slots.
    fn computing(&self, signals: &Signals) -> f64 {
        match self.workers.cores {
            Some(cores) if signals.on_loop => cores.clamp(0.0, 1.0) * signals.total,
            _ => 0.0,
        }
    }

    /// Idle worker equivalents: the slots not wanted, over the slots a
    /// worker offers, plus the workers still starting, which are
    /// capacity on the way. Requests waiting at the edge count as wanted
    /// slots, so a saturated group reads as short by that many.
    fn idle(&self, signals: &Signals) -> f64 {
        let per_worker = self.slots_per_worker(signals);
        let pending = self.desired.saturating_sub(signals.ready) as f64;

        if per_worker <= 0.0 {
            return pending;
        }

        let wanted = self.in_use(signals) + signals.queue_depth;
        (signals.total - wanted) / per_worker + pending
    }

    /// How far under `min_spare` a group's idle workers may fall before
    /// it is short. Only a group with an event loop has any: its idle
    /// workers are read from the CPU its workers use, which is never
    /// quite none while a request is in flight, so without it one
    /// request would add a worker to a group of one.
    fn spare_slack(&self) -> f64 {
        if self.signals.on_loop {
            LOOP_SPARE_SLACK
        } else {
            0.0
        }
    }

    /// The wait that is over the group's `wait_p95`, when one is: its
    /// p95 in milliseconds and where the requests waited.
    fn over_wait(&self) -> Option<(f64, &'static str)> {
        let limit = self.spec.wait_p95_ms? as f64;

        let queued = self
            .queue_wait_p95_ms
            .map(|p95| (p95, "in the edge's queue"));

        let on_loop = self
            .loop_wait_p95_ms
            .map(|p95| (p95, "for the workers' event loops"));

        [queued, on_loop]
            .into_iter()
            .flatten()
            .filter(|(p95, _)| *p95 > limit)
            .max_by(|left, right| left.0.total_cmp(&right.0))
    }

    fn slots_per_worker(&self, signals: &Signals) -> f64 {
        if signals.ready > 0 && signals.total > 0.0 {
            signals.total / signals.ready as f64
        } else {
            signals.slots_per_worker
        }
    }

    /// The scale-in window, doubled while the churn budget recovers.
    fn scale_in_window(&self) -> Duration {
        let window = Duration::from_millis(self.spec.scale_in_window_ms);

        if self.lengthened { window * 2 } else { window }
    }

    /// The target utilization as a fraction.
    fn target(&self) -> f64 {
        self.spec.slot_utilization_percent as f64 / 100.0
    }

    /// Workers that this many slots in use would occupy at the target
    /// utilization.
    fn workers_for(&self, in_use: f64, per_worker: f64) -> u32 {
        if per_worker <= 0.0 {
            return 0;
        }

        (in_use / (self.target() * per_worker)).ceil() as u32
    }

    /// Section 7.4: scale out once a rule has held for its window, by a
    /// doubling step bounded by max_step_up, no sooner than a window
    /// after the last.
    fn scale_out(&mut self, now: Instant, idle: f64) -> Option<Decision> {
        let per_worker = self.slots_per_worker(&self.signals);
        let pending = self.desired.saturating_sub(self.signals.ready) as f64;
        let capacity = self.signals.total + pending * per_worker;

        let in_use = self.in_use(&self.signals);

        let utilization = if capacity > 0.0 {
            in_use / capacity
        } else {
            0.0
        };

        // The share of the loops' slots taken, with those of the workers on
        // their way.

        let taken = if self.signals.loop_held_open && capacity > 0.0 {
            self.signals.loop_taken * self.signals.total / capacity
        } else {
            0.0
        };

        let over_wait = self.over_wait();

        let waiting = over_wait.map(|(p95, place)| {
            format!(
                "wait p95 {} {place}, over the limit of {} ms",
                describe_p95(p95, QUEUE_LARGEST_MS),
                self.spec.wait_p95_ms.unwrap_or(0)
            )
        });

        // A group scaled to zero stays there until a request wakes it.

        if self.desired == 0 {
            self.out_since = None;
            return None;
        }

        let (short, why) = match self.spec.mode {
            ScalingMode::Spare => {
                if idle < self.spec.min_spare as f64 - self.spare_slack() {
                    (
                        true,
                        if idle < 0.0 {
                            format!("short by {:.2} workers", -idle)
                        } else {
                            format!(
                                "{idle:.2} idle workers, under min_spare {}",
                                self.spec.min_spare
                            )
                        },
                    )
                } else if taken >= LOOP_SLOTS_FULL {
                    (
                        true,
                        format!(
                            "{:.0}% of the event loops' slots taken, by connections held open among others",
                            taken * 100.0
                        ),
                    )
                } else if let Some(waiting) = waiting {
                    (true, waiting)
                } else {
                    (false, String::new())
                }
            }
            ScalingMode::Target => {
                if utilization > self.target() {
                    (
                        true,
                        format!(
                            "{:.0}% of {}, over the target of {}%",
                            utilization * 100.0,
                            if self.signals.on_loop && self.computing(&self.signals) >= in_use {
                                "the workers' event loops in use, by the core each uses"
                            } else {
                                "slots busy"
                            },
                            self.spec.slot_utilization_percent
                        ),
                    )
                } else if let Some(waiting) = waiting {
                    (true, waiting)
                } else {
                    (false, String::new())
                }
            }
            ScalingMode::Static => (false, String::new()),
        };

        self.short_at_ceiling = short && self.desired >= self.ceiling();

        if !short || self.desired >= self.ceiling() {
            self.out_since = None;
            return None;
        }

        let since = *self.out_since.get_or_insert(now);
        let window = Duration::from_millis(self.spec.scale_out_window_ms);

        if now.saturating_duration_since(since) < window {
            return None;
        }

        if self
            .last_out
            .is_some_and(|last| now.saturating_duration_since(last) < window)
        {
            return None;
        }

        // The step covers what the signals say is missing; while requests
        // wait at the edge, or too long for it or for an event loop, the
        // group is saturated and the signals cannot say how much more is
        // wanted, so each step soon after the last doubles it (section
        // 7.2).

        let hold = Duration::from_millis(self.spec.hold_after_growth_ms);
        let saturated = self.signals.queue_depth > 0.0 || over_wait.is_some();

        let doubling = match self.last_out {
            Some(last) if saturated && now.saturating_duration_since(last) < hold => {
                self.last_step * 2
            }
            _ => 1,
        };

        let shortfall = match self.spec.mode {
            ScalingMode::Spare => (self.spec.min_spare as f64 - idle).ceil().max(0.0) as u32,
            _ => self
                .workers_for(in_use + self.signals.queue_depth, per_worker)
                .saturating_sub(self.desired),
        };

        let step = doubling.max(shortfall).max(1).min(self.spec.max_step_up);
        let to = (self.desired + step).min(self.ceiling());
        let reason = format!(
            "{why} for {}",
            muru_config::format_duration(now.saturating_duration_since(since))
        );
        self.desired = to;
        self.last_out = Some(now);
        self.last_step = step;
        self.requested_at = Some(now);
        self.out_since = None;
        self.decisions.0 += 1;
        self.last = Some((now, format!("scaled out to {to}: {reason}")));
        Some(Decision::ScaleOut { to, reason })
    }

    /// Section 7.4: scale in one worker when every condition has held
    /// over the window, judged by the peak of the window.
    fn scale_in(&mut self, now: Instant) -> Option<Decision> {
        if self.desired <= self.floor()
            || self.desired > self.signals.ready
            || self.capacity.as_ref().is_some_and(|capacity| capacity.hold)
        {
            return None;
        }

        let hold = Duration::from_millis(self.spec.hold_after_growth_ms);

        if self
            .last_out
            .is_some_and(|last| now.saturating_duration_since(last) < hold)
        {
            return None;
        }

        let interval = Duration::from_millis(self.spec.reap_interval_ms);

        if self
            .last_in
            .is_some_and(|last| now.saturating_duration_since(last) < interval)
        {
            return None;
        }

        let min_lifetime = self.spec.min_lifetime_ms.map_or_else(
            || {
                self.time_to_ready.map_or(MIN_LIFETIME_FLOOR, |ready| {
                    (ready * 30).max(MIN_LIFETIME_FLOOR)
                })
            },
            Duration::from_millis,
        );

        if self.signals.youngest.is_some_and(|age| age < min_lifetime) {
            return None;
        }

        let window = self.scale_in_window();

        // Issue 1364: a group whose requests waited longer than its
        // limit is short of workers, however few of its slots are busy.
        // The waits are judged over the whole window, since over a few
        // seconds of a quiet group the 95th percentile is its one
        // longest wait.

        let kept = self
            .points
            .iter()
            .find(|point| now.saturating_duration_since(point.at) <= window);

        if let (Some(first), Some(last)) = (kept, self.points.back())
            && last
                .waits
                .iter()
                .zip(&first.waits)
                .any(|(now, before)| now.p95_over_since(before))
        {
            return None;
        }

        let idle_after = Duration::from_millis(self.spec.idle_reap_after_ms);
        let covered = |window: Duration| -> Option<Vec<Point>> {
            let oldest = self.points.front()?;

            if now.saturating_duration_since(oldest.at) < window {
                return None;
            }

            Some(
                self.points
                    .iter()
                    .filter(|point| now.saturating_duration_since(point.at) <= window)
                    .copied()
                    .collect(),
            )
        };
        let per_worker = self.slots_per_worker(&self.signals);

        let reason = match self.spec.mode {
            ScalingMode::Spare => {
                // Issue 1384: the workers left must have the slots for
                // the connections held open.

                let full = self
                    .points
                    .iter()
                    .filter(|point| now.saturating_duration_since(point.at) <= window)
                    .map(|point| point.full)
                    .fold(0.0, f64::max);

                if full > LOOP_SLOTS_FULL * (self.desired - 1) as f64 {
                    return None;
                }

                let least_idle = covered(window).map(|points| {
                    points
                        .iter()
                        .map(|point| point.idle)
                        .fold(f64::INFINITY, f64::min)
                });
                let all_idle = covered(idle_after)
                    .is_some_and(|points| points.iter().all(|point| point.busy == 0.0));

                if let Some(least) = least_idle.filter(|least| *least > self.spec.max_spare as f64)
                {
                    format!(
                        "at least {least:.2} idle workers over the last {}, over max_spare {}",
                        muru_config::format_duration(window),
                        self.spec.max_spare
                    )
                } else if all_idle {
                    format!(
                        "no request for {}",
                        muru_config::format_duration(idle_after)
                    )
                } else {
                    return None;
                }
            }
            ScalingMode::Target => {
                let points = covered(window)?;
                let peak = points.iter().map(|point| point.in_use).fold(0.0, f64::max);
                let held = points.iter().any(|point| point.busy > 0.0);

                // The last worker goes only when the floor allows it and
                // nothing was busy over the window, a connection held
                // open included. The little CPU a worker uses with no
                // request does not keep it.

                let needed = if held {
                    self.workers_for(peak, per_worker).max(1)
                } else {
                    u32::from(self.floor() > 0)
                };

                if needed >= self.desired {
                    return None;
                }

                let peak = if self.signals.on_loop && per_worker > 0.0 {
                    format!("{:.2} workers in use", peak / per_worker)
                } else {
                    format!("{peak:.0} slots busy")
                };

                format!(
                    "at most {peak} over the last {}, which {needed} workers carry at {}%",
                    muru_config::format_duration(window),
                    self.spec.slot_utilization_percent
                )
            }
            ScalingMode::Static => return None,
        };

        let to = self.desired - 1;
        self.desired = to;
        self.last_in = Some(now);
        self.reaps.push_back(now);
        self.decisions.1 += 1;
        self.last = Some((now, format!("scaled in to {to}: {reason}")));
        Some(Decision::ScaleIn { to, reason })
    }
}

/// Section 7.4: one worker group's autoscaler and what was last asked of
/// the host for it. The daemon and `muructl serve` drive it the same way
/// each second: [`GroupScaling::observe`] on the edge's samples, the
/// scale-outs it asks for admitted against a budget, the answer given to
/// [`GroupScaling::admitted`], and [`GroupScaling::wanted`] for the count
/// to ask of the host.
#[derive(Debug)]
pub struct GroupScaling {
    /// The group's name.
    pub name: String,
    /// Its autoscaler.
    pub scaler: Scaler,
    /// Slots a worker offers before any is routed to: its threads, or
    /// its event loop's concurrency.
    pub slots_per_worker: f64,
    /// The count last asked of the host, so a count the host has not
    /// reached yet is not asked for again every second.
    pub requested: Option<u32>,
    /// The threads a worker can run Python on at once without a GIL,
    /// for its CPU share (section 7.3).
    pub threads: u32,
    /// The soft memory limit and what it measures, when one is set.
    pub memory_limit: Option<(muru_config::Measure, u64)>,
    /// The hard memory limit, when one is set: what a worker counts as
    /// against a budget (issue 384).
    pub hard_limit: Option<u64>,
    /// The last scale-out the budget held back: the count asked for, the
    /// count given and the limit, so each is one event.
    pub denied: Option<(u32, u32, crate::budget::Limit)>,
    /// The group's `max_surge` (section 7.8): the most its surge
    /// allowance can be.
    pub max_surge: u32,
    /// The count the group started with, when its release was deployed
    /// with one below its `processes` (issue 964): the count it keeps
    /// while the release takes no traffic.
    pub initial: Option<u32>,
}

/// What one second's observation of a group comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Nothing to do.
    Nothing,
    /// A scale-out, to admit against the budget before it is carried
    /// out.
    Ask {
        /// The count the group was being brought to.
        from: u32,
        /// The count it asks for.
        to: u32,
        /// Why, with the diagnosis.
        reason: String,
    },
    /// An event to raise as it is, its kind, level and message: a
    /// scale-in, an advisory group's recommendation, or a suspension.
    Event(&'static str, &'static str, String),
}

impl GroupScaling {
    /// A group's scaling, with `current` workers, before it is sized for
    /// its interface.
    pub fn new(
        name: &str,
        spec: ScalingSpec,
        current: u32,
        memory_limit: Option<(muru_config::Measure, u64)>,
    ) -> Self {
        Self {
            name: name.to_owned(),
            scaler: Scaler::new(spec, current),
            slots_per_worker: 0.0,
            requested: None,
            threads: 0,
            memory_limit,
            hard_limit: None,
            denied: None,
            max_surge: muru_config::DEFAULT_MAX_SURGE,
            initial: None,
        }
    }

    /// Whether the group is at its most workers and its signals ask for
    /// more (issue 123's `scaling_at_max`).
    pub fn at_max_wanting_more(&self) -> bool {
        self.scaler.at_max_wanting_more()
    }

    /// Whether the node's budget refuses a scale-out the group wants (issue
    /// 123's `scaling_denied`).
    pub fn denied(&self) -> bool {
        self.denied.is_some()
    }

    /// Take one second's samples for the group of release `app@id`, with
    /// `ready` workers routed to, the youngest that long ready, and what
    /// schedules and overlays set over its policy.
    #[allow(clippy::too_many_arguments)]
    pub fn observe(
        &mut self,
        now: Instant,
        samples: &[Sample],
        app: &str,
        id: &str,
        ready: u32,
        youngest: Option<Duration>,
        capacity: Option<Capacity>,
    ) -> Step {
        let advisory = self.scaler.spec().advisory;
        self.scaler.set_capacity(capacity);

        if advisory {
            self.scaler.sync(ready);
        }

        let before = self.scaler.desired();
        let signals = Signals::from_samples(
            samples,
            app,
            id,
            &self.name,
            ready,
            self.slots_per_worker,
            youngest,
        );

        match self.scaler.observe(now, signals) {
            Some(Decision::ScaleOut { to, reason }) if !advisory => Step::Ask {
                from: before,
                to,
                reason: format!("{reason}; {}", describe_diagnosis(&self.scaler.diagnosis())),
            },
            Some(Decision::ScaleOut { to, reason } | Decision::ScaleIn { to, reason }) => {
                let diagnosis = self.scaler.diagnosis();

                Step::Event(
                    "scaling.decision",
                    "info",
                    decision_message(
                        &self.name,
                        ready,
                        to,
                        &format!("{reason}; {}", describe_diagnosis(&diagnosis)),
                        advisory,
                    ),
                )
            }
            Some(Decision::Suspended { reason }) => Step::Event(
                "churn_budget.exhausted",
                "warning",
                format!("{}: {reason}", self.name),
            ),
            None => Step::Nothing,
        }
    }

    /// What the budget made of a scale-out from `from` to `asked`: `to`
    /// admitted, held back by `limit` when it was fewer, `held` saying by
    /// what. Returns the events to raise.
    #[allow(clippy::too_many_arguments)]
    pub fn admitted(
        &mut self,
        now: Instant,
        ready: u32,
        from: u32,
        asked: u32,
        to: u32,
        limit: Option<crate::budget::Limit>,
        held: &str,
        reason: &str,
        priority: Option<i32>,
    ) -> Vec<(&'static str, &'static str, String)> {
        let mut events = Vec::new();

        match limit {
            Some(limit) => {
                self.scaler.limit(from, to, now, held);
                let denial = (asked, to, limit);

                if self.denied != Some(denial) {
                    self.denied = Some(denial);
                    let priority = priority
                        .map_or_else(String::new, |priority| format!(", at priority {priority}"));

                    events.push((
                        "scaling.denied_by_budget",
                        "warning",
                        format!(
                            "{}: {} of the {} more workers asked for fit {held}{priority}",
                            self.name,
                            to - from,
                            asked - from
                        ),
                    ));
                }
            }
            None => self.denied = None,
        }

        if to > from {
            events.push((
                "scaling.decision",
                "info",
                decision_message(&self.name, ready, to, reason, false),
            ));
        }

        events
    }

    /// The count to ask of the host, once, when the group is being
    /// brought to one it does not have.
    pub fn wanted(&mut self, ready: u32) -> Option<u32> {
        let desired = self.scaler.desired();

        if self.scaler.spec().advisory || desired == ready || self.requested == Some(desired) {
            return None;
        }

        self.requested = Some(desired);
        Some(desired)
    }
}

/// Sections 7.3 and 7.4: what one worker offers before the edge has
/// counted any, and the threads it runs Python on at once without a GIL,
/// by the interface the release's default mount runs as: its threads for
/// WSGI, and for ASGI its event loop's concurrency, and its sync threads
/// with the loop's own. gRPC calls are held on the event loop too
/// (section 6.13).
pub fn worker_size(
    interface: muru_config::Interface,
    threads: u32,
    sync_threads: u32,
    concurrency: u32,
) -> (f64, u32) {
    match interface {
        muru_config::Interface::Asgi | muru_config::Interface::Grpc => {
            (concurrency as f64, sync_threads + 1)
        }
        muru_config::Interface::Wsgi | muru_config::Interface::Auto => (threads as f64, threads),
    }
}

/// A scaler's diagnosis as the end of a decision's reason.
pub fn describe_diagnosis(diagnosis: &Diagnosis) -> String {
    if diagnosis.advice.is_empty() {
        format!("diagnosis: {}", diagnosis.summary)
    } else {
        format!(
            "diagnosis: {}; for the next release, {}",
            diagnosis.summary, diagnosis.advice
        )
    }
}

/// A decision as its event says it.
pub fn decision_message(group: &str, from: u32, to: u32, reason: &str, advisory: bool) -> String {
    let verb = if to > from { "scale out" } else { "scale in" };

    if advisory {
        format!("advisory: would {verb} {group} from {from} to {to} workers: {reason}")
    } else {
        format!("{group}: {verb} from {from} to {to} workers: {reason}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const MINUTE: Duration = Duration::from_secs(60);

    /// A worker group under a scaler, driven through a load shape one
    /// second at a time: forked workers arrive ready two seconds after
    /// they are asked for, and a drained one leaves at once.
    struct Group {
        scaler: Scaler,
        start: Instant,
        ready: u32,
        arriving: Vec<(Instant, u32)>,
        started: Vec<Instant>,
        per_worker: f64,
        log: Vec<(Duration, Decision)>,
    }

    impl Group {
        fn new(spec: ScalingSpec, ready: u32, per_worker: f64) -> Self {
            let start = Instant::now();
            Self {
                scaler: Scaler::new(spec, ready),
                start,
                ready,
                arriving: Vec::new(),
                started: vec![start - MINUTE * 30; ready as usize],
                per_worker,
                log: Vec::new(),
            }
        }

        /// Run the shape for `length`, where `load` is busy slots at an
        /// offset, and return the offset the run ended at.
        fn run(&mut self, from: Duration, length: Duration, load: impl Fn(Duration) -> f64) {
            let mut offset = from;

            while offset < from + length {
                let now = self.start + offset;
                let mut arrived = Vec::new();

                self.arriving.retain(|(at, count)| {
                    if *at <= now {
                        arrived.push(*count);
                        false
                    } else {
                        true
                    }
                });

                for count in arrived {
                    self.ready += count;
                    self.started
                        .extend(std::iter::repeat_n(now, count as usize));
                }

                while self.ready > self.scaler.desired() {
                    self.ready -= 1;
                    self.started.pop();
                }

                let total = self.ready as f64 * self.per_worker;
                let demand = load(offset);
                let busy = demand.min(total);
                let signals = Signals {
                    busy,
                    total,
                    queue_depth: demand - busy,
                    ready: self.ready,
                    slots_per_worker: self.per_worker,
                    youngest: self
                        .started
                        .last()
                        .map(|at| now.saturating_duration_since(*at)),
                    ..Signals::default()
                };

                if let Some(decision) = self.scaler.observe(now, signals) {
                    if let Decision::ScaleOut { to, .. } = &decision {
                        let coming: u32 = self.arriving.iter().map(|(_, count)| count).sum();
                        self.arriving
                            .push((now + SECOND * 2, to - self.ready - coming));
                    }

                    self.log.push((offset, decision));
                }

                offset += SECOND;
            }
        }

        fn outs(&self) -> Vec<(Duration, u32)> {
            self.log
                .iter()
                .filter_map(|(at, decision)| match decision {
                    Decision::ScaleOut { to, .. } => Some((*at, *to)),
                    _ => None,
                })
                .collect()
        }

        fn ins(&self) -> Vec<(Duration, u32)> {
            self.log
                .iter()
                .filter_map(|(at, decision)| match decision {
                    Decision::ScaleIn { to, .. } => Some((*at, *to)),
                    _ => None,
                })
                .collect()
        }

        fn suspensions(&self) -> usize {
            self.log
                .iter()
                .filter(|(_, decision)| matches!(decision, Decision::Suspended { .. }))
                .count()
        }
    }

    fn spare() -> ScalingSpec {
        ScalingSpec {
            mode: ScalingMode::Spare,
            min_workers: 1,
            max_workers: 8,
            min_spare: 1,
            max_spare: 3,
            ..ScalingSpec::default()
        }
    }

    #[test]
    fn the_slots_are_reported_once_the_group_is_sampled() {
        let mut scaler = Scaler::new(spare(), 1);
        let now = Instant::now();
        let status = scaler.status(now);
        assert_eq!((status.busy, status.total, status.idle), (None, None, None));
        assert_eq!(status.ready, 1);

        scaler.observe(
            now,
            Signals {
                busy: 0.0,
                total: 2.0,
                ready: 1,
                slots_per_worker: 2.0,
                ..Signals::default()
            },
        );

        let status = scaler.status(now);
        assert_eq!((status.busy, status.total), (Some(0.0), Some(2.0)));
        assert_eq!(status.idle, Some(1.0));
    }

    #[test]
    fn a_step_in_load_scales_out_quickly_and_back_in_slowly() {
        let mut group = Group::new(spare(), 1, 1.0);
        let quiet = SECOND * 10;
        let busy = MINUTE * 20;
        group.run(Duration::ZERO, quiet, |_| 0.0);
        assert!(group.log.is_empty(), "{:?}", group.log);

        group.run(quiet, busy, |_| 4.0);
        let outs = group.outs();
        assert_eq!(outs.len(), 1, "{outs:?}");
        assert_eq!(outs[0].0, quiet + SECOND * 5, "after the scale-out window");
        assert_eq!(outs[0].1, 5, "four wanted plus one spare, in one step");
        assert!(group.ins().is_empty(), "no scale-in under load");

        group.run(quiet + busy, MINUTE * 60, |_| 0.0);
        let ins = group.ins();
        assert_eq!(group.scaler.desired(), 1, "{ins:?}");
        assert!(
            ins[0].0 >= quiet + busy + MINUTE * 10,
            "the scale-in window must pass first: {ins:?}"
        );

        for pair in ins.windows(2) {
            assert!(
                pair[1].0 - pair[0].0 >= MINUTE,
                "one reap per interval: {ins:?}"
            );
        }

        assert_eq!(ins.len(), 4);
        assert_eq!(group.suspensions(), 0);
        assert_eq!(
            group
                .scaler
                .status(group.start + quiet + busy + MINUTE * 60)
                .reaps,
            4
        );
    }

    #[test]
    fn a_sawtooth_never_scales_in() {
        let mut group = Group::new(spare(), 1, 1.0);
        let sawtooth = |at: Duration| {
            if (at.as_secs() / 120).is_multiple_of(2) {
                4.0
            } else {
                0.0
            }
        };
        group.run(Duration::ZERO, MINUTE * 120, sawtooth);
        assert!(group.ins().is_empty(), "{:?}", group.log);
        assert_eq!(group.scaler.desired(), 5);
        assert!(
            group.outs().iter().all(|(at, _)| *at < MINUTE * 3),
            "{:?}",
            group.outs()
        );
    }

    #[test]
    fn bursts_shorter_than_the_window_are_ignored() {
        let mut group = Group::new(spare(), 2, 1.0);
        group.run(Duration::ZERO, MINUTE * 10, |at| {
            if at.as_secs() % 30 < 2 { 4.0 } else { 0.0 }
        });
        assert!(group.outs().is_empty(), "{:?}", group.log);
    }

    #[test]
    fn a_queue_under_a_worker_s_concurrency_is_short_by_one_worker_at_most() {
        // No worker is ready, so a worker is taken to offer what the
        // daemon sized it as: 40 requests waiting for a group scaled to
        // zero are one worker's worth for an event loop of 1000, and
        // ten workers' worth when it is taken for four threads.

        let scaler = Scaler::new(spare(), 0);
        let waiting = |slots_per_worker: f64| {
            scaler.idle(&Signals {
                queue_depth: 40.0,
                slots_per_worker,
                ..Signals::default()
            })
        };

        assert!(waiting(1000.0) >= -1.0, "{}", waiting(1000.0));
        assert_eq!(waiting(4.0), -10.0);
    }

    #[test]
    fn a_ramp_grows_by_doubling_steps_bounded_by_max_step_up() {
        let spec = ScalingSpec {
            max_workers: 32,
            min_spare: 2,
            max_spare: 6,
            ..spare()
        };
        let mut group = Group::new(spec, 1, 1.0);
        group.run(Duration::ZERO, MINUTE * 3, |at| {
            (at.as_secs() as f64).min(25.0)
        });
        let outs = group.outs();
        let mut previous = 1;
        let mut steps = Vec::new();

        for (_, to) in &outs {
            steps.push(to - previous);
            previous = *to;
        }

        assert!(steps.iter().all(|step| *step <= 4), "{steps:?}");
        assert!(steps.iter().any(|step| *step > 1), "{steps:?}");
        assert!(
            (27..=32).contains(&group.scaler.desired()),
            "25 wanted plus two spare: {outs:?}"
        );
    }

    #[test]
    fn the_churn_budget_suspends_scale_in_for_the_hour() {
        let spec = ScalingSpec {
            scale_in_window_ms: 10_000,
            idle_reap_after_ms: 10_000,
            hold_after_growth_ms: 0,
            reap_interval_ms: 1_000,
            min_lifetime_ms: Some(0),
            churn_budget: 3,
            ..spare()
        };
        let mut group = Group::new(spec, 8, 1.0);
        group.run(Duration::ZERO, MINUTE * 2, |_| 0.0);
        assert_eq!(group.ins().len(), 3, "{:?}", group.log);
        assert_eq!(group.suspensions(), 1);
        assert_eq!(group.scaler.desired(), 5);

        group.run(MINUTE * 2, MINUTE * 57, |_| 0.0);
        assert_eq!(
            group.ins().len(),
            3,
            "suspended for the hour: {:?}",
            group.log
        );

        group.run(MINUTE * 59, MINUTE * 3, |_| 0.0);
        assert!(group.ins().len() > 3, "{:?}", group.log);
        assert_eq!(group.suspensions(), 2, "the budget is spent again");
    }

    #[test]
    fn target_mode_tracks_utilization_both_ways() {
        let spec = ScalingSpec {
            mode: ScalingMode::Target,
            min_workers: 1,
            max_workers: 8,
            slot_utilization_percent: 50,
            ..ScalingSpec::default()
        };
        let mut group = Group::new(spec, 2, 4.0);
        group.run(Duration::ZERO, MINUTE, |_| 7.0);
        let outs = group.outs();
        assert_eq!(outs.len(), 1, "{outs:?}");
        assert_eq!(outs[0].1, 4, "seven busy slots at 50% of four per worker");

        group.run(MINUTE, MINUTE * 20, |_| 0.0);
        assert_eq!(group.scaler.desired(), 1, "{:?}", group.log);
    }

    #[test]
    fn a_refused_request_is_wanted_capacity_as_one_that_waits_is() {
        // Issue 1509: another application's requests have every place in
        // the edge's queue, so this one's are refused as they come and
        // none of them waits.

        let start = Instant::now();
        let first_step = |refused_a_second: f64| {
            let mut scaler = Scaler::new(spare(), 1);

            (0..30)
                .find_map(|second| {
                    scaler.observe(
                        start + SECOND * second,
                        Signals {
                            busy: 1.0,
                            total: 1.0,
                            ready: 1,
                            slots_per_worker: 1.0,
                            refused: 100.0 + refused_a_second * f64::from(second),
                            ..Signals::default()
                        },
                    )
                })
                .map(|decision| match decision {
                    Decision::ScaleOut { to, .. } => to,
                    _ => panic!("the group did not grow"),
                })
        };

        // Those refused before the daemon looked say nothing of now.

        assert_eq!(first_step(0.0), Some(2));
        assert_eq!(first_step(5.0), Some(3));
    }

    #[test]
    fn a_scale_out_the_budget_holds_back_is_asked_for_again_after_a_window() {
        let mut scaler = Scaler::new(spare(), 1);
        let start = Instant::now();
        let saturated = Signals {
            busy: 1.0,
            total: 1.0,
            queue_depth: 3.0,
            ready: 1,
            slots_per_worker: 1.0,
            ..Signals::default()
        };
        let mut asked = Vec::new();

        for second in 0..20 {
            let now = start + SECOND * second;

            if let Some(Decision::ScaleOut { to, .. }) = scaler.observe(now, saturated.clone()) {
                asked.push((second, to));
                scaler.limit(1, 1, now, "the node's worker budget is full");
            }
        }

        assert_eq!(asked, [(5, 5), (11, 5), (17, 5)]);
        assert_eq!(scaler.desired(), 1);

        let status = scaler.status(start + SECOND * 20);
        assert_eq!(status.decisions, (0, 0));
        assert!(status.last.unwrap().1.starts_with("held at 1"));

        // Given part of a step, the group holds what it was given.

        scaler.observe(start + SECOND * 25, saturated);
        scaler.limit(1, 3, start + SECOND * 25, "the node's memory budget");
        assert_eq!(scaler.desired(), 3);
        assert_eq!(scaler.status(start + SECOND * 25).decisions, (1, 0));
    }

    #[test]
    fn a_group_with_no_floor_scales_to_zero_and_a_request_wakes_it() {
        let spec = ScalingSpec {
            min_workers: 0,
            idle_reap_after_ms: 10_000,
            reap_interval_ms: 1_000,
            min_lifetime_ms: Some(1_000),
            hold_after_growth_ms: 1_000,
            ..spare()
        };
        let mut group = Group::new(spec, 2, 1.0);
        group.run(Duration::ZERO, MINUTE, |_| 0.0);
        assert_eq!(group.scaler.desired(), 0, "{:?}", group.log);
        assert_eq!(group.ins().len(), 2);
        let idle_until = group.ins()[0].0;
        assert!(idle_until >= SECOND * 10, "{:?}", group.ins());

        // Idle at zero, it stays there: the spare rule wants nothing of a
        // group nobody is calling.

        group.run(MINUTE, MINUTE, |_| 0.0);
        assert_eq!(group.outs(), []);

        // A request waits: a worker at once, without a window.

        group.run(MINUTE * 2, SECOND * 2, |_| 1.0);
        assert_eq!(group.outs(), [(MINUTE * 2, 1)]);
    }

    #[test]
    fn a_pin_overrides_the_autoscaler() {
        let mut group = Group::new(spare(), 1, 1.0);
        group.scaler.pin(3, group.start);
        group.ready = 3;
        group.run(Duration::ZERO, MINUTE, |_| 8.0);
        assert!(group.log.is_empty(), "{:?}", group.log);
        assert_eq!(
            (group.scaler.desired(), group.scaler.pinned()),
            (3, Some(3))
        );

        group.scaler.unpin(group.start + MINUTE);
        group.run(MINUTE, MINUTE, |_| 8.0);
        assert!(!group.outs().is_empty());
    }

    // Issue 964: a group kept at the count its release started with.

    #[test]
    fn a_group_is_held_at_its_initial_count_under_a_pin_and_grows_once_released() {
        let fixed = ScalingSpec {
            max_workers: 4,
            scale_out_window_ms: 1000,
            ..ScalingSpec::default()
        };
        assert!(fixed.is_static());
        let mut group = Group::new(fixed, 1, 1.0);
        let start = group.start;

        // Held, the count wanted is the initial one and nothing is
        // decided; holding it again changes nothing.

        assert!(!group.scaler.hold_at(1, start));
        assert_eq!(group.scaler.desired(), 1);

        // A pin stands over the hold, and the count comes back to the
        // initial one when the pin is lifted.

        group.scaler.pin(3, start);
        assert!(!group.scaler.hold_at(1, start));
        assert_eq!(group.scaler.desired(), 3);
        group.scaler.unpin(start);
        assert!(group.scaler.hold_at(1, start));
        assert_eq!(group.scaler.desired(), 1);
        assert!(
            group
                .scaler
                .status(start)
                .last
                .is_some_and(|(_, what)| what.contains("held at its initial count of 1"))
        );

        // No longer held, the group is brought to the count it is
        // declared with as a group under its static count is, which the
        // budget admits as a scale-up.

        group.ready = 1;
        group.run(Duration::ZERO, MINUTE, |_| 0.0);
        assert_eq!(group.scaler.desired(), 4);
        assert!(!group.outs().is_empty());
    }

    #[test]
    fn a_scheduled_floor_is_reached_in_batches_and_holds_scale_in() {
        let mut group = Group::new(spare(), 1, 1.0);
        group.scaler.set_capacity(Some(Capacity {
            floor: 10,
            ceiling: 12,
            hold: true,
            sources: vec!["shop.black-friday".to_owned()],
            ..Capacity::default()
        }));
        group.run(Duration::ZERO, MINUTE, |_| 0.0);

        // Batches of max_step_up, each once the last has arrived.

        let outs: Vec<u32> = group.outs().iter().map(|(_, to)| *to).collect();
        assert_eq!(outs, [5, 9, 10]);
        assert!(group.outs()[1].0 - group.outs()[0].0 >= SECOND * 2);
        assert_eq!(group.scaler.ceiling(), 12);

        // Idle, but held for the window.

        group.run(MINUTE, MINUTE * 30, |_| 0.0);
        assert!(group.ins().is_empty(), "{:?}", group.ins());

        // After it, scale-in follows the usual slow rules down to the
        // policy's own floor.

        group.scaler.set_capacity(None);
        group.run(MINUTE * 31, MINUTE * 30, |_| 0.0);
        assert!(!group.ins().is_empty());
        assert!(group.scaler.desired() < 10);
        assert!(
            group
                .ins()
                .windows(2)
                .all(|pair| pair[1].0 - pair[0].0 >= MINUTE)
        );
    }

    #[test]
    fn a_static_group_takes_a_floor_and_settles_back_after() {
        let fixed = ScalingSpec {
            max_workers: 2,
            ..ScalingSpec::default()
        };
        let mut group = Group::new(fixed, 2, 1.0);
        group.run(Duration::ZERO, MINUTE, |_| 1.0);
        assert!(group.log.is_empty());

        group.scaler.set_capacity(Some(Capacity {
            floor: 4,
            sources: vec!["shop.weekday".to_owned()],
            ..Capacity::default()
        }));
        group.run(MINUTE, MINUTE, |_| 1.0);
        assert_eq!(group.outs().last().map(|(_, to)| *to), Some(4));

        group.scaler.set_capacity(None);
        group.run(MINUTE * 2, MINUTE * 3, |_| 1.0);
        assert_eq!(
            group.ins().iter().map(|(_, to)| *to).collect::<Vec<_>>(),
            [3, 2]
        );
        assert_eq!(group.scaler.desired(), 2);
    }

    fn capped(cap: u32, floor: u32) -> Option<Capacity> {
        Some(Capacity {
            floor,
            sources: if floor > 0 {
                vec!["shop.weekday".to_owned()]
            } else {
                Vec::new()
            },
            cap,
            cap_from: vec!["db-struggling".to_owned()],
            ..Capacity::default()
        })
    }

    #[test]
    fn a_cap_drains_the_excess_at_once_and_wins_over_a_floor() {
        let mut group = Group::new(spare(), 8, 1.0);
        group.ready = 8;

        // Busy, the group would grow, but a cap below what it has takes
        // it down to the cap at once, and keeps it there.

        group.scaler.set_capacity(capped(3, 6));
        group.run(Duration::ZERO, MINUTE, |_| 8.0);
        assert_eq!(group.ins(), [(Duration::ZERO, 3)], "{:?}", group.log);
        assert!(group.outs().is_empty(), "{:?}", group.log);
        assert_eq!((group.scaler.floor(), group.scaler.ceiling()), (3, 3));
        assert!(group.scaler.at_max_wanting_more());
        assert_eq!(group.scaler.reaps(), 0);

        let Some((_, Decision::ScaleIn { reason, .. })) = group.log.first() else {
            panic!("{:?}", group.log);
        };
        assert_eq!(reason, "capped at 3 workers by db-struggling");

        // Once the cap ends, the floor is raised to and the signals grow
        // the group again.

        group.scaler.set_capacity(capped(0, 6));
        group.run(MINUTE, MINUTE, |_| 8.0);
        assert!(group.scaler.desired() > 6, "{:?}", group.log);
    }

    #[test]
    fn a_static_group_is_capped_and_comes_back_to_its_count() {
        let fixed = ScalingSpec {
            max_workers: 6,
            ..ScalingSpec::default()
        };
        let mut group = Group::new(fixed, 6, 1.0);
        group.ready = 6;
        group.scaler.set_capacity(capped(1, 0));
        group.run(Duration::ZERO, MINUTE, |_| 1.0);
        assert_eq!(group.ins(), [(Duration::ZERO, 1)]);

        group.scaler.set_capacity(None);
        group.run(MINUTE, MINUTE, |_| 1.0);
        assert_eq!(
            group.outs().iter().map(|(_, to)| *to).collect::<Vec<_>>(),
            [5, 6]
        );
    }

    #[test]
    fn a_pin_stands_over_a_cap() {
        let mut group = Group::new(spare(), 4, 1.0);
        group.scaler.pin(4, group.start);
        group.ready = 4;
        group.scaler.set_capacity(capped(2, 0));
        group.run(Duration::ZERO, MINUTE, |_| 1.0);
        assert!(group.log.is_empty(), "{:?}", group.log);

        group.scaler.unpin(group.start + MINUTE);
        group.run(MINUTE, SECOND * 5, |_| 1.0);
        assert_eq!(group.ins(), [(MINUTE, 2)]);
    }

    /// Issue 1291: the requests of an ASGI group that do CPU work wait
    /// on their workers' event loops, where the edge's queue never sees
    /// them. The figures are those of four loops at capacity with 1 ms
    /// of Python a request: a loop phase p95 in the 25 ms bucket, the
    /// queue in its lowest, a core used by each worker.
    #[test]
    fn requests_waiting_on_the_event_loop_with_an_empty_queue_are_a_backlog() {
        let sample = |name: &str, phase: &str, le: &str, value: f64| {
            let labels = [
                ("app", "shop"),
                ("release", "r1"),
                ("group", "default"),
                ("phase", phase),
                ("le", le),
            ];
            Sample::new(name, &labels, value)
        };
        let at = |requests: f64, queued: f64| {
            vec![
                sample(
                    "muru_request_duration_seconds_bucket",
                    "queue",
                    "0.001",
                    requests - queued,
                ),
                sample(
                    "muru_request_duration_seconds_bucket",
                    "queue",
                    "0.25",
                    requests,
                ),
                sample(
                    "muru_request_duration_seconds_bucket",
                    "queue",
                    "+Inf",
                    requests,
                ),
                sample(
                    "muru_request_phase_seconds_bucket",
                    "loop",
                    "0.001",
                    requests * 0.1,
                ),
                sample(
                    "muru_request_phase_seconds_bucket",
                    "loop",
                    "0.01",
                    requests * 0.6,
                ),
                sample(
                    "muru_request_phase_seconds_bucket",
                    "loop",
                    "0.025",
                    requests,
                ),
                sample(
                    "muru_request_phase_seconds_bucket",
                    "loop",
                    "+Inf",
                    requests,
                ),
                sample(
                    "muru_request_phase_seconds_bucket",
                    "handler",
                    "+Inf",
                    requests,
                ),
            ]
        };
        let signals = |requests: f64, queued: f64| {
            Signals::from_samples(
                &at(requests, queued),
                "shop",
                "r1",
                "default",
                4,
                100.0,
                None,
            )
        };
        let on_a_core = WorkerSignals {
            worker_cpu: Some(0.98),
            cores: Some(0.98),
            loop_lag_p95_ms: Some(500.0),
            ..WorkerSignals::default()
        };
        assert_eq!(signals(1000.0, 0.0).loop_buckets.len(), 4);

        let now = Instant::now();
        let mut scaler = Scaler::new(spare(), 4);
        scaler.set_workers(on_a_core.clone(), false);
        scaler.observe(now, signals(1000.0, 0.0));
        scaler.observe(now + Duration::from_secs(1), signals(5000.0, 0.0));
        let status = scaler.status(now + Duration::from_secs(1));
        assert_eq!(status.loop_wait_p95_ms, Some(25.0));
        assert_eq!(status.queue_wait_p95_ms, Some(1.0));
        assert_eq!(status.diagnosis.bottleneck, "backlog");
        assert_eq!(
            status.diagnosis.summary,
            "CPU bound on the event loop, with requests waiting on it"
        );
        assert!(status.diagnosis.advice.starts_with("more processes"));

        // With a queue at the edge too the slots are full, and it is not
        // what is said.

        let mut queued = Scaler::new(spare(), 4);
        queued.set_workers(on_a_core.clone(), false);
        queued.observe(now, signals(1000.0, 0.0));
        queued.observe(now + Duration::from_secs(1), signals(5000.0, 2000.0));
        let status = queued.status(now + Duration::from_secs(1));
        assert_eq!(status.queue_wait_p95_ms, Some(250.0));
        assert_eq!(status.diagnosis.bottleneck, "loop");

        // A loop a blocking call holds makes requests wait on it as
        // well, and its thread uses next to no CPU.

        let blocked = WorkerSignals {
            worker_cpu: Some(0.05),
            cores: Some(0.05),
            ..on_a_core
        };
        assert_eq!(
            diagnose(0.3, Some(1.0), Some(25.0), &blocked, false).bottleneck,
            "loop"
        );

        // A short wait for the loop is no backlog.

        let level = WorkerSignals {
            worker_cpu: Some(0.9),
            cores: Some(0.9),
            ..WorkerSignals::default()
        };
        assert_eq!(
            diagnose(0.3, Some(1.0), Some(2.5), &level, false).bottleneck,
            "cpu"
        );
        assert_eq!(
            diagnose(0.3, Some(1.0), Some(10.0), &level, false).bottleneck,
            "backlog"
        );

        // Issue 1297: an edge that wakes late is named for a group with
        // work that its own workers do not account for, and not before
        // a rule that does.

        let quiet = WorkerSignals {
            worker_cpu: Some(0.2),
            cores: Some(0.2),
            ..level.clone()
        };
        let behind = WorkerSignals {
            edge_lag_p95_ms: Some(EDGE_BEHIND_MS),
            ..quiet.clone()
        };
        let diagnosis = diagnose(0.3, Some(1.0), None, &behind, false);
        assert_eq!(diagnosis.bottleneck, "edge");
        assert_eq!(diagnosis.summary, "the edge is behind");
        assert_eq!(
            diagnose(0.3, Some(1.0), None, &quiet, false).bottleneck,
            "none"
        );
        assert_eq!(diagnose(0.0, None, None, &behind, false).bottleneck, "idle");
        assert_eq!(
            diagnose(0.9, Some(1.0), None, &behind, false).bottleneck,
            "io"
        );

        let under = WorkerSignals {
            edge_lag_p95_ms: Some(50.0),
            ..quiet.clone()
        };
        assert_eq!(
            diagnose(0.3, Some(1.0), None, &under, false).bottleneck,
            "none"
        );

        let on_time = WorkerSignals {
            edge_lag_p95_ms: Some(5.0),
            ..level.clone()
        };
        assert_eq!(
            diagnose(0.3, Some(1.0), None, &on_time, false).bottleneck,
            "cpu"
        );

        // The scaler reads the edge's lag from the edge's samples.

        let lagging = |count: f64| {
            let mut samples = at(count, 0.0);

            for (le, share) in [("0.005", 0.5), ("0.1", 1.0), ("+Inf", 1.0)] {
                samples.push(Sample::new(
                    "muru_edge_loop_lag_seconds_bucket",
                    &[("le", le)],
                    count * share,
                ));
            }

            Signals::from_samples(&samples, "shop", "r1", "default", 4, 100.0, None)
        };
        let mut late = Scaler::new(spare(), 4);
        late.observe(now, lagging(10.0));
        late.observe(now + Duration::from_secs(1), lagging(20.0));
        late.set_workers(quiet.clone(), false);
        let status = late.status(now + Duration::from_secs(1));
        assert_eq!(status.workers.edge_lag_p95_ms, Some(100.0));
        assert_eq!(status.diagnosis.bottleneck, "edge");

        // A group whose requests wait for no loop has no figure.

        let mut threaded = Scaler::new(spare(), 4);
        threaded.observe(now, Signals::default());
        assert_eq!(threaded.status(now).loop_wait_p95_ms, None);
    }

    #[test]
    fn signals_come_from_the_group_s_samples_and_the_queue_wait_is_a_target() {
        let sample = |name: &str, group: &str, extra: &[(&str, &str)], value: f64| {
            let mut labels = vec![("app", "shop"), ("release", "r1"), ("group", group)];
            labels.extend_from_slice(extra);
            Sample::new(name, &labels, value)
        };
        let at = |queue_count: f64| {
            vec![
                sample("muru_slots_busy", "default", &[], 3.0),
                sample("muru_slots_total", "default", &[], 8.0),
                sample("muru_slots_busy", "hot", &[], 50.0),
                sample(
                    "muru_request_duration_seconds_bucket",
                    "default",
                    &[("phase", "queue"), ("le", "0.05")],
                    queue_count * 0.5,
                ),
                sample(
                    "muru_request_duration_seconds_bucket",
                    "default",
                    &[("phase", "queue"), ("le", "0.25")],
                    queue_count,
                ),
                sample(
                    "muru_request_duration_seconds_bucket",
                    "default",
                    &[("phase", "queue"), ("le", "+Inf")],
                    queue_count,
                ),
            ]
        };
        let signals = Signals::from_samples(&at(100.0), "shop", "r1", "default", 2, 4.0, None);
        assert_eq!((signals.busy, signals.total, signals.ready), (3.0, 8.0, 2));
        assert_eq!(signals.queue_buckets.len(), 3);

        // A group whose workers have threads and an event loop is as
        // busy as its busier side, whichever that is, and the threads
        // when the two are level.

        let sided = |threads: f64, on_loop: f64| {
            let samples = [
                sample("muru_slots_total", "default", &[("side", "threads")], 4.0),
                sample(
                    "muru_slots_busy",
                    "default",
                    &[("side", "threads")],
                    threads,
                ),
                sample("muru_slots_total", "default", &[("side", "loop")], 1000.0),
                sample("muru_slots_busy", "default", &[("side", "loop")], on_loop),
            ];
            let signals = Signals::from_samples(&samples, "shop", "r1", "default", 1, 4.0, None);
            (signals.busy, signals.total)
        };
        assert_eq!(sided(4.0, 20.0), (4.0, 4.0));
        assert_eq!(sided(1.0, 900.0), (900.0, 1000.0));
        assert_eq!(sided(0.0, 0.0), (0.0, 4.0));

        let spec = ScalingSpec {
            mode: ScalingMode::Target,
            min_workers: 1,
            max_workers: 8,
            slot_utilization_percent: 90,
            wait_p95_ms: Some(100),
            ..ScalingSpec::default()
        };
        let mut scaler = Scaler::new(spec, 2);
        let start = Instant::now();
        let mut decision = None;

        for second in 0..10u64 {
            let samples = at(100.0 + second as f64 * 20.0);
            let signals = Signals::from_samples(&samples, "shop", "r1", "default", 2, 4.0, None);
            decision = scaler
                .observe(start + SECOND * second as u32, signals)
                .or(decision);
        }

        match decision {
            Some(Decision::ScaleOut { to: 3, reason }) => {
                assert!(
                    reason.contains("wait p95 under 250 ms in the edge's queue"),
                    "{reason}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// An ASGI group's signals: `requests` of its busy slots hold
    /// requests and `open` hold connections that stay open, of 1000
    /// slots a worker, with `waits` requests so far having waited half
    /// a second for an event loop.
    fn on_loops(ready: u32, requests: f64, open: f64, waits: f64) -> Signals {
        let bounds = [(0.001, 0.0), (0.5, waits), (f64::INFINITY, waits)];

        Signals {
            busy: requests + open,
            held_open: open,
            total: 1000.0 * ready as f64,
            on_loop: true,
            loop_taken: (requests + open) / (1000.0 * ready as f64),
            loop_held_open: open > 0.0,
            ready,
            slots_per_worker: 1000.0,
            loop_buckets: bounds
                .into_iter()
                .map(|(bound, count)| (f64::to_bits(bound), (bound, count)))
                .collect(),
            ..Signals::default()
        }
    }

    fn using(cores: f64) -> WorkerSignals {
        WorkerSignals {
            worker_cpu: Some(cores),
            cores: Some(cores),
            ..WorkerSignals::default()
        }
    }

    #[test]
    fn waits_for_an_event_loop_over_the_limit_scale_out_and_hold_scale_in() {
        // Issue 1364: forty requests on two loops are 2 percent of
        // their slots, and none waits at the edge, yet they wait half a
        // second for a loop. The limit on the wait covers that.

        let spec = ScalingSpec {
            mode: ScalingMode::Target,
            min_workers: 1,
            max_workers: 3,
            wait_p95_ms: Some(100),
            scale_in_window_ms: 20_000,
            hold_after_growth_ms: 0,
            reap_interval_ms: 1_000,
            min_lifetime_ms: Some(0),
            ..ScalingSpec::default()
        };
        let mut scaler = Scaler::new(spec.clone(), 2);
        let start = Instant::now();
        let mut out = None;

        for second in 0..10u32 {
            let signals = on_loops(2, 40.0, 0.0, 100.0 * second as f64);
            out = scaler.observe(start + SECOND * second, signals).or(out);
        }

        match out {
            Some(Decision::ScaleOut { to: 3, reason }) => assert!(
                reason.contains("wait p95 under 500 ms for the workers' event loops"),
                "{reason}"
            ),
            other => panic!("{other:?}"),
        }

        // Without the limit, and with the workers' CPU not known, the
        // same group never grows.

        let unlimited = ScalingSpec {
            wait_p95_ms: None,
            ..spec.clone()
        };
        let mut scaler = Scaler::new(unlimited, 2);

        for second in 0..10u32 {
            let signals = on_loops(2, 40.0, 0.0, 100.0 * second as f64);
            assert_eq!(scaler.observe(start + SECOND * second, signals), None);
        }

        // At its ceiling, a group whose requests still wait keeps its
        // workers, however few of its slots are busy. It scales in once
        // the waits have been under the limit for the scale-in window.

        let mut scaler = Scaler::new(spec, 3);
        let mut waits = 0.0;

        for second in 0..60u32 {
            waits += 100.0;
            let decision = scaler.observe(start + SECOND * second, on_loops(3, 40.0, 0.0, waits));
            assert_eq!(decision, None, "at {second} s");
        }

        let mut ins = Vec::new();

        for second in 60..90u32 {
            let decision = scaler.observe(start + SECOND * second, on_loops(3, 40.0, 0.0, waits));

            if let Some(Decision::ScaleIn { to, .. }) = decision {
                ins.push((second, to));
            }
        }

        // The last request to wait was counted at 59 seconds, and the
        // scale-in window of 20 seconds keeps it in view until 79.

        assert_eq!(ins.first(), Some(&(79, 2)), "{ins:?}");
    }

    #[test]
    fn a_loop_in_spare_mode_is_as_busy_as_the_core_it_uses() {
        let start = Instant::now();

        let decided = |signals: Signals, cores: f64| {
            let mut scaler = Scaler::new(spare(), signals.ready);
            scaler.set_workers(using(cores), false);
            let mut decision = None;

            for second in 0..10u32 {
                decision = scaler
                    .observe(start + SECOND * second, signals.clone())
                    .or(decision);
            }

            decision
        };

        // One request in flight on one worker, which uses next to no
        // CPU, does not add a second worker.

        assert_eq!(decided(on_loops(1, 1.0, 0.0, 0.0), 0.02), None);

        // Forty requests that compute take 4 percent of the slots and
        // all of the core, so nothing is spare.

        match decided(on_loops(1, 40.0, 0.0, 0.0), 0.97) {
            Some(Decision::ScaleOut { to: 2, reason }) => {
                assert!(reason.contains("0.03 idle workers"), "{reason}");
            }
            other => panic!("{other:?}"),
        }

        // Requests that await take slots and little CPU, and the slots
        // are then the larger share.

        assert!(matches!(
            decided(on_loops(1, 600.0, 0.0, 0.0), 0.2),
            Some(Decision::ScaleOut { to: 2, .. })
        ));

        // Idle event streams and WebSockets take slots and are not
        // load, in either mode.

        assert_eq!(decided(on_loops(1, 0.0, 600.0, 0.0), 0.01), None);

        let target = ScalingSpec {
            mode: ScalingMode::Target,
            min_workers: 1,
            max_workers: 8,
            ..ScalingSpec::default()
        };
        let mut scaler = Scaler::new(target, 1);

        for second in 0..10u32 {
            let signals = on_loops(1, 0.0, 600.0, 0.0);
            assert_eq!(scaler.observe(start + SECOND * second, signals), None);
        }

        // They still hold the last worker of a group that may scale to
        // zero.

        let to_zero = ScalingSpec {
            mode: ScalingMode::Target,
            min_workers: 0,
            max_workers: 8,
            scale_in_window_ms: 5_000,
            hold_after_growth_ms: 0,
            reap_interval_ms: 1_000,
            min_lifetime_ms: Some(0),
            ..ScalingSpec::default()
        };
        let mut scaler = Scaler::new(to_zero, 1);

        for second in 0..30u32 {
            let signals = on_loops(1, 0.0, 5.0, 0.0);
            assert_eq!(scaler.observe(start + SECOND * second, signals), None);
        }
    }

    /// A target group with a window of its own for scaling in, and no
    /// limit on the wait.
    fn target(min_workers: u32) -> ScalingSpec {
        ScalingSpec {
            mode: ScalingMode::Target,
            min_workers,
            max_workers: 8,
            scale_in_window_ms: 20_000,
            hold_after_growth_ms: 0,
            reap_interval_ms: 1_000,
            min_lifetime_ms: Some(0),
            churn_budget: 1000,
            ..ScalingSpec::default()
        }
    }

    /// What a target group decides over ten minutes whose requests want
    /// `load` cores at each second, shared evenly between its workers,
    /// each of which can use one.
    fn computing(spec: ScalingSpec, workers: u32, load: impl Fn(u32) -> f64) -> Vec<(u32, u32)> {
        let start = Instant::now();
        let mut scaler = Scaler::new(spec, workers);
        let mut counts = Vec::new();

        for second in 0..600u32 {
            let ready = scaler.desired();
            let load = load(second);
            scaler.set_workers(using((load / ready as f64).min(1.0)), false);
            let requests = if load > 0.0 { 4.0 } else { 0.0 };

            if scaler
                .observe(start + SECOND * second, on_loops(ready, requests, 0.0, 0.0))
                .is_some()
            {
                counts.push((second, scaler.desired()));
            }
        }

        counts
    }

    #[test]
    fn a_loop_in_target_mode_is_as_busy_as_the_core_it_uses() {
        // Issue 1364: requests that want 2.5 cores hold a handful of the
        // 1000 slots of each loop. The group grows from one worker to
        // the four that carry them at 70 percent of a core, with no
        // limit on the wait, and stays there.

        let counts = computing(target(1), 1, |_| 2.5);
        assert_eq!(
            counts.last().map(|(_, count)| *count),
            Some(4),
            "{counts:?}"
        );
        assert!(
            counts.windows(2).all(|pair| pair[0].1 < pair[1].1),
            "{counts:?}"
        );

        // At its count it is not drained for holding few slots.

        assert_eq!(computing(target(1), 4, |_| 2.5), vec![]);

        // Load that moves about the target does not make the group grow
        // and shrink by turns: it grows once and keeps the peak's count.

        let counts = computing(
            target(1),
            2,
            |second| {
                if second / 8 % 2 == 0 { 1.3 } else { 1.5 }
            },
        );
        assert_eq!(counts.len(), 1, "{counts:?}");
        assert_eq!(counts[0].1, 3);

        // It scales in once the load has gone.

        let counts = computing(target(1), 4, |second| if second < 60 { 2.5 } else { 0.5 });
        assert_eq!(
            counts.last().map(|(_, count)| *count),
            Some(1),
            "{counts:?}"
        );
        assert!(counts[0].0 >= 60 + 20, "{counts:?}");
    }

    #[test]
    fn a_group_grows_before_open_connections_take_every_slot() {
        // Issue 1384: they are not load, and their slots run out.

        let start = Instant::now();

        let decided = |spec: ScalingSpec, signals: Signals| {
            let mut scaler = Scaler::new(spec, signals.ready);
            scaler.set_workers(using(0.02), false);
            (0..10u32).find_map(|second| scaler.observe(start + SECOND * second, signals.clone()))
        };

        // A spare group with no request in flight, at nine tenths of its
        // slots, and one in which requests wait for a slot already.

        match decided(spare(), on_loops(1, 0.0, 900.0, 0.0)) {
            Some(Decision::ScaleOut { to: 2, reason }) => {
                assert!(
                    reason.contains("90% of the event loops' slots taken"),
                    "{reason}"
                );
            }
            other => panic!("{other:?}"),
        }

        let full = Signals {
            queue_depth: 50.0,
            ..on_loops(1, 0.0, 1000.0, 0.0)
        };
        assert!(decided(spare(), full).is_some());

        // A target group at its target, whatever holds the slots.

        match decided(target(1), on_loops(1, 100.0, 650.0, 0.0)) {
            Some(Decision::ScaleOut { to: 2, reason }) => {
                assert!(reason.contains("75% of slots busy"), "{reason}");
            }
            other => panic!("{other:?}"),
        }

        // Workers on their way count: the second is not asked for twice.

        let mut scaler = Scaler::new(spare(), 1);
        let mut asked = 0;

        for second in 0..60u32 {
            if scaler
                .observe(start + SECOND * second, on_loops(1, 0.0, 950.0, 0.0))
                .is_some()
            {
                asked += 1;
            }
        }

        assert_eq!(asked, 1);
    }

    #[test]
    fn workers_stay_while_the_rest_have_no_slots_for_the_open_connections() {
        let start = Instant::now();

        let counts = |spec: ScalingSpec, open: f64| {
            let mut scaler = Scaler::new(spec, 6);
            scaler.set_workers(using(0.02), false);

            for second in 0..300u32 {
                let signals = on_loops(scaler.desired(), 0.0, open, 0.0);
                scaler.observe(start + SECOND * second, signals);
            }

            scaler.desired()
        };

        // Six idle workers holding 3,000 connections, of 1000 slots each.
        // A spare group goes down to the four it may keep idle, and one
        // holding 4,800 keeps the six that have the slots for them.

        let quick = ScalingSpec {
            mode: ScalingMode::Spare,
            min_spare: 1,
            max_spare: 3,
            ..target(1)
        };
        assert_eq!(counts(quick.clone(), 3_000.0), 4);
        assert_eq!(counts(quick, 4_800.0), 6);

        // A target group keeps those that carry them at 70 percent.

        assert_eq!(counts(target(1), 3_000.0), 5);
    }

    #[test]
    fn the_cpu_of_an_idle_loop_does_not_keep_a_target_group_s_last_worker() {
        let start = Instant::now();
        let mut scaler = Scaler::new(target(0), 1);
        scaler.set_workers(using(0.01), false);
        let mut decision = None;

        for second in 0..30u32 {
            decision = scaler
                .observe(start + SECOND * second, on_loops(1, 0.0, 0.0, 0.0))
                .or(decision);
        }

        assert!(
            matches!(decision, Some(Decision::ScaleIn { to: 0, .. })),
            "{decision:?}"
        );
    }

    #[test]
    fn a_target_group_of_threads_does_not_read_the_cores_its_workers_use() {
        let start = Instant::now();
        let mut scaler = Scaler::new(target(1), 2);
        scaler.set_workers(using(1.0), false);

        for second in 0..60u32 {
            let signals = Signals {
                busy: 5.0,
                total: 8.0,
                ready: 2,
                slots_per_worker: 4.0,
                ..Signals::default()
            };
            assert_eq!(scaler.observe(start + SECOND * second, signals), None);
        }
    }

    #[test]
    fn a_rare_slow_wait_does_not_hold_the_workers_of_a_quiet_group() {
        // Issue 1364: two requests a second, and some more that wait
        // half a second for the loop. Over the five seconds of the
        // scale-out window a single one is the 95th percentile.

        let counts = |every: u32| {
            let spec = ScalingSpec {
                wait_p95_ms: Some(100),
                scale_in_window_ms: 60_000,
                ..target(1)
            };
            let start = Instant::now();
            let mut scaler = Scaler::new(spec, 2);
            let mut counts = Vec::new();

            for second in 0..300u32 {
                let quick = 2.0 * second as f64;
                let counted = quick + (second / every) as f64;
                let mut signals = on_loops(scaler.desired(), 1.0, 0.0, 0.0);
                signals.loop_buckets = [(0.001, quick), (0.5, counted), (f64::INFINITY, counted)]
                    .into_iter()
                    .map(|(bound, count)| (f64::to_bits(bound), (bound, count)))
                    .collect();

                if scaler.observe(start + SECOND * second, signals).is_some() {
                    counts.push((second, scaler.desired()));
                }
            }

            counts
        };

        // One in thirty one is under 5 percent of the requests, so the
        // group scales in once its window is covered.

        assert_eq!(counts(15), vec![(60, 1)]);

        // One in nine is over it: the group grows.

        assert_eq!(counts(4).first().map(|(_, count)| *count), Some(3));
    }

    #[test]
    fn the_slots_a_connection_holds_open_are_sampled_apart() {
        let sample = |name: &str, side: &str, value: f64| {
            let labels = [
                ("app", "shop"),
                ("release", "r1"),
                ("group", "default"),
                ("side", side),
            ];
            Sample::new(name, &labels, value)
        };

        // The loop has 900 of its 1000 slots taken, 880 of them by
        // connections that stay open, so the threads, with half of
        // theirs taken, are the busier side.

        let samples = [
            sample("muru_slots_total", "threads", 4.0),
            sample("muru_slots_busy", "threads", 2.0),
            sample("muru_slots_total", "loop", 1000.0),
            sample("muru_slots_busy", "loop", 900.0),
            sample("muru_slots_held_open", "loop", 880.0),
        ];
        let signals = Signals::from_samples(&samples, "shop", "r1", "default", 1, 4.0, None);
        assert_eq!((signals.busy, signals.total), (2.0, 4.0));
        assert!(signals.on_loop);

        let signals = Signals::from_samples(&samples[2..], "shop", "r1", "default", 1, 4.0, None);
        assert_eq!((signals.busy, signals.held_open), (900.0, 880.0));
        assert_eq!(signals.working(), 20.0);
    }

    fn worker(
        pid: u32,
        cpu_ms: u64,
        gil_wait: Vec<u64>,
        gil_enabled: bool,
    ) -> crate::host::WorkerStatus {
        crate::host::WorkerStatus {
            index: 0,
            pid,
            group: "default".to_owned(),
            requests: 0,
            in_flight: 0,
            sync_pools: Vec::new(),
            oldest_ms: 0,
            modules: 0,
            modules_us: 0,
            load_us: 0,
            rss: None,
            pss: None,
            uss: None,
            cpu_ms: Some(cpu_ms),
            gil_enabled,
            switch_interval_us: None,
            gil_wait,
            gil_wait_us: 0,
            loop_lag: Vec::new(),
            loop_lag_us: 0,
            handoff_wait: Vec::new(),
            handoff_wait_us: 0,
            threads_held_us: None,
            request_cpu_us: None,
            loop_waiting: None,
            loop_waiting_max: None,
            gc: Vec::new(),
        }
    }

    #[test]
    fn the_handoff_wait_is_the_growth_between_two_reports() {
        // Twenty requests handed to WSGI between the reports: ten took
        // a thread within a millisecond and ten waited up to half a
        // second, so the 95th percentile is the half second.

        let zeros = vec![0; 16];
        let mut before = worker(1, 0, zeros.clone(), true);
        before.handoff_wait = vec![5; 16];
        let mut after = worker(1, 0, zeros.clone(), true);
        after.handoff_wait = vec![5, 5, 5, 15, 15, 15, 15, 15, 15, 15, 15, 25, 25, 25, 25, 25];
        let signals = WorkerSignals::between(
            &[before.clone()],
            &[after],
            "default",
            Duration::from_secs(10),
            4,
        );
        assert_eq!(signals.handoff_queue_wait_p95_ms, Some(500.0));

        // With none handed over meanwhile there is nothing to measure.

        let unchanged = WorkerSignals::between(
            &[before.clone()],
            &[before],
            "default",
            Duration::from_secs(10),
            4,
        );
        assert_eq!(unchanged.handoff_queue_wait_p95_ms, None);
    }

    #[test]
    fn the_gc_share_is_the_time_collecting_over_the_wall_time() {
        let zeros = vec![0; 16];
        let generation = |nanos: u64| crate::host::GcGeneration {
            generation: "2".to_owned(),
            collections: 1,
            nanos,
            collected: 0,
            busy: 0,
            waited: 0,
            idle: Vec::new(),
            idle_us: 0,
            busy_pauses: Vec::new(),
            busy_us: 0,
        };
        let mut before = worker(1, 0, zeros.clone(), true);
        before.gc = vec![generation(1_000_000_000)];
        let mut after = worker(1, 0, zeros, true);
        after.gc = vec![generation(3_000_000_000)];

        // Two seconds collecting over ten seconds of wall time.

        let signals =
            WorkerSignals::between(&[before], &[after], "default", Duration::from_secs(10), 4);
        assert_eq!(signals.gc_share, Some(0.2));
    }

    #[test]
    fn worker_signals_are_the_growth_between_two_reports() {
        let zeros = vec![0; 16];

        // Two workers over ten seconds: one used 9 s of CPU, the other 7 s;
        // 100 GIL waits arrived, 96 of them within 5 ms.

        let before = [
            worker(1, 1_000, zeros.clone(), true),
            worker(2, 500, zeros.clone(), true),
        ];
        let after = [
            worker(
                1,
                10_000,
                vec![
                    0, 0, 0, 50, 60, 96, 96, 96, 100, 100, 100, 100, 100, 100, 100, 100,
                ],
                true,
            ),
            crate::host::WorkerStatus {
                switch_interval_us: Some(500),
                ..worker(2, 7_500, zeros.clone(), true)
            },
            worker(3, 99_000, zeros.clone(), true),
        ];
        let signals =
            WorkerSignals::between(&before, &after, "default", Duration::from_secs(10), 4);
        assert_eq!(signals.worker_cpu, Some(0.8));
        assert_eq!(signals.gil_wait_p95_ms, Some(5.0));
        assert_eq!(signals.switch_interval_ms, Some(0.5));
        assert_eq!(signals.loop_lag_p95_ms, None);

        // Without a GIL a worker can use a core per thread.

        let free = WorkerSignals::between(
            &[worker(1, 0, zeros.clone(), false)],
            &[worker(1, 8_000, zeros, false)],
            "default",
            Duration::from_secs(10),
            4,
        );
        assert_eq!(free.worker_cpu, Some(0.2));
        assert_eq!(free.cores, Some(0.8));
    }

    #[test]
    fn a_gil_wait_is_long_by_the_switch_interval() {
        let bottleneck = |wait: f64, interval: Option<f64>| {
            let signals = WorkerSignals {
                worker_cpu: Some(0.6),
                gil_wait_p95_ms: Some(wait),
                switch_interval_ms: interval,
                ..WorkerSignals::default()
            };
            diagnose(0.5, None, None, &signals, false).bottleneck
        };

        // Python's own 5 ms, said or not: a wait within it is none.

        for interval in [None, Some(5.0)] {
            assert_eq!(bottleneck(5.0, interval), "none");
            assert_eq!(bottleneck(10.0, interval), "gil");
        }

        // The same contention with a shorter interval, and a longer one.

        assert_eq!(bottleneck(1.0, Some(2.0)), "none");
        assert_eq!(bottleneck(2.5, Some(2.0)), "gil");
        assert_eq!(bottleneck(10.0, Some(20.0)), "none");
        assert_eq!(bottleneck(50.0, Some(20.0)), "gil");

        // Too short a wait to tell from a busy machine's.

        assert_eq!(bottleneck(0.5, Some(0.1)), "none");
        assert_eq!(bottleneck(1.0, Some(0.1)), "gil");
    }

    #[test]
    fn the_diagnosis_names_the_bottleneck() {
        let quiet = WorkerSignals {
            worker_cpu: Some(0.2),
            ..WorkerSignals::default()
        };
        let busy_cpu = WorkerSignals {
            worker_cpu: Some(0.95),
            ..WorkerSignals::default()
        };
        let contended = WorkerSignals {
            worker_cpu: Some(0.6),
            gil_wait_p95_ms: Some(50.0),
            ..WorkerSignals::default()
        };
        let lagging = WorkerSignals {
            loop_lag_p95_ms: Some(500.0),
            ..WorkerSignals::default()
        };
        let collecting = WorkerSignals {
            gc_share: Some(0.15),
            gil_wait_p95_ms: Some(50.0),
            loop_lag_p95_ms: Some(500.0),
            ..WorkerSignals::default()
        };

        assert_eq!(
            diagnose(0.9, None, None, &collecting, false).bottleneck,
            "gc"
        );

        // Issue 1295: a CPU quota that stops the cgroup raises every
        // other signal with it, so it is named before them, unless the
        // group has no work or under a twentieth of the periods were
        // throttled.

        let throttled = WorkerSignals {
            throttled_share: Some(0.4),
            ..collecting.clone()
        };
        let diagnosis = diagnose(0.9, Some(200.0), None, &throttled, false);
        assert_eq!(diagnosis.bottleneck, "throttled");
        assert_eq!(diagnosis.summary, "throttled by the cgroup's CPU quota");
        assert!(diagnosis.advice.starts_with("a higher CPU quota"));
        assert_eq!(
            diagnose(0.9, None, None, &throttled, true).bottleneck,
            "memory"
        );
        assert_eq!(
            diagnose(0.05, None, None, &throttled, false).bottleneck,
            "gc"
        );

        let seldom = WorkerSignals {
            throttled_share: Some(0.04),
            ..busy_cpu.clone()
        };
        assert_eq!(diagnose(0.9, None, None, &seldom, false).bottleneck, "cpu");

        assert_eq!(
            diagnose(0.9, None, None, &busy_cpu, false).bottleneck,
            "cpu"
        );
        assert_eq!(
            diagnose(0.9, None, None, &contended, false).bottleneck,
            "gil"
        );
        assert_eq!(
            diagnose(0.9, Some(200.0), None, &quiet, false).bottleneck,
            "io"
        );
        assert_eq!(
            diagnose(0.3, Some(200.0), None, &quiet, false).bottleneck,
            "heavy"
        );
        assert_eq!(diagnose(0.05, None, None, &quiet, false).bottleneck, "idle");
        assert_eq!(diagnose(0.5, None, None, &quiet, false).bottleneck, "none");
        assert_eq!(
            diagnose(0.5, None, None, &lagging, false).bottleneck,
            "loop"
        );

        // Requests handed to WSGI waiting for a thread inside the
        // worker, which the slots at the edge do not show; a cause of
        // slow threads is named before it.

        let handing = WorkerSignals {
            handoff_queue_wait_p95_ms: Some(500.0),
            ..WorkerSignals::default()
        };
        assert_eq!(
            diagnose(0.2, None, None, &handing, false).bottleneck,
            "handoff"
        );
        assert_eq!(
            diagnose(
                0.2,
                None,
                None,
                &WorkerSignals {
                    worker_cpu: Some(0.95),
                    ..handing.clone()
                },
                false
            )
            .bottleneck,
            "cpu"
        );
        assert_eq!(
            diagnose(0.9, None, None, &busy_cpu, true).bottleneck,
            "memory"
        );
        assert!(
            diagnose(0.9, None, None, &quiet, false)
                .advice
                .contains("more threads")
        );
    }

    #[test]
    fn busy_slots_without_a_cpu_figure_wait_for_the_first_report() {
        // Issue #466: before the workers' first report there is no CPU
        // figure, and busy slots alone could be I/O or CPU.

        let unmeasured = WorkerSignals::default();
        let diagnosis = diagnose(0.9, None, None, &unmeasured, false);
        assert_eq!(diagnosis.bottleneck, "waiting");
        assert_eq!(diagnosis.summary, "waiting for the workers' first report");
        assert_eq!(diagnosis.advice, "");

        // With few slots busy the figure is not needed.

        assert_eq!(
            diagnose(0.05, None, None, &unmeasured, false).bottleneck,
            "idle"
        );
    }

    #[test]
    fn garbage_collection_of_reference_cycles_is_told_apart() {
        // Issue #466: young collections that free many objects are
        // clearing reference cycles; ones that free few are going over
        // long-lived objects.

        let cycles = WorkerSignals {
            worker_cpu: Some(0.9),
            gc_share: Some(0.7),
            gc_freed_per_young: Some(2000.0),
            ..WorkerSignals::default()
        };
        let long_lived = WorkerSignals {
            gc_freed_per_young: Some(0.0),
            ..cycles.clone()
        };

        let diagnosis = diagnose(0.9, None, None, &cycles, false);
        assert_eq!(diagnosis.bottleneck, "gc");
        assert!(
            diagnosis.summary.contains("reference cycles"),
            "{diagnosis:?}"
        );
        assert!(diagnosis.advice.contains("weakref"), "{diagnosis:?}");
        let diagnosis = diagnose(0.9, None, None, &long_lived, false);
        assert_eq!(diagnosis.summary, "paused by garbage collection");
        assert!(diagnosis.advice.contains("gc.freeze()"), "{diagnosis:?}");
    }

    #[test]
    fn the_objects_young_collections_free_are_averaged_over_them() {
        let zeros = vec![0; 16];
        let generation = |name: &str, collections: u64, collected: u64| crate::host::GcGeneration {
            generation: name.to_owned(),
            collections,
            nanos: 0,
            collected,
            busy: 0,
            waited: 0,
            idle: Vec::new(),
            idle_us: 0,
            busy_pauses: Vec::new(),
            busy_us: 0,
        };
        let mut before = worker(1, 0, zeros.clone(), true);
        before.gc = vec![
            generation("0", 10, 100),
            generation("1", 1, 0),
            generation("2", 0, 0),
        ];
        let mut after = worker(1, 0, zeros, true);
        after.gc = vec![
            generation("0", 100, 180_100),
            generation("1", 11, 20_000),
            generation("2", 2, 7),
        ];

        // 100 young collections freed 200,000 objects; the full
        // collections are left out.

        let signals =
            WorkerSignals::between(&[before], &[after], "default", Duration::from_secs(10), 4);
        assert_eq!(signals.gc_freed_per_young, Some(2000.0));
    }

    #[test]
    fn a_percentile_reads_as_the_bound_of_its_bucket() {
        assert_eq!(describe_p95(250.0, QUEUE_LARGEST_MS), "under 250 ms");
        assert_eq!(describe_p95(2500.0, QUEUE_LARGEST_MS), "under 2.5 s");
        assert_eq!(describe_p95(0.5, SIGNAL_LARGEST_MS), "under 0.5 ms");
        assert_eq!(describe_p95(f64::INFINITY, SIGNAL_LARGEST_MS), "over 5 s");
        assert_eq!(describe_p95(f64::INFINITY, QUEUE_LARGEST_MS), "over 300 s");

        // Past the last of the signal bounds is infinity, which the
        // diagnosis still counts as over every threshold.

        let mut counts = vec![0; 16];
        counts[15] = 20;
        assert_eq!(p95_ms(&counts), Some(f64::INFINITY));

        // Counts over the bounds before issue 1406 are read by those,
        // and of no known shape not at all.

        assert_eq!(p95_ms(&[0, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9]), Some(10.0));
        assert_eq!(p95_ms(&[0, 0, 0, 0, 9]), None);
    }

    #[test]
    fn a_cpu_share_is_shown_as_at_most_all_of_a_worker() {
        assert_eq!(describe_cpu(0.42), "42%");
        assert_eq!(describe_cpu(1.01), "100%");
    }
}
