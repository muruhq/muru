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

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use muru_proto::clock::{crossing, monotonic_ns};
use muru_proto::worker::v1 as pb;

/// The marks of one request. A mark of 0 has not been taken.
#[derive(Debug)]
pub struct Timing {
    /// How long the request head took to reach the worker, when the edge
    /// said when it wrote it and the two clocks agree.
    transit: Option<Duration>,
    /// When the worker decoded the request head.
    decoded: u64,
    /// When a thread started the request: the WSGI pool's thread taking
    /// the job, or the blocking thread starting the ASGI task.
    picked: AtomicU64,
    /// When that thread held the GIL.
    held: AtomicU64,
    /// When the application was called, or for ASGI its task scheduled
    /// on the event loop.
    called: AtomicU64,
    /// ASGI only: when the task first ran on the event loop.
    running: AtomicU64,
    /// When the application produced the response head.
    head: AtomicU64,
    /// The request was handed between WSGI and ASGI (section 6.14): the
    /// marks before the application describe its first interface, and
    /// the second takes none of them again.
    handed: AtomicBool,
}

impl Timing {
    /// The timing of a request whose head the worker has just decoded,
    /// which the edge wrote at `dispatched_mono_ns` by its reading of the
    /// monotonic clock, 0 when it gave none.
    pub fn decoded(dispatched_mono_ns: u64) -> Self {
        Self::decoded_at(dispatched_mono_ns, monotonic_ns())
    }

    fn decoded_at(dispatched_mono_ns: u64, now: u64) -> Self {
        Self {
            transit: crossing(dispatched_mono_ns, now),
            decoded: now,
            picked: AtomicU64::new(0),
            held: AtomicU64::new(0),
            called: AtomicU64::new(0),
            running: AtomicU64::new(0),
            head: AtomicU64::new(0),
            handed: AtomicBool::new(false),
        }
    }

    /// Take a mark once: the first reading stays.
    fn mark(slot: &AtomicU64, at: u64) {
        let _ = slot.compare_exchange(0, at, Ordering::Relaxed, Ordering::Relaxed);
    }

    fn open(&self) -> bool {
        !self.handed.load(Ordering::Relaxed)
    }

    /// A thread started the request at `ready`, a reading of the
    /// monotonic clock, and then waited `waited` for the GIL.
    pub fn picked_up(&self, ready: u64, waited: Duration) {
        if self.open() {
            Self::mark(&self.picked, ready);
            Self::mark(
                &self.held,
                ready.saturating_add(u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX)),
            );
        }
    }

    /// The application is about to be called, or its task scheduled on
    /// the event loop.
    pub fn called(&self) {
        if self.open() {
            Self::mark(&self.called, monotonic_ns());
        }
    }

    /// The request's task runs on the event loop for the first time.
    pub fn running(&self) {
        if self.open() {
            Self::mark(&self.running, monotonic_ns());
        }
    }

    /// The application produced the response head: start_response's head
    /// is on its way, or http.response.start was sent.
    pub fn head(&self) {
        Self::mark(&self.head, monotonic_ns());
    }

    /// The request was handed to the worker's other interface.
    pub fn hand_off(&self) {
        self.handed.store(true, Ordering::Relaxed);
    }

    /// Fill in the stretches of a response head that is about to be
    /// written. A stretch whose marks were not both taken is left out.
    pub fn fill(&self, head: &mut pb::ResponseHead) {
        let read = |slot: &AtomicU64| Some(slot.load(Ordering::Relaxed)).filter(|at| *at != 0);
        let micros = |from: u64, to: u64| to.saturating_sub(from) / 1_000;

        let picked = read(&self.picked);
        let held = read(&self.held);
        let called = read(&self.called);
        let running = read(&self.running);
        let produced = read(&self.head);

        head.transit_us = self
            .transit
            .map(|transit| u64::try_from(transit.as_micros()).unwrap_or(u64::MAX));
        head.pickup_us = picked.map(|picked| micros(self.decoded, picked));
        head.gil_us = picked.zip(held).map(|(picked, held)| micros(picked, held));
        head.prepare_us = held.zip(called).map(|(held, called)| micros(held, called));
        head.loop_us = called
            .zip(running)
            .map(|(called, running)| micros(called, running));
        head.handler_us = running
            .or(called)
            .zip(produced)
            .map(|(began, produced)| micros(began, produced));
        head.head_sent_mono_ns = produced.unwrap_or(0);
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
    fn the_stretches_of_a_wsgi_request_follow_one_another() {
        let timing = Timing::decoded_at(1_000_000, 1_020_000);
        timing.picked_up(1_050_000, Duration::from_micros(5));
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
        timing.picked_up(1_010_000, Duration::from_micros(2));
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
        timing.picked_up(2_000, Duration::ZERO);
        Timing::mark(&timing.called, 3_000);
        timing.hand_off();

        // The second interface's start is not the request's.

        timing.picked_up(9_000_000, Duration::from_millis(1));
        timing.running();
        timing.head();

        let head = filled(&timing);

        assert_eq!(head.pickup_us, Some(1));
        assert_eq!(head.loop_us, None);
        assert!(head.handler_us.is_some());
    }

    #[test]
    fn a_head_with_no_marks_says_nothing() {
        let head = filled(&Timing::decoded_at(0, 1_000));

        assert_eq!(head.pickup_us, None);
        assert_eq!(head.handler_us, None);
        assert_eq!(head.head_sent_mono_ns, 0);
    }
}
