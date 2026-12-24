//! The worker's own scaling signals (design specification section 7.3):
//! the CPU time it has used, how long its threads wait for the GIL when
//! Rust hands work back to Python, how late its event loop's heartbeat
//! runs, and how long requests handed from ASGI to WSGI wait for a
//! thread. The host relays them to the daemon, which turns the
//! growth between two reports into rates and percentiles.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use muru_proto::worker::v1::SIGNAL_BOUNDS_US;
use pyo3::prelude::*;

/// A cumulative histogram over `SIGNAL_BOUNDS_US`, with the count of
/// all after the bounds, and the sum of what was observed, so the
/// daemon can export it as a Prometheus histogram (section 11.1).
pub struct Histogram {
    counts: [AtomicU64; SIGNAL_BOUNDS_US.len() + 1],
    sum_us: AtomicU64,
}

impl Histogram {
    pub(crate) const fn new() -> Self {
        Self {
            counts: [const { AtomicU64::new(0) }; SIGNAL_BOUNDS_US.len() + 1],
            sum_us: AtomicU64::new(0),
        }
    }

    /// Count one observation.
    pub fn record(&self, value: Duration) {
        let micros = u64::try_from(value.as_micros()).unwrap_or(u64::MAX);
        let slot = SIGNAL_BOUNDS_US
            .iter()
            .position(|bound| micros <= *bound)
            .unwrap_or(SIGNAL_BOUNDS_US.len());
        self.counts[slot].fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(micros, Ordering::Relaxed);
    }

    /// The sum of every observation, in microseconds.
    pub(crate) fn sum_us(&self) -> u64 {
        self.sum_us.load(Ordering::Relaxed)
    }

    /// The counts at or below each bound, then the count of all.
    pub(crate) fn counts(&self) -> Vec<u64> {
        let mut total = 0;

        self.counts
            .iter()
            .map(|count| {
                total += count.load(Ordering::Relaxed);
                total
            })
            .collect()
    }

    /// The counts at or below each bound, then the count of all, as a
    /// JSON array.
    pub(crate) fn cumulative(&self) -> String {
        let counts: Vec<String> = self.counts().iter().map(u64::to_string).collect();
        format!("[{}]", counts.join(","))
    }
}

/// Waits from a thread being ready to run Python to holding the GIL.
pub static GIL_WAIT: Histogram = Histogram::new();

/// How much later than due the event loop's heartbeat ran.
pub static LOOP_LAG: Histogram = Histogram::new();

/// Waits of requests handed from ASGI to WSGI, from the handoff to an
/// application thread taking the request (section 6.14).
pub static HANDOFF_WAIT: Histogram = Histogram::new();

/// The CPU time this process has used, user and system, in
/// milliseconds.
fn cpu_ms() -> u64 {
    // SAFETY: getrusage fills the struct it is given; a zeroed rusage is
    // a valid value to pass.

    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };

    let ms = |time: libc::timeval| time.tv_sec as u64 * 1000 + time.tv_usec as u64 / 1000;
    ms(usage.ru_utime) + ms(usage.ru_stime)
}

/// Whether the interpreter runs with a GIL, once it has been asked: not
/// yet, no or yes.
///
/// Issue 1122: this is an atomic, not a `OnceLock`, because asking takes
/// the interpreter. A thread that found a `OnceLock` being set would wait
/// for it holding whatever it held, and an application thread holds the
/// GIL when it asks, so it waited for the thread setting it, which waited
/// for the GIL: the worker hung with no thread running Python. Here a
/// thread that finds no answer asks itself, holding no lock but the GIL,
/// and two that ask at once give the same answer.
struct GilEnabled(AtomicU8);

const NOT_ASKED: u8 = 0;
const WITHOUT_GIL: u8 = 1;
const WITH_GIL: u8 = 2;

impl GilEnabled {
    const fn new() -> Self {
        Self(AtomicU8::new(NOT_ASKED))
    }

    /// Ask the interpreter, which the caller holds, and keep the answer.
    fn settle(&self, py: Python<'_>) -> bool {
        let enabled = ask_gil_enabled(py);
        let value = if enabled { WITH_GIL } else { WITHOUT_GIL };
        self.0.store(value, Ordering::Relaxed);
        enabled
    }

    /// The answer, asked for with the interpreter attached if no thread
    /// has asked yet.
    fn get(&self) -> bool {
        match self.0.load(Ordering::Relaxed) {
            WITH_GIL => true,
            WITHOUT_GIL => false,
            _ => Python::attach(|py| self.settle(py)),
        }
    }
}

static GIL_ENABLED: GilEnabled = GilEnabled::new();

/// Ask the interpreter whether it runs with a GIL: always, unless it is
/// a free-threaded build with the GIL off.
fn ask_gil_enabled(py: Python<'_>) -> bool {
    py.import("sys")
        .and_then(|sys| sys.getattr("_is_gil_enabled"))
        .and_then(|is_enabled| is_enabled.call0())
        .and_then(|enabled| enabled.extract())
        .unwrap_or(true)
}

/// Settle whether the interpreter runs with a GIL while the caller holds
/// the interpreter, as `serve()` does before it detaches (issue 1128), so
/// the report thread's first status line needs no GIL: a worker whose
/// Python is stuck from the start still says it serves, and the host can
/// tell it apart from one that never got that far.
pub(crate) fn settle_gil_enabled(py: Python<'_>) {
    GIL_ENABLED.settle(py);
}

/// The GIL switch interval when the worker started to serve, in
/// microseconds; zero before that (section 6.4).
static SWITCH_INTERVAL_US: AtomicU64 = AtomicU64::new(0);

/// Keep the GIL switch interval in force while the caller holds the
/// interpreter, for the same reason: whoever set it, the application's
/// code included, has by the time the worker serves.
pub(crate) fn settle_switch_interval(py: Python<'_>) {
    let seconds: f64 = py
        .import("sys")
        .and_then(|sys| sys.call_method0("getswitchinterval"))
        .and_then(|interval| interval.extract())
        .unwrap_or(0.0);

    SWITCH_INTERVAL_US.store((seconds * 1e6).round() as u64, Ordering::Relaxed);
}

/// The switch interval as a member of a status line, once it is known.
fn switch_interval_field() -> String {
    match SWITCH_INTERVAL_US.load(Ordering::Relaxed) {
        0 => String::new(),
        us => format!(",\"switch_interval_us\":{us}"),
    }
}

/// Whether the interpreter runs with a GIL: always, unless it is a
/// free-threaded build with the GIL off. Asked when first needed, with
/// the interpreter taken only if `settle_gil_enabled` has not run; two
/// threads that need it at once may both ask.
pub(crate) fn gil_enabled() -> bool {
    GIL_ENABLED.get()
}

/// The signals as fields to add to a status line: the CPU time, whether
/// the interpreter has a GIL and its switch interval, and the three
/// histograms with their sums.
pub fn report_fields() -> String {
    format!(
        ",\"cpu_ms\":{},\"gil_enabled\":{},\"gil_wait\":{},\"gil_wait_us\":{},\"loop_lag\":{},\"loop_lag_us\":{},\"handoff_wait\":{},\"handoff_wait_us\":{}",
        cpu_ms(),
        gil_enabled(),
        GIL_WAIT.cumulative(),
        GIL_WAIT.sum_us(),
        LOOP_LAG.cumulative(),
        LOOP_LAG.sum_us(),
        HANDOFF_WAIT.cumulative(),
        HANDOFF_WAIT.sum_us()
    ) + &switch_interval_field()
        + &LOOP_WAITING.report_fields()
        + &crate::gc::report_field()
}

/// How many reports the most requests waiting is kept over (issue
/// 1303): with a report a second, the last five seconds, so a peak is
/// not gone from the gauge a second after it.
const PEAK_REPORTS: usize = 5;

/// The requests a worker has scheduled on its event loop whose tasks
/// have not started (section 7.3): how many now, and the most there were
/// over the last `PEAK_REPORTS` reports.
pub struct LoopWaiting {
    now: AtomicU64,
    highest: AtomicU64,
    /// The highest of each of the last reports, the oldest first.
    peaks: std::sync::Mutex<[u64; PEAK_REPORTS]>,
    /// The worker has an event loop: its heartbeat has run, or a
    /// request was scheduled on it.
    used: AtomicBool,
}

/// This worker's.
pub static LOOP_WAITING: LoopWaiting = LoopWaiting::new();

impl LoopWaiting {
    pub const fn new() -> Self {
        Self {
            now: AtomicU64::new(0),
            highest: AtomicU64::new(0),
            peaks: std::sync::Mutex::new([0; PEAK_REPORTS]),
            used: AtomicBool::new(false),
        }
    }

    /// The worker's event loop runs.
    pub fn has_a_loop(&self) {
        self.used.store(true, Ordering::Relaxed);
    }

    /// A request was scheduled on the loop.
    pub fn scheduled(&self) {
        let now = self.now.fetch_add(1, Ordering::Relaxed) + 1;
        self.highest.fetch_max(now, Ordering::Relaxed);
        self.used.store(true, Ordering::Relaxed);
    }

    /// Its task started, or will not.
    pub fn started(&self) {
        self.now.fetch_sub(1, Ordering::Relaxed);
    }

    /// The count now and the highest over the last `PEAK_REPORTS`
    /// times this was asked, this one included. The highest of the
    /// next starts over at the count now.
    pub fn take(&self) -> Option<(u64, u64)> {
        if !self.used.load(Ordering::Relaxed) {
            return None;
        }

        let now = self.now.load(Ordering::Relaxed);
        let highest = self.highest.swap(now, Ordering::Relaxed).max(now);

        // Only the report thread asks, so the lock is never waited for;
        // one poisoned by a panic still holds its figures.

        let mut peaks = self
            .peaks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        peaks.rotate_left(1);
        peaks[PEAK_REPORTS - 1] = highest;
        Some((now, peaks.iter().copied().max().unwrap_or(highest)))
    }

    /// The members of the status line, for a worker with an event loop.
    fn report_fields(&self) -> String {
        match self.take() {
            Some((now, highest)) => {
                format!(",\"loop_waiting\":{now},\"loop_waiting_max\":{highest}")
            }
            None => String::new(),
        }
    }
}

impl Default for LoopWaiting {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_requests_waiting_for_the_loop_are_counted_with_their_highest() {
        let waiting = LoopWaiting::new();
        assert_eq!(waiting.take(), None);

        waiting.scheduled();
        waiting.scheduled();
        waiting.scheduled();
        waiting.started();
        waiting.started();
        assert_eq!(waiting.take(), Some((1, 3)));

        // The highest is kept for five reports, the one it was first
        // in included, and then is that of the reports since.

        waiting.started();

        for _ in 0..4 {
            assert_eq!(waiting.take(), Some((0, 3)));
        }

        assert_eq!(waiting.take(), Some((0, 1)));
        assert_eq!(waiting.take(), Some((0, 0)));
        assert_eq!(
            waiting.report_fields(),
            ",\"loop_waiting\":0,\"loop_waiting_max\":0"
        );
    }

    #[test]
    fn a_histogram_counts_at_or_below_each_bound() {
        let histogram = Histogram::new();
        histogram.record(Duration::from_micros(50));
        histogram.record(Duration::from_millis(3));
        histogram.record(Duration::from_secs(60));
        assert_eq!(histogram.cumulative(), "[1,1,1,1,1,2,2,2,2,2,2,2,2,2,2,3]");
        assert_eq!(histogram.sum_us(), 50 + 3_000 + 60_000_000);
        assert!(cpu_ms() < u64::MAX);
    }

    /// Issue 1122: an application thread holding the GIL asks whether the
    /// interpreter has one while another thread, which asked first, waits
    /// for the GIL to find out. Neither may wait for the other.
    #[test]
    fn asking_for_the_gil_holding_it_does_not_wait_for_another_asking() {
        static ENABLED: GilEnabled = GilEnabled::new();

        Python::initialize();
        let (answered, answer) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            Python::attach(|_py| {
                let first = std::thread::spawn(|| ENABLED.get());

                // The first asker is waiting for the GIL this thread holds
                // by the time it asks itself.

                std::thread::sleep(Duration::from_millis(200));
                let held = ENABLED.get();
                let _ = answered.send(held);
                first
            })
            .join()
        });

        let held = answer
            .recv_timeout(Duration::from_secs(10))
            .expect("the thread holding the GIL waited for the one asking without it");
        assert_eq!(held, ENABLED.get());
    }
}
