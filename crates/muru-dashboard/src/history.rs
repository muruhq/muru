//! Throughput and latency over time for the dashboard's charts (design
//! specification section 10.7): one point a second for the last hour and
//! one a minute for the last day, computed from the differences between
//! successive readings of the request counters and histogram, and
//! streamed to the page as it grows.

use std::collections::VecDeque;
use std::sync::Mutex;

use tokio::sync::broadcast;

/// How many second points are kept: an hour.
pub const SECONDS: usize = 3600;

/// How many minute points are kept: a day.
pub const MINUTES: usize = 1440;

/// The phases a point gives the mean time of (section 11.1), in the
/// order a request goes through them: the `queue` phase of
/// `muru_request_duration_seconds`, which includes any `connect`, among
/// those of `muru_request_phase_seconds`.
pub const PHASES: [&str; 10] = [
    "edge", "queue", "transit", "pickup", "gil", "prepare", "loop", "handler", "return", "body",
];

/// The phases that are Muru's own: what the hop through the edge and
/// the worker's link adds to a request.
pub const MURU_PHASES: [&str; 3] = ["edge", "transit", "return"];

/// The phase a request spends waiting for a worker.
pub const QUEUE_PHASES: [&str; 1] = ["queue"];

/// The phases in which a request is delayed inside its worker before
/// the application is called.
pub const DELAY_PHASES: [&str; 3] = ["pickup", "gil", "loop"];

/// One moment in the history.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    /// The second, Unix time.
    pub unix_s: u64,
    /// Requests completed per second.
    pub requests: f64,
    /// Those of them a worker or an upstream took, per second: the
    /// requests the times below are of. Not in the point as written.
    pub served: f64,
    /// Responses with a 5xx status per second.
    pub errors: f64,
    /// Median total time, milliseconds, over the period.
    pub p50_ms: f64,
    /// 95th percentile total time, milliseconds, over the period.
    pub p95_ms: f64,
    /// Requests in flight at the end of the period.
    pub in_flight: u64,
    /// Workers listening at the end of the period.
    pub workers: u64,
    /// WebSockets open at the end of the period.
    pub websockets: u64,
    /// Mean total time of the requests served in the period,
    /// milliseconds.
    pub total_ms: f64,
    /// Mean time in each of `PHASES` per request served in the
    /// period, milliseconds: a phase only some requests go through is
    /// averaged over all of them, so the phases add up to about the
    /// mean total.
    pub phases_ms: [f64; PHASES.len()],
    /// 95th percentile of the requests' waits for the GIL where their
    /// worker measures one, milliseconds.
    pub gil_wait_p95_ms: f64,
    /// 95th percentile of the requests' waits for an event loop over
    /// their whole length, milliseconds.
    pub loop_held_p95_ms: f64,
    /// 95th percentile of the garbage collection time while a request
    /// was in flight, milliseconds.
    pub gc_pause_p95_ms: f64,
    /// The busiest group's share of slots in use, 0 to 1, at the end of
    /// the period.
    pub utilization: f64,
    /// 95th percentile of how late the edge's heartbeat woke,
    /// milliseconds.
    pub edge_lag_p95_ms: f64,
    /// CPU time of the process the edge runs in per second, as a share
    /// of one core.
    pub edge_cpu: f64,
}

impl Point {
    /// The mean time, per request, in the phases named.
    pub fn in_phases(&self, names: &[&str]) -> f64 {
        PHASES
            .iter()
            .zip(self.phases_ms)
            .filter(|(phase, _)| names.contains(phase))
            .map(|(_, ms)| ms)
            .sum()
    }

    /// The point as the gateway writes it: a compact array of the
    /// second, requests per second, errors per second, p50, p95, in
    /// flight, workers and WebSockets open, in the places they have
    /// always had, and after them (issue 1296) the mean total time, the
    /// mean time in each of `PHASES`, the p95 of the GIL wait, of the
    /// event loop wait and of the collector's pauses per request, the
    /// utilization, the edge's loop lag p95 and its CPU share. Times are
    /// milliseconds, the new ones to the microsecond.
    pub fn to_json(&self) -> serde_json::Value {
        let mut values = vec![
            serde_json::json!(self.unix_s),
            serde_json::json!(round(self.requests)),
            serde_json::json!(round(self.errors)),
            serde_json::json!(round(self.p50_ms)),
            serde_json::json!(round(self.p95_ms)),
            serde_json::json!(self.in_flight),
            serde_json::json!(self.workers),
            serde_json::json!(self.websockets),
            serde_json::json!(fine(self.total_ms)),
        ];
        values.extend(self.phases_ms.iter().map(|ms| serde_json::json!(fine(*ms))));
        values.extend(
            [
                self.gil_wait_p95_ms,
                self.loop_held_p95_ms,
                self.gc_pause_p95_ms,
                self.utilization,
                self.edge_lag_p95_ms,
                self.edge_cpu,
            ]
            .iter()
            .map(|value| serde_json::json!(fine(*value))),
        );
        serde_json::Value::Array(values)
    }
}

fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// To three decimal places: a microsecond of a time in milliseconds.
fn fine(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// A reading of the counters, from which the next point is computed.
#[derive(Debug, Clone, Default)]
pub struct Reading {
    /// Requests completed, in all.
    pub requests_total: f64,
    /// Responses with a 5xx status, in all.
    pub errors_total: f64,
    /// The cumulative buckets of the total time of the requests a worker
    /// or an upstream took: the `le` bound in seconds and the count up
    /// to it, in ascending order.
    pub buckets: Vec<(f64, f64)>,
    /// Requests in flight now.
    pub in_flight: u64,
    /// Workers listening now.
    pub workers: u64,
    /// WebSockets open now.
    pub websockets: u64,
    /// The sum of those requests' total times, in seconds, in all.
    pub total_sum: f64,
    /// The sum of the requests' times in each of `PHASES`, in seconds,
    /// in all.
    pub phase_sums: [f64; PHASES.len()],
    /// The cumulative buckets of the requests' waits for the GIL where
    /// their worker measures one, as `buckets` is.
    pub gil_wait_buckets: Vec<(f64, f64)>,
    /// Likewise their waits for an event loop.
    pub loop_held_buckets: Vec<(f64, f64)>,
    /// Likewise the collector's pauses while they were in flight.
    pub gc_pause_buckets: Vec<(f64, f64)>,
    /// The busiest group's share of slots in use now, 0 to 1.
    pub utilization: f64,
    /// The cumulative buckets of how late the edge's heartbeat woke.
    pub edge_lag_buckets: Vec<(f64, f64)>,
    /// CPU seconds the process the edge runs in has used, in all.
    pub edge_cpu_seconds: f64,
}

/// The growth of a cumulative histogram between two readings of it.
fn growth(now: &[(f64, f64)], before: &[(f64, f64)]) -> Vec<(f64, f64)> {
    now.iter()
        .map(|(le, count)| {
            let before = before
                .iter()
                .find(|(other, _)| other == le)
                .map_or(0.0, |(_, count)| *count);
            (*le, (count - before).max(0.0))
        })
        .collect()
}

/// Turns successive readings into points.
#[derive(Debug, Default)]
pub struct Sampler {
    previous: Option<(u64, Reading)>,
}

impl Sampler {
    /// The point for a reading taken at `unix_s`, from its difference
    /// with the previous reading; the first reading yields nothing.
    ///
    /// Each point has a second of its own (issue 1389). Readings a second
    /// apart can fall in one second of the clock, when the first of them
    /// was late, so the second takes the next one, and the clock is even
    /// with it again after the gap that follows. A third yields nothing,
    /// and what it counted is in the next point, so points are never more
    /// than a second ahead. A clock set back by more than that is
    /// followed.
    pub fn observe(&mut self, unix_s: u64, reading: Reading) -> Option<Point> {
        let unix_s = match &self.previous {
            Some((then, _)) if *then == unix_s => unix_s + 1,
            Some((then, _)) if *then == unix_s + 1 => return None,
            _ => unix_s,
        };

        let (then, previous) = self.previous.replace((unix_s, reading.clone()))?;
        let elapsed = unix_s.saturating_sub(then).max(1) as f64;
        let requests = (reading.requests_total - previous.requests_total).max(0.0);
        let errors = (reading.errors_total - previous.errors_total).max(0.0);
        let deltas = growth(&reading.buckets, &previous.buckets);

        // The requests served in the period, which the sums of the times
        // are divided by: each mean is per request served, whether or not
        // it went through the phase.

        let counted = deltas.last().map_or(0.0, |(_, count)| *count);
        let mean_ms = |now: f64, before: f64| {
            if counted > 0.0 {
                (now - before).max(0.0) * 1000.0 / counted
            } else {
                0.0
            }
        };
        let p95_ms = |now: &[(f64, f64)], before: &[(f64, f64)]| {
            quantile(&growth(now, before), 0.95) * 1000.0
        };
        let mut phases_ms = [0.0; PHASES.len()];

        for (index, ms) in phases_ms.iter_mut().enumerate() {
            *ms = mean_ms(reading.phase_sums[index], previous.phase_sums[index]);
        }

        Some(Point {
            unix_s,
            requests: requests / elapsed,
            served: counted / elapsed,
            errors: errors / elapsed,
            p50_ms: quantile(&deltas, 0.5) * 1000.0,
            p95_ms: quantile(&deltas, 0.95) * 1000.0,
            in_flight: reading.in_flight,
            workers: reading.workers,
            websockets: reading.websockets,
            total_ms: mean_ms(reading.total_sum, previous.total_sum),
            phases_ms,
            gil_wait_p95_ms: p95_ms(&reading.gil_wait_buckets, &previous.gil_wait_buckets),
            loop_held_p95_ms: p95_ms(&reading.loop_held_buckets, &previous.loop_held_buckets),
            gc_pause_p95_ms: p95_ms(&reading.gc_pause_buckets, &previous.gc_pause_buckets),
            utilization: reading.utilization,
            edge_lag_p95_ms: p95_ms(&reading.edge_lag_buckets, &previous.edge_lag_buckets),
            edge_cpu: (reading.edge_cpu_seconds - previous.edge_cpu_seconds).max(0.0) / elapsed,
        })
    }
}

/// Where the last minute's requests spent their time (issue 1296): the
/// means per request of what Muru added and of what was spent waiting,
/// each beside the mean total.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Breakdown {
    /// Mean total time, milliseconds.
    pub total_ms: f64,
    /// Mean time in `MURU_PHASES`, milliseconds.
    pub muru_ms: f64,
    /// Mean time in `QUEUE_PHASES`, milliseconds.
    pub queued_ms: f64,
    /// Mean time in `DELAY_PHASES`, milliseconds.
    pub delayed_ms: f64,
}

impl Breakdown {
    /// The breakdown of `points`, each weighed by the requests served in
    /// it; none when none was.
    pub fn of(points: &[Point]) -> Option<Self> {
        let served: f64 = points.iter().map(|point| point.served).sum();

        if served <= 0.0 {
            return None;
        }

        let mean = |of: &dyn Fn(&Point) -> f64| {
            points
                .iter()
                .map(|point| of(point) * point.served)
                .sum::<f64>()
                / served
        };

        Some(Self {
            total_ms: mean(&|point| point.total_ms),
            muru_ms: mean(&|point| point.in_phases(&MURU_PHASES)),
            queued_ms: mean(&|point| point.in_phases(&QUEUE_PHASES)),
            delayed_ms: mean(&|point| point.in_phases(&DELAY_PHASES)),
        })
    }

    /// A part of the total as a percentage of it, in words.
    pub fn share(&self, part_ms: f64) -> String {
        if self.total_ms <= 0.0 {
            return "-".to_owned();
        }

        let share = part_ms / self.total_ms * 100.0;

        if share > 0.0 && share < 1.0 {
            "under 1% of the total".to_owned()
        } else {
            format!("{share:.0}% of the total")
        }
    }
}

/// A mean time in words: microseconds under a millisecond.
pub fn describe_ms(ms: f64) -> String {
    if ms < 1.0 {
        format!("{:.0} µs", ms * 1000.0)
    } else if ms < 100.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.0} ms")
    }
}

/// A quantile from cumulative histogram buckets, interpolated within the
/// bucket it falls in, as Prometheus does; zero with no observations.
pub fn quantile(buckets: &[(f64, f64)], q: f64) -> f64 {
    let total = buckets.last().map_or(0.0, |(_, count)| *count);

    if total <= 0.0 {
        return 0.0;
    }

    let rank = q * total;
    let mut lower_bound = 0.0;
    let mut lower_count = 0.0;

    for (le, count) in buckets {
        if *count >= rank {
            if le.is_infinite() {
                return lower_bound;
            }

            let within = count - lower_count;

            if within <= 0.0 {
                return *le;
            }

            return lower_bound + (le - lower_bound) * ((rank - lower_count) / within);
        }

        lower_bound = *le;
        lower_count = *count;
    }

    lower_bound
}

/// The points kept, and a broadcast of each new one.
pub struct History {
    rings: Mutex<Rings>,
    live: broadcast::Sender<Point>,
}

#[derive(Default)]
struct Rings {
    seconds: VecDeque<Point>,
    minutes: VecDeque<Point>,
    pending: Vec<Point>,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    /// An empty history.
    pub fn new() -> Self {
        let (live, _) = broadcast::channel(64);
        Self {
            rings: Mutex::new(Rings::default()),
            live,
        }
    }

    /// Record a point and tell the streams.
    pub fn record(&self, point: Point) {
        let mut rings = self.rings.lock().expect("history poisoned");
        rings.seconds.push_back(point);

        while rings.seconds.len() > SECONDS {
            rings.seconds.pop_front();
        }

        // A minute's points fold into one once the minute is over.

        rings.pending.push(point);
        let minute = point.unix_s / 60;

        if rings
            .pending
            .first()
            .is_some_and(|first| first.unix_s / 60 != minute)
        {
            let finished: Vec<Point> = rings
                .pending
                .iter()
                .copied()
                .filter(|candidate| candidate.unix_s / 60 != minute)
                .collect();
            rings
                .pending
                .retain(|candidate| candidate.unix_s / 60 == minute);

            if let Some(folded) = fold(&finished) {
                rings.minutes.push_back(folded);
            }

            while rings.minutes.len() > MINUTES {
                rings.minutes.pop_front();
            }
        }

        drop(rings);
        let _ = self.live.send(point);
    }

    /// The last hour at one second, or the last day at one minute.
    pub fn points(&self, daily: bool) -> Vec<Point> {
        let rings = self.rings.lock().expect("history poisoned");

        if daily {
            rings.minutes.iter().copied().collect()
        } else {
            rings.seconds.iter().copied().collect()
        }
    }

    /// Where the requests of the last minute spent their time; none
    /// when there were none.
    pub fn breakdown(&self) -> Option<Breakdown> {
        let rings = self.rings.lock().expect("history poisoned");
        let from = rings.seconds.len().saturating_sub(60);
        let minute: Vec<Point> = rings.seconds.iter().skip(from).copied().collect();
        Breakdown::of(&minute)
    }

    /// Each new point as it is recorded.
    pub fn subscribe(&self) -> broadcast::Receiver<Point> {
        self.live.subscribe()
    }
}

/// A minute's points as one: mean rates, the worst percentiles, the last
/// gauges, and the means per request weighed by each second's served ones.
fn fold(points: &[Point]) -> Option<Point> {
    let last = points.last()?;
    let count = points.len() as f64;
    let served: f64 = points.iter().map(|p| p.served).sum();
    let weighed = |of: &dyn Fn(&Point) -> f64| {
        if served > 0.0 {
            points.iter().map(|p| of(p) * p.served).sum::<f64>() / served
        } else {
            0.0
        }
    };
    let worst = |of: &dyn Fn(&Point) -> f64| points.iter().map(of).fold(0.0, f64::max);
    let mut phases_ms = [0.0; PHASES.len()];

    for (index, ms) in phases_ms.iter_mut().enumerate() {
        *ms = weighed(&|p| p.phases_ms[index]);
    }

    Some(Point {
        unix_s: points[0].unix_s - points[0].unix_s % 60,
        requests: points.iter().map(|p| p.requests).sum::<f64>() / count,
        served: served / count,
        errors: points.iter().map(|p| p.errors).sum::<f64>() / count,
        p50_ms: points.iter().map(|p| p.p50_ms).fold(0.0, f64::max),
        p95_ms: points.iter().map(|p| p.p95_ms).fold(0.0, f64::max),
        in_flight: last.in_flight,
        workers: last.workers,
        websockets: last.websockets,
        total_ms: weighed(&|p| p.total_ms),
        phases_ms,
        gil_wait_p95_ms: worst(&|p| p.gil_wait_p95_ms),
        loop_held_p95_ms: worst(&|p| p.loop_held_p95_ms),
        gc_pause_p95_ms: worst(&|p| p.gc_pause_p95_ms),
        utilization: points.iter().map(|p| p.utilization).sum::<f64>() / count,
        edge_lag_p95_ms: worst(&|p| p.edge_lag_p95_ms),
        edge_cpu: points.iter().map(|p| p.edge_cpu).sum::<f64>() / count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(requests: f64, errors: f64, counts: &[f64]) -> Reading {
        let bounds = [0.001, 0.005, 0.01, 0.05, 0.1, 1.0, f64::INFINITY];
        Reading {
            requests_total: requests,
            errors_total: errors,
            buckets: bounds.iter().copied().zip(counts.iter().copied()).collect(),
            in_flight: 1,
            workers: 2,
            websockets: 3,
            ..Reading::default()
        }
    }

    /// Issue 1296: the mean time in each phase is the growth of its sum
    /// over the requests completed between two readings, and the waits'
    /// p95 comes from the growth of their histograms.
    #[test]
    fn phase_means_and_wait_percentiles_come_from_two_readings() {
        let phase = |name: &str| PHASES.iter().position(|phase| *phase == name).unwrap();
        let mut before = reading(10.0, 0.0, &[5.0, 8.0, 10.0, 10.0, 10.0, 10.0, 10.0]);
        before.total_sum = 1.0;
        before.phase_sums[phase("handler")] = 0.5;
        before.gil_wait_buckets = vec![(0.001, 4.0), (0.01, 4.0), (f64::INFINITY, 4.0)];
        before.edge_cpu_seconds = 3.0;

        // Twenty more requests: 80 ms of handler, 10 ms of queue and
        // 0.4 ms at the edge between them, 100 ms in all.

        let mut after = reading(30.0, 0.0, &[5.0, 18.0, 28.0, 30.0, 30.0, 30.0, 30.0]);
        after.total_sum = 1.1;
        after.phase_sums[phase("handler")] = 0.58;
        after.phase_sums[phase("queue")] = 0.01;
        after.phase_sums[phase("edge")] = 0.0004;
        after.gil_wait_buckets = vec![(0.001, 4.0), (0.01, 24.0), (f64::INFINITY, 24.0)];
        after.utilization = 0.75;
        after.edge_cpu_seconds = 3.5;

        let mut sampler = Sampler::default();
        assert!(sampler.observe(100, before).is_none());
        let point = sampler.observe(102, after).unwrap();
        let near = |value: f64, wanted: f64| (value - wanted).abs() < 1e-6;
        assert!(near(point.total_ms, 5.0), "{}", point.total_ms);
        assert!(near(point.phases_ms[phase("handler")], 4.0), "{point:?}");
        assert!(near(point.phases_ms[phase("queue")], 0.5), "{point:?}");
        assert!(near(point.phases_ms[phase("edge")], 0.02), "{point:?}");
        assert_eq!(point.phases_ms[phase("loop")], 0.0);
        assert!(near(point.in_phases(&MURU_PHASES), 0.02), "{point:?}");
        assert!(near(point.in_phases(&QUEUE_PHASES), 0.5), "{point:?}");
        assert_eq!(point.in_phases(&DELAY_PHASES), 0.0);

        // Every new wait fell in (1 ms, 10 ms].

        assert!(
            near(point.gil_wait_p95_ms, 9.55),
            "{}",
            point.gil_wait_p95_ms
        );
        assert_eq!(point.loop_held_p95_ms, 0.0);
        assert_eq!(point.utilization, 0.75);
        assert!(near(point.edge_cpu, 0.25), "{}", point.edge_cpu);

        // The last minute's breakdown weighs each second by the requests
        // served in it, so one in which every request was refused is no
        // part of it.

        let history = History::new();
        history.record(point);
        history.record(Point {
            unix_s: 103,
            requests: 500.0,
            ..Point::default()
        });
        let breakdown = history.breakdown().unwrap();
        assert!(near(breakdown.muru_ms, 0.02), "{breakdown:?}");
        assert!(near(breakdown.queued_ms, 0.5), "{breakdown:?}");
        assert_eq!(breakdown.delayed_ms, 0.0);
        assert_eq!(breakdown.share(breakdown.queued_ms), "10% of the total");
        assert_eq!(breakdown.share(breakdown.muru_ms), "under 1% of the total");
        assert_eq!(describe_ms(breakdown.muru_ms), "20 µs");
        assert_eq!(History::new().breakdown(), None);
    }

    /// The readers of `/v1/history` that take a point's values by
    /// position find the first eight where they were.
    #[test]
    fn a_point_s_first_eight_values_keep_their_places() {
        let mut point = Point {
            unix_s: 1_000,
            requests: 12.5,
            errors: 0.5,
            p50_ms: 3.0,
            p95_ms: 9.0,
            in_flight: 2,
            workers: 4,
            websockets: 1,
            total_ms: 4.25,
            utilization: 0.5,
            ..Point::default()
        };
        point.phases_ms[0] = 0.0114;
        let json = point.to_json();
        let values = json.as_array().unwrap();
        assert_eq!(
            serde_json::Value::Array(values[..8].to_vec()),
            serde_json::json!([1_000, 12.5, 0.5, 3.0, 9.0, 2, 4, 1])
        );
        assert_eq!(values.len(), 8 + 1 + PHASES.len() + 6);
        assert_eq!(values[8], serde_json::json!(4.25));
        assert_eq!(values[9], serde_json::json!(0.011), "the edge phase");
        assert_eq!(values[8 + 1 + PHASES.len() + 3], serde_json::json!(0.5));
    }

    #[test]
    fn points_are_differences_with_interpolated_quantiles() {
        let mut sampler = Sampler::default();
        assert!(
            sampler
                .observe(
                    100,
                    reading(10.0, 0.0, &[5.0, 8.0, 10.0, 10.0, 10.0, 10.0, 10.0])
                )
                .is_none()
        );
        let point = sampler
            .observe(
                101,
                reading(30.0, 2.0, &[5.0, 18.0, 28.0, 30.0, 30.0, 30.0, 30.0]),
            )
            .unwrap();
        assert_eq!(point.requests, 20.0);
        assert_eq!(point.errors, 2.0);

        // 20 new observations: 10 in (1ms, 5ms], 8 in (5ms, 10ms] and 2 in
        // (10ms, 50ms]; the median sits at the top of the first bucket and
        // the 95th percentile halfway through the last.

        assert!((point.p50_ms - 5.0).abs() < 0.01, "{}", point.p50_ms);
        assert!((point.p95_ms - 30.0).abs() < 0.01, "{}", point.p95_ms);
        assert_eq!(point.in_flight, 1);
        assert_eq!(point.workers, 2);
        assert_eq!(point.websockets, 3);
    }

    #[test]
    fn each_point_has_a_second_of_its_own_and_no_request_is_lost() {
        // The clock's second at each reading, a request between each two
        // (issue 1389): two readings in one second and the gap after, a
        // burst of readings after a stall, and a clock set back.

        let clock = [
            100, 100, 102, 103, 110, 110, 110, 110, 111, 112, 113, 90, 91,
        ];
        let mut sampler = Sampler::default();
        let mut seconds = Vec::new();
        let mut counted = 0.0;
        let mut last = 100;

        for (index, unix_s) in clock.into_iter().enumerate() {
            let taken = reading(index as f64, 0.0, &[index as f64; 7]);

            let Some(point) = sampler.observe(unix_s, taken) else {
                continue;
            };

            counted += point.requests * point.unix_s.saturating_sub(last).max(1) as f64;
            last = point.unix_s;
            seconds.push(point.unix_s);
        }

        assert_eq!(
            seconds,
            [101, 102, 103, 110, 111, 112, 113, 114, 90, 91],
            "in order and one to a second, until the clock goes back"
        );
        assert_eq!(counted, 12.0, "a request between each two readings");
    }

    #[test]
    fn minutes_fold_once_the_minute_is_over() {
        let history = History::new();

        for second in 0..125 {
            history.record(Point {
                unix_s: 1_000_000 + second,
                requests: second as f64,
                ..Point::default()
            });
        }

        assert_eq!(history.points(false).len(), 125);
        let minutes = history.points(true);
        assert_eq!(minutes.len(), 2, "two whole minutes have passed");
        assert_eq!(minutes[0].unix_s % 60, 0);
        assert!(minutes[1].requests > minutes[0].requests);
    }

    #[test]
    fn an_empty_histogram_has_no_quantile() {
        assert_eq!(quantile(&[], 0.5), 0.0);
        assert_eq!(quantile(&[(1.0, 0.0), (f64::INFINITY, 0.0)], 0.5), 0.0);
    }

    /// Issue 1455: a percentile between two of the buckets above 10
    /// seconds, and one past the largest of an edge that has none there.
    #[test]
    fn a_percentile_above_ten_seconds_is_a_figure() {
        let later = f64::INFINITY;
        let slow = [
            (10.0, 0.0),
            (30.0, 0.0),
            (60.0, 20.0),
            (300.0, 20.0),
            (later, 20.0),
        ];
        assert_eq!(quantile(&slow, 0.5), 45.0);
        assert_eq!(quantile(&[(10.0, 0.0), (later, 20.0)], 0.5), 10.0);
    }
}
