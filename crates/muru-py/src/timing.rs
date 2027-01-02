//! Where a request's time went inside the worker before its response
//! head (design specification section 5.3): the stretches the worker
//! reports to the edge on every response head, which the edge exports as
//! the phases of `muru_request_phase_seconds`.
//!
//! Each mark is one reading of the monotonic clock, taken where the
//! worker already handles the step, and kept in an atomic so that the
//! thread that takes it never waits for another. The clock is the one
//! the edge reads too (`muru_proto::clock`), so the first and the last
//! stretch, the request head's crossing and the response head's, can be
//! told from one reading on each side.
//!
//! The timing also sums what the request waited for over its whole
//! length, which the worker reports as the response ends: its waits for
//! the GIL, the garbage collections that ran meanwhile, and its waits
//! for the event loop.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use muru_proto::clock::{crossing, monotonic_ns};
use muru_proto::worker::v1 as pb;
use muru_proto::worker::v1::progress::Stage;

use crate::progress::Place;

/// The marks of one request. A mark of 0 has not been taken.
#[derive(Debug)]
pub struct Timing {
    /// How long the request head took to reach the worker, when the edge
    /// said when it wrote it and the two clocks agree.
    transit: Option<Duration>,
    /// When the worker decoded the request head.
    decoded: u64,
    /// When a thread started the request: the WSGI pool's thread taking
    /// the job, or the thread that starts ASGI requests.
    picked: AtomicU64,
    /// When that thread held the GIL.
    held: AtomicU64,
    /// When the application was called, or for ASGI its task scheduled
    /// on the event loop.
    called: AtomicU64,
    /// When the task first ran on the event loop: an ASGI request's, or
    /// that of a request handed from WSGI to ASGI.
    running: AtomicU64,
    /// When a request handed from WSGI to ASGI was scheduled on the
    /// event loop (section 6.14, issue 1377): its wait for the loop runs
    /// from here, since its `called` mark is its WSGI application's.
    rescheduled: AtomicU64,
    /// When the application produced the response head.
    head: AtomicU64,
    /// The request was handed between WSGI and ASGI (section 6.14): the
    /// marks before the application describe its first interface, and
    /// the second takes none of them again.
    handed: AtomicBool,
    /// The request's waits for the GIL so far, in nanoseconds, and how
    /// many: where the worker measures a wait on the request's behalf,
    /// which is as a thread takes it and each time the event loop is
    /// woken for it.
    gil_wait: AtomicU64,
    gil_waits: AtomicU32,
    /// Its waits for the event loop after its task started, in
    /// nanoseconds: from the worker scheduling a wake of the task to the
    /// loop running it.
    loop_wait: AtomicU64,
    /// The time the worker had spent collecting garbage when the request
    /// started, in nanoseconds.
    gc_before: u64,
    /// The application thread that ran the request, by its index among
    /// the worker's (issue 1408); `NO_THREAD` until one has.
    thread: AtomicU32,
    /// The request's task was scheduled on the event loop, rather than its
    /// application called on a thread, at the `called` mark.
    scheduled: AtomicBool,
    /// Whether the request's CPU time is read: not when the edge asks for
    /// none (issue 1453).
    reads_cpu: bool,
    /// What the application thread that has the request had used of its
    /// CPU clock when it took it, in nanoseconds and one, and what the
    /// request has used on application threads by the last reading,
    /// likewise (issue 1451); 0 while none has had it. `cpu_before` is
    /// what it had used when that thread took it, on one it was on
    /// before.
    cpu_from: AtomicU64,
    cpu: AtomicU64,
    cpu_before: AtomicU64,
    /// A PROGRESS frame is on its way through the request's output, and
    /// the next waits until it is written.
    telling: AtomicBool,
    /// How far its WSGI application is, as an `AppPhase` (section 11.7);
    /// 0 while none runs.
    phase: AtomicU8,
}

/// How far a request's WSGI application is, for inspection (section
/// 11.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AppPhase {
    /// The application has been called and has not returned.
    Call = 1,
    /// Its response is being iterated.
    Iteration = 2,
    /// Its response's `close()` runs.
    Close = 3,
}

/// What `Timing::thread` holds when no application thread ran the
/// request.
const NO_THREAD: u32 = u32::MAX;

/// The time the worker has spent collecting garbage, in nanoseconds.
fn gc_nanos() -> u64 {
    crate::gc::totals().iter().map(|(_, nanos)| nanos).sum()
}

/// A mark, once it has been taken.
fn read(slot: &AtomicU64) -> Option<u64> {
    Some(slot.load(Ordering::Relaxed)).filter(|at| *at != 0)
}

/// The microseconds from one reading of the monotonic clock to another.
fn micros(from: u64, to: u64) -> u64 {
    to.saturating_sub(from) / 1_000
}

/// The stretches of a request before its application, in microseconds.
struct Waits {
    pickup: Option<u64>,
    gil: Option<u64>,
    prepare: Option<u64>,
    event_loop: Option<u64>,
}

impl Timing {
    /// The timing of a request whose head the worker has just decoded,
    /// which the edge wrote at `dispatched_mono_ns` by its reading of the
    /// monotonic clock, 0 when it gave none. `reads_cpu` is whether its
    /// CPU time is read.
    pub fn decoded(dispatched_mono_ns: u64, reads_cpu: bool) -> Self {
        Self {
            reads_cpu,
            ..Self::decoded_at(dispatched_mono_ns, monotonic_ns())
        }
    }

    /// Whether the request's CPU time is read (issue 1453).
    pub fn reads_cpu(&self) -> bool {
        self.reads_cpu
    }

    fn decoded_at(dispatched_mono_ns: u64, now: u64) -> Self {
        Self {
            transit: crossing(dispatched_mono_ns, now),
            decoded: now,
            picked: AtomicU64::new(0),
            held: AtomicU64::new(0),
            called: AtomicU64::new(0),
            running: AtomicU64::new(0),
            rescheduled: AtomicU64::new(0),
            head: AtomicU64::new(0),
            handed: AtomicBool::new(false),
            gil_wait: AtomicU64::new(0),
            gil_waits: AtomicU32::new(0),
            loop_wait: AtomicU64::new(0),
            gc_before: gc_nanos(),
            thread: AtomicU32::new(NO_THREAD),
            scheduled: AtomicBool::new(false),
            reads_cpu: true,
            cpu_from: AtomicU64::new(0),
            cpu: AtomicU64::new(0),
            cpu_before: AtomicU64::new(0),
            telling: AtomicBool::new(false),
            phase: AtomicU8::new(0),
        }
    }

    /// When the application produced the response head, by the monotonic
    /// clock in nanoseconds; none while it has not.
    pub fn head_at(&self) -> Option<u64> {
        read(&self.head)
    }

    /// The request's WSGI application is in this phase now.
    pub fn enter(&self, phase: AppPhase) {
        self.phase.store(phase as u8, Ordering::Relaxed);
    }

    /// The phase the request's WSGI application is in, as inspection
    /// names it; none while no WSGI application runs.
    pub fn phase(&self) -> Option<&'static str> {
        match self.phase.load(Ordering::Relaxed) {
            1 => Some("call"),
            2 => Some("iteration"),
            3 => Some("close"),
            _ => None,
        }
    }

    /// The application thread with this index among the worker's runs
    /// the request's application code. The first to do so stays.
    pub fn ran_on(&self, thread: u32) {
        let _ =
            self.thread
                .compare_exchange(NO_THREAD, thread, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Take a mark once: the first reading stays.
    fn mark(slot: &AtomicU64, at: u64) {
        // Released, so what was noted before a mark is seen with it.

        let _ = slot.compare_exchange(0, at, Ordering::Release, Ordering::Relaxed);
    }

    fn open(&self) -> bool {
        !self.handed.load(Ordering::Relaxed)
    }

    /// How long the worker has had the request at `now`, a reading of
    /// the monotonic clock.
    pub fn age(&self, now: u64) -> Duration {
        Duration::from_nanos(now.saturating_sub(self.decoded))
    }

    /// A thread has the request from `ready`, a reading of the monotonic
    /// clock, and is about to wait for the GIL. Taken before that wait
    /// ends, so a request still in it is known to be (issue 1451).
    pub fn taken(&self, ready: u64) {
        if self.open() {
            Self::mark(&self.picked, ready);
        }
    }

    /// An application thread took the request, having used `reading` of
    /// its CPU clock until then.
    pub fn cpu_from(&self, reading: Option<u64>) {
        if let Some(reading) = reading {
            let before = self.cpu.load(Ordering::Relaxed).saturating_sub(1);
            self.cpu_before.store(before, Ordering::Relaxed);
            self.cpu_from
                .store(reading.saturating_add(1), Ordering::Relaxed);
            self.cpu.fetch_max(1, Ordering::Relaxed);
        }
    }

    /// Note what the application thread that took the request has used of
    /// its CPU clock now, which is what `clock` reads and this returns.
    /// The clock is left alone, and there is nothing to return, when it
    /// was not read as the thread took the request.
    pub fn cpu_read(&self, clock: impl FnOnce() -> Option<u64>) -> Option<u64> {
        let from = Some(self.cpu_from.load(Ordering::Relaxed)).filter(|from| *from != 0)?;
        let reading = clock()?;
        let used = reading.saturating_add(1).saturating_sub(from)
            + self.cpu_before.load(Ordering::Relaxed);
        self.cpu
            .fetch_max(used.saturating_add(1), Ordering::Relaxed);
        Some(reading)
    }

    /// The CPU time the request has used on an application thread, in
    /// microseconds, by the last reading; none when it has been on none.
    pub fn cpu_us(&self) -> Option<u64> {
        self.cpu
            .load(Ordering::Relaxed)
            .checked_sub(1)
            .map(|nanos| nanos / 1_000)
    }

    /// Claim the one PROGRESS frame that may be on its way at a time.
    /// False while the last has still to be written.
    pub fn tell(&self) -> bool {
        !self.telling.swap(true, Ordering::Relaxed)
    }

    /// That frame has been taken from the request's output, or never went.
    pub fn told(&self) {
        self.telling.store(false, Ordering::Relaxed);
    }

    /// A thread started the request at `ready`, a reading of the
    /// monotonic clock, and then waited `waited` for the GIL.
    pub fn picked_up(&self, ready: u64, waited: Duration) {
        self.gil_waited(waited);
        self.started(ready, waited);
    }

    /// The marks of a thread starting the request.
    fn started(&self, ready: u64, waited: Duration) {
        if self.open() {
            Self::mark(&self.picked, ready);
            Self::mark(
                &self.held,
                ready.saturating_add(u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX)),
            );
        }
    }

    /// The application is about to be called on this thread.
    pub fn called(&self) {
        if self.open() {
            Self::mark(&self.called, monotonic_ns());
        }
    }

    /// The request's task is about to be scheduled on the event loop.
    pub fn scheduled(&self) {
        self.scheduled.store(true, Ordering::Relaxed);
        self.called();
    }

    /// The request's task runs on the event loop for the first time.
    /// The task of a request handed from WSGI takes the mark too: it is
    /// the one mark of the ASGI side such a request has.
    pub fn running(&self) {
        if self.open() || self.rescheduled.load(Ordering::Relaxed) != 0 {
            Self::mark(&self.running, monotonic_ns());
        }
    }

    /// The application produced the response head: start_response's head
    /// is on its way, or http.response.start was sent.
    pub fn head(&self) {
        Self::mark(&self.head, monotonic_ns());
    }

    /// Whether the application has produced the response head.
    pub fn head_produced(&self) -> bool {
        self.head.load(Ordering::Relaxed) != 0
    }

    /// The request's thread, or the event loop on its behalf, waited
    /// `waited` for the GIL. A build without a GIL has no such wait.
    pub fn gil_waited(&self, waited: Duration) {
        if crate::signals::gil_enabled() {
            let nanos = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX);
            self.gil_wait.fetch_add(nanos, Ordering::Relaxed);
            self.gil_waits.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The event loop ran a wake of the request's task that the worker
    /// scheduled at `scheduled`, a reading of the monotonic clock.
    pub fn loop_waited(&self, scheduled: u64) {
        let waited = monotonic_ns().saturating_sub(scheduled);
        self.loop_wait.fetch_add(waited, Ordering::Relaxed);
    }

    /// Fill in what the request waited for where its worker measures a wait, on the
    /// message that goes with the response's end.
    pub fn fill_totals(&self, end: &mut pb::End) {
        self.fill_totals_with(end, crate::signals::gil_enabled(), gc_nanos());
    }

    fn fill_totals_with(&self, end: &mut pb::End, gil: bool, gc_now: u64) {
        if gil {
            end.gil_wait_us = Some(self.gil_wait.load(Ordering::Relaxed) / 1_000);
            end.gil_waits = Some(self.gil_waits.load(Ordering::Relaxed));
        }

        end.gc_pause_us = Some(gc_now.saturating_sub(self.gc_before) / 1_000);
        end.cpu_us = self.cpu_us();

        // A request that ran on the event loop waited for it as it
        // started, which is its `loop` phase too, and at each wake since.

        let rescheduled = self.rescheduled.load(Ordering::Relaxed);
        let running = self.running.load(Ordering::Relaxed);
        let woken = self.loop_wait.load(Ordering::Relaxed);

        let scheduled = if rescheduled != 0 {
            rescheduled
        } else {
            self.called.load(Ordering::Relaxed)
        };

        if running != 0 || woken != 0 {
            let first = if running != 0 && scheduled != 0 {
                running.saturating_sub(scheduled)
            } else {
                0
            };
            end.loop_held_us = Some(first.saturating_add(woken) / 1_000);
        }
    }

    /// The request was handed to the worker's other interface.
    pub fn hand_off(&self) {
        self.handed.store(true, Ordering::Relaxed);
    }

    /// A request handed from WSGI to ASGI is about to be scheduled on
    /// the event loop, where it waits for its task to start as any ASGI
    /// request does (issue 1377).
    pub fn handed_to_loop(&self) {
        self.hand_off();
        Self::mark(&self.rescheduled, monotonic_ns());
    }

    /// The stretches before the application that are over, each present
    /// when both its marks have been taken.
    fn waits(&self) -> Waits {
        let picked = read(&self.picked);
        let held = read(&self.held);
        let called = read(&self.called);

        // A request handed from WSGI to ASGI waited for the loop from
        // the handoff, in the middle of its application's time.

        let scheduled = read(&self.rescheduled).or(called);

        Waits {
            pickup: picked.map(|picked| micros(self.decoded, picked)),
            gil: picked.zip(held).map(|(picked, held)| micros(picked, held)),
            prepare: held.zip(called).map(|(held, called)| micros(held, called)),
            event_loop: scheduled
                .zip(read(&self.running))
                .map(|(scheduled, running)| micros(scheduled, running)),
        }
    }

    /// Where the request has got to (issue 1451). Its waits for the GIL
    /// and the event loop are its first, before the application starts;
    /// one handed from WSGI to ASGI goes back to waiting for the loop.
    pub fn stage(&self) -> Stage {
        let taken = |slot: &AtomicU64| slot.load(Ordering::Acquire) != 0;

        if taken(&self.rescheduled) {
            return if taken(&self.running) {
                Stage::Handler
            } else {
                Stage::Loop
            };
        }

        if self.handed.load(Ordering::Relaxed) || self.head_produced() {
            Stage::Handler
        } else if !taken(&self.picked) {
            Stage::Pickup
        } else if !taken(&self.held) {
            Stage::Gil
        } else if !taken(&self.called) {
            Stage::Prepare
        } else if self.scheduled.load(Ordering::Relaxed) && !taken(&self.running) {
            Stage::Loop
        } else {
            Stage::Handler
        }
    }

    /// What a PROGRESS frame says of the request at `now`, a reading of
    /// the monotonic clock, at the `place` it was found.
    pub fn progress(&self, place: Place, now: u64) -> pb::Progress {
        let waits = self.waits();

        pb::Progress {
            stage: place.stage as i32,
            thread: place.thread,
            pickup_us: waits.pickup,
            gil_us: waits.gil,
            prepare_us: waits.prepare,
            loop_us: waits.event_loop,
            cpu_us: self.cpu_us(),
            at_us: micros(self.decoded, now),
        }
    }

    /// Fill in the stretches of a response head that is about to be
    /// written. A stretch whose marks were not both taken is left out.
    pub fn fill(&self, head: &mut pb::ResponseHead) {
        let called = read(&self.called);
        let running = read(&self.running);
        let produced = read(&self.head);
        let waits = self.waits();

        head.transit_us = self
            .transit
            .map(|transit| u64::try_from(transit.as_micros()).unwrap_or(u64::MAX));
        head.pickup_us = waits.pickup;
        head.gil_us = waits.gil;
        head.prepare_us = waits.prepare;
        head.loop_us = waits.event_loop;

        // The handler of a request handed from WSGI to ASGI is the WSGI
        // view before the wait for the loop and the ASGI application
        // after it, so the stretches still add up.

        head.handler_us = match read(&self.rescheduled) {
            Some(_) => called
                .zip(produced)
                .map(|(called, produced)| micros(called, produced))
                .map(|whole| whole.saturating_sub(waits.event_loop.unwrap_or(0))),
            None => running
                .or(called)
                .zip(produced)
                .map(|(began, produced)| micros(began, produced)),
        };
        head.head_sent_mono_ns = produced.unwrap_or(0);
        head.thread = Some(self.thread.load(Ordering::Relaxed)).filter(|at| *at != NO_THREAD);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(timing: &Timing) -> pb::ResponseHead {
        let mut head = pb::ResponseHead::default();
        timing.fill(&mut head);
        head
    }

    #[test]
    fn a_request_is_in_a_phase_of_its_application_once_it_is_called() {
        let timing = Timing::decoded_at(0, 1_000_000);
        assert_eq!(timing.phase(), None);
        assert!(!timing.head_produced());

        for (phase, name) in [
            (AppPhase::Call, "call"),
            (AppPhase::Iteration, "iteration"),
            (AppPhase::Close, "close"),
        ] {
            timing.enter(phase);
            assert_eq!(timing.phase(), Some(name));
        }

        timing.head();
        assert!(timing.head_produced());
    }

    #[test]
    fn the_stretches_of_a_wsgi_request_follow_one_another() {
        let timing = Timing::decoded_at(1_000_000, 1_020_000);
        timing.started(1_050_000, Duration::from_micros(5));
        Timing::mark(&timing.called, 1_075_000);
        Timing::mark(&timing.head, 2_075_000);

        let head = filled(&timing);

        assert_eq!(head.transit_us, Some(20));
        assert_eq!(head.pickup_us, Some(30));
        assert_eq!(head.gil_us, Some(5));
        assert_eq!(head.prepare_us, Some(20));
        assert_eq!(head.loop_us, None);
        assert_eq!(head.handler_us, Some(1_000));
        assert_eq!(head.head_sent_mono_ns, 2_075_000);
    }

    #[test]
    fn an_asgi_request_waits_for_the_loop_before_its_handler() {
        let timing = Timing::decoded_at(0, 1_000_000);
        timing.started(1_010_000, Duration::from_micros(2));
        Timing::mark(&timing.called, 1_030_000);
        Timing::mark(&timing.running, 4_030_000);
        Timing::mark(&timing.head, 4_530_000);

        let head = filled(&timing);

        // The edge gave no reading, so the crossing is not known.

        assert_eq!(head.transit_us, None);
        assert_eq!(head.loop_us, Some(3_000));
        assert_eq!(head.handler_us, Some(500));
    }

    #[test]
    fn a_negative_clock_difference_gives_no_transit() {
        let timing = Timing::decoded_at(2_000_000, 1_000_000);

        assert_eq!(filled(&timing).transit_us, None);
    }

    #[test]
    fn a_request_handed_across_keeps_the_marks_of_its_first_interface() {
        let timing = Timing::decoded_at(0, 1_000);
        timing.started(2_000, Duration::ZERO);
        Timing::mark(&timing.called, 3_000);
        timing.hand_off();

        // The second interface's start is not the request's.

        timing.started(9_000_000, Duration::from_millis(1));
        timing.running();
        timing.head();

        let head = filled(&timing);

        assert_eq!(head.pickup_us, Some(1));
        assert_eq!(head.loop_us, None);
        assert!(head.handler_us.is_some());
    }

    #[test]
    fn a_request_handed_to_the_loop_waits_for_it_within_its_handler() {
        let timing = Timing::decoded_at(0, 1_000);
        timing.started(2_000, Duration::ZERO);
        Timing::mark(&timing.called, 1_000_000);

        // The view ran for 2 ms, the request waited 5 ms for the loop
        // and the ASGI application took 1 ms to produce the head.

        timing.hand_off();
        Timing::mark(&timing.rescheduled, 3_000_000);
        timing.running();
        timing.running.store(8_000_000, Ordering::Relaxed);
        Timing::mark(&timing.head, 9_000_000);

        let head = filled(&timing);

        assert_eq!(head.prepare_us, Some(998));
        assert_eq!(head.loop_us, Some(5_000));
        assert_eq!(head.handler_us, Some(3_000));

        let mut end = pb::End::default();
        timing.fill_totals_with(&mut end, false, timing.gc_before);
        assert_eq!(end.loop_held_us, Some(5_000));
    }

    #[test]
    fn the_totals_sum_what_the_request_waited_for() {
        let timing = Timing::decoded_at(0, 1_000_000);
        timing.gil_wait.store(3_500_000, Ordering::Relaxed);
        timing.gil_waits.store(4, Ordering::Relaxed);
        Timing::mark(&timing.called, 2_000_000);
        Timing::mark(&timing.running, 2_400_000);
        timing.loop_wait.store(1_600_000, Ordering::Relaxed);

        let mut end = pb::End::default();
        timing.fill_totals_with(&mut end, true, timing.gc_before + 250_000);

        assert_eq!(end.gil_wait_us, Some(3_500));
        assert_eq!(end.gil_waits, Some(4));
        assert_eq!(end.gc_pause_us, Some(250));

        // The wait as the task started, 400 µs, and the wakes since.

        assert_eq!(end.loop_held_us, Some(2_000));
    }

    /// Issue 1453: the CPU time is that of the thread that had the
    /// request, from where its clock stood then, and a second thread's is
    /// added to it.
    #[test]
    fn the_totals_have_the_cpu_time_of_each_thread_that_had_the_request() {
        let timing = Timing::decoded_at(0, 1_000_000);
        let used = |timing: &Timing| {
            let mut end = pb::End::default();
            timing.fill_totals_with(&mut end, true, timing.gc_before);
            end.cpu_us
        };

        // On no thread yet, a reading is of nothing.

        timing.cpu_read(|| Some(9_000_000));
        assert_eq!(used(&timing), None);

        timing.cpu_from(Some(5_000_000));
        assert_eq!(used(&timing), Some(0));

        timing.cpu_read(|| Some(7_000_000));
        assert_eq!(used(&timing), Some(2_000));

        // The clock of the second thread stands elsewhere.

        timing.cpu_from(Some(1_000_000));
        assert_eq!(used(&timing), Some(2_000));
        timing.cpu_read(|| Some(1_500_000));
        assert_eq!(used(&timing), Some(2_500));

        // A clock that cannot be read changes nothing.

        timing.cpu_read(|| None);
        assert_eq!(used(&timing), Some(2_500));
    }

    #[test]
    fn a_wait_that_does_not_apply_is_absent_from_the_totals() {
        // A WSGI request on a build without a GIL.

        let timing = Timing::decoded_at(0, 1_000_000);
        Timing::mark(&timing.called, 2_000_000);

        let mut end = pb::End::default();
        timing.fill_totals_with(&mut end, false, timing.gc_before);

        assert_eq!(end.gil_wait_us, None);
        assert_eq!(end.gil_waits, None);
        assert_eq!(end.loop_held_us, None);
        assert_eq!(end.gc_pause_us, Some(0));
    }

    #[test]
    fn a_head_with_no_marks_says_nothing() {
        let head = filled(&Timing::decoded_at(0, 1_000));

        assert_eq!(head.pickup_us, None);
        assert_eq!(head.handler_us, None);
        assert_eq!(head.head_sent_mono_ns, 0);
        assert_eq!(head.thread, None);
    }

    /// Issue 1408: the head names the application thread that ran the
    /// request, the first when it was handed to another.
    #[test]
    fn a_head_names_the_first_application_thread_that_ran_the_request() {
        let timing = Timing::decoded_at(0, 1_000);
        timing.ran_on(0);
        timing.ran_on(3);

        assert_eq!(filled(&timing).thread, Some(0));
    }
}
