//! The edge's own health (design specification section 11.1, issue
//! 1292): how late a task on its runtime wakes, and the CPU time its
//! process has used. Every phase the edge times, `edge`, `queue`,
//! `return` and `body`, grows when its runtime falls behind, and these
//! two say whether it has.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use muru_proto::worker::v1::SIGNAL_BOUNDS_US;

use crate::metrics::Sample;

/// How often the heartbeat wakes.
pub const HEARTBEAT: Duration = Duration::from_millis(100);

/// The edge's heartbeat. One edge runs in a process, so one record
/// serves.
pub static HEALTH: Health = Health::new();

/// How late the heartbeat woke, as a histogram over the bounds the
/// workers' event loop lag is counted in (section 7.3), from 100
/// microseconds.
pub struct Health {
    /// The wakes that fell under each bound and over the one before,
    /// then those over the last.
    late: [AtomicU64; SIGNAL_BOUNDS_US.len() + 1],
    sum_us: AtomicU64,
    /// When each wake of the last minute came and how late, for what a
    /// request's record says of the edge while it was served.
    recent: Mutex<VecDeque<(Instant, Duration)>>,
}

/// How long the wakes are kept for the requests' records.
const RECENT: Duration = Duration::from_secs(60);

impl Default for Health {
    fn default() -> Self {
        Self::new()
    }
}

impl Health {
    /// A record with no wakes.
    pub const fn new() -> Self {
        Self {
            late: [const { AtomicU64::new(0) }; SIGNAL_BOUNDS_US.len() + 1],
            sum_us: AtomicU64::new(0),
            recent: Mutex::new(VecDeque::new()),
        }
    }

    /// Count a wake that came at `at`, `late` after it was due, and
    /// keep it for the records of the requests in flight then.
    pub fn observe_at(&self, at: Instant, late: Duration) {
        self.observe(late);

        let mut recent = self.recent.lock().expect("edge health poisoned");
        recent.push_back((at, late));

        while recent
            .front()
            .is_some_and(|(woke, _)| at.saturating_duration_since(*woke) > RECENT)
        {
            recent.pop_front();
        }
    }

    /// The latest any wake since `from` came, for a request that
    /// arrived then: none when the heartbeat has not woken since, as
    /// over a request shorter than its interval.
    pub fn worst_since(&self, from: Instant) -> Option<Duration> {
        self.recent
            .lock()
            .expect("edge health poisoned")
            .iter()
            .rev()
            .take_while(|(woke, _)| *woke >= from)
            .map(|(_, late)| *late)
            .max()
    }

    /// Count a wake that came `late` after it was due.
    pub fn observe(&self, late: Duration) {
        let late_us = u64::try_from(late.as_micros()).unwrap_or(u64::MAX);
        let bucket = SIGNAL_BOUNDS_US
            .iter()
            .position(|bound| late_us <= *bound)
            .unwrap_or(SIGNAL_BOUNDS_US.len());

        self.late[bucket].fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(late_us, Ordering::Relaxed);
    }

    /// Wake every `HEARTBEAT` for as long as the edge runs, counting how
    /// late each wake came. It is a task like a request's, so what it
    /// sees is what they see: a runtime whose threads are all busy, or
    /// a process the machine gives no CPU, wakes it late.
    pub async fn beat(&self) {
        let mut every = tokio::time::interval(HEARTBEAT);

        // A late wake is counted once: the next is due a whole interval
        // after it, not at once to make up the ticks that were missed.

        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        every.tick().await;

        loop {
            let due = every.tick().await;
            let now = tokio::time::Instant::now();
            self.observe_at(now.into_std(), now.saturating_duration_since(due));
        }
    }

    /// `muru_edge_loop_lag_seconds`, once the heartbeat has woken, and
    /// `muru_edge_cpu_seconds_total` as the process's CPU time is now.
    pub fn samples(&self) -> Vec<Sample> {
        let mut counts = Vec::with_capacity(self.late.len());
        let mut running = 0;

        for late in &self.late {
            running += late.load(Ordering::Relaxed);
            counts.push(running);
        }

        let mut samples = crate::metrics::signal_histogram(
            "muru_edge_loop_lag_seconds",
            &[],
            &counts,
            self.sum_us.load(Ordering::Relaxed),
        );

        samples.push(Sample::new(
            "muru_edge_cpu_seconds_total",
            &[],
            cpu_seconds(),
        ));
        samples
    }
}

/// The CPU time this process has used, user and system, in seconds.
pub fn cpu_seconds() -> f64 {
    // SAFETY: getrusage fills the struct it is given; a zeroed rusage is
    // a valid value to pass.

    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };

    let seconds = |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(samples: &[Sample], name: &str, le: Option<&str>) -> Option<f64> {
        samples
            .iter()
            .find(|sample| {
                sample.name == name
                    && le.is_none_or(|le| {
                        sample
                            .labels
                            .iter()
                            .any(|(label, value)| label == "le" && value == le)
                    })
            })
            .map(|sample| sample.value)
    }

    #[tokio::test(start_paused = true)]
    async fn the_heartbeat_counts_how_late_it_woke() {
        static HEALTH: Health = Health::new();

        // Before it has woken there is no histogram, only the CPU.

        let samples = HEALTH.samples();
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_count", None),
            None
        );
        assert!(value(&samples, "muru_edge_cpu_seconds_total", None).is_some());

        let beating = tokio::spawn(HEALTH.beat());

        // Three wakes on time: the clock moves to each as it is due.

        tokio::time::sleep(HEARTBEAT * 3 + Duration::from_millis(1)).await;
        let samples = HEALTH.samples();
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_count", None),
            Some(3.0)
        );
        assert_eq!(
            value(
                &samples,
                "muru_edge_loop_lag_seconds_bucket",
                Some("0.0001")
            ),
            Some(3.0)
        );

        // The runtime is held for 340 ms past the next wake, which a
        // jump of the clock that polls nothing stands for: one wake,
        // 340 ms late, and not one for each tick that was missed.

        tokio::time::advance(HEARTBEAT - Duration::from_millis(1) + Duration::from_millis(340))
            .await;
        tokio::task::yield_now().await;
        let samples = HEALTH.samples();
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_count", None),
            Some(4.0)
        );
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_bucket", Some("0.1")),
            Some(3.0)
        );
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_bucket", Some("0.5")),
            Some(4.0)
        );
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_sum", None),
            Some(0.34)
        );

        // The next is due an interval after the late one, and on time.

        tokio::time::sleep(HEARTBEAT + Duration::from_millis(1)).await;
        let samples = HEALTH.samples();
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_count", None),
            Some(5.0)
        );
        assert_eq!(
            value(&samples, "muru_edge_loop_lag_seconds_sum", None),
            Some(0.34)
        );

        beating.abort();
    }

    #[test]
    fn the_cpu_time_of_the_process_only_grows() {
        let before = cpu_seconds();
        let mut spun = 0u64;

        while cpu_seconds() - before < 0.01 {
            spun = std::hint::black_box(spun.wrapping_add(1));
        }

        assert!(before > 0.0);
        assert!(cpu_seconds() >= before + 0.01);
    }
}
