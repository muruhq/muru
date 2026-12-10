//! The bar a recent request's row draws of where its time went (design
//! specification section 10.7): its phases side by side, each as wide as
//! its share of the request's total, in the colours of the phase chart.

use std::time::Duration;

/// What a request's record says of its time (section 11.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Times {
    /// From its arrival to its end.
    pub total: Duration,
    /// Its wait for a worker's slot.
    pub queue: Duration,
    /// The time the edge puts down to the application, which a request
    /// with no phases of its own is drawn with.
    pub application: Duration,
    /// Its phases other than the queue, in the order of `PHASES`: edge,
    /// transit, pickup, gil, prepare, loop, handler, return and body.
    /// Each is none where the request did not go through it.
    pub phases: [Option<Duration>; 9],
    /// Its waits for the GIL where its worker measures one, the one
    /// as it started included.
    pub gil_wait: Option<Duration>,
    /// The collections that ran while it was in flight.
    pub gc_pause: Option<Duration>,
    /// Its waits for the event loop over its whole length, the one as
    /// it started included.
    pub loop_held: Option<Duration>,
}

/// The phases of a bar, in the order a request goes through them, each
/// with the group its colour comes from.
pub const PHASES: [(&str, &str); 10] = [
    ("edge", "muru"),
    ("queue", "queued"),
    ("transit", "muru"),
    ("pickup", "delayed"),
    ("gil", "delayed"),
    ("prepare", "muru"),
    ("loop", "delayed"),
    ("handler", "app"),
    ("return", "muru"),
    ("body", "app"),
];

/// One phase's part of a bar.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// The phase's name, which is its class's suffix.
    pub phase: &'static str,
    /// Its width as a percentage of the bar.
    pub width: String,
}

/// A request's bar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhaseBar {
    /// The phases that took any time, in order.
    pub spans: Vec<Span>,
    /// Each phase in milliseconds, and the waits over the whole request
    /// where there were any, as the bar's title.
    pub title: String,
    /// The request waited for a worker for more than half of its
    /// total.
    pub queued: bool,
    /// The request was delayed inside its worker for more than half of
    /// its total: for a thread, for the GIL and for the event loop.
    pub delayed: bool,
}

fn ms(duration: Duration) -> String {
    let ms = duration.as_secs_f64() * 1e3;

    if ms >= 100.0 {
        format!("{ms:.0} ms")
    } else if ms >= 10.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.2} ms")
    }
}

/// The bar of a request from its times.
pub fn bar(times: &Times) -> PhaseBar {
    let [
        edge,
        transit,
        pickup,
        gil,
        prepare,
        event_loop,
        handler,
        returning,
        body,
    ] = times.phases;

    // A request no worker timed, one the edge answered itself or passed
    // to an upstream, has its queue and what the edge puts down to the
    // application.

    let measured = times.phases.iter().any(Option::is_some);

    let handler = if measured {
        handler
    } else {
        Some(times.application).filter(|application| !application.is_zero())
    };

    let phases = [
        edge,
        Some(times.queue),
        transit,
        pickup,
        gil,
        prepare,
        event_loop,
        handler,
        returning,
        body,
    ];

    let sum: Duration = phases.iter().flatten().sum();
    let whole = sum.max(times.total).as_secs_f64();
    let mut spans = Vec::new();
    let mut title = Vec::new();

    for ((phase, _), took) in PHASES.iter().zip(phases) {
        let Some(took) = took.filter(|took| !took.is_zero()) else {
            continue;
        };

        title.push(format!("{phase} {}", ms(took)));

        if whole > 0.0 {
            spans.push(Span {
                phase,
                width: format!("{:.1}", took.as_secs_f64() / whole * 100.0),
            });
        }
    }

    // The waits over the whole request, which take in the phase of the
    // same name.

    let whole_wait = |over: Option<Duration>, phase: Option<Duration>| {
        over.unwrap_or_default().max(phase.unwrap_or_default())
    };
    let gil_wait = whole_wait(times.gil_wait, gil);
    let loop_held = whole_wait(times.loop_held, event_loop);

    for (name, took) in [
        ("GIL waits", times.gil_wait),
        ("event loop waits", times.loop_held),
        ("collector pauses", times.gc_pause),
    ] {
        if let Some(took) = took.filter(|took| !took.is_zero()) {
            title.push(format!("{name} {} in all", ms(took)));
        }
    }

    let delay = pickup.unwrap_or_default() + gil_wait + loop_held;
    let mostly = |part: Duration| !times.total.is_zero() && part > times.total / 2;

    PhaseBar {
        spans,
        title: title.join(", "),
        queued: mostly(times.queue),
        delayed: mostly(delay),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn micros(micros: u64) -> Option<Duration> {
        Some(Duration::from_micros(micros))
    }

    #[test]
    fn a_bar_has_a_span_for_each_phase_that_took_time() {
        let made = bar(&Times {
            total: Duration::from_millis(10),
            queue: Duration::from_millis(1),
            phases: [
                micros(500),
                micros(100),
                micros(400),
                None,
                micros(200),
                micros(0),
                micros(7000),
                micros(100),
                micros(700),
            ],
            ..Times::default()
        });

        let phases: Vec<_> = made.spans.iter().map(|span| span.phase).collect();
        assert_eq!(
            phases,
            [
                "edge", "queue", "transit", "pickup", "prepare", "handler", "return", "body"
            ]
        );
        assert_eq!(made.spans[0].width, "5.0");
        assert_eq!(made.spans[5].width, "70.0");
        assert!(
            made.title
                .starts_with("edge 0.50 ms, queue 1.00 ms, transit 0.10 ms")
        );
        assert!(!made.queued && !made.delayed);
    }

    #[test]
    fn a_request_mostly_queued_or_mostly_delayed_is_marked_as_which() {
        let queued = |times: Times| bar(&times).queued;
        let delayed = |times: Times| bar(&times).delayed;
        let total = Duration::from_millis(10);

        // The queue alone.

        assert!(queued(Times {
            total,
            queue: Duration::from_millis(6),
            ..Times::default()
        }));
        assert!(!queued(Times {
            total,
            queue: Duration::from_millis(5),
            ..Times::default()
        }));

        // The delay inside the worker is apart from the queue. The waits
        // the worker totalled count, and take in the phase of the same
        // name instead of adding to it.

        assert!(delayed(Times {
            total,
            queue: Duration::from_millis(1),
            phases: [
                None,
                None,
                micros(1000),
                micros(1000),
                None,
                None,
                None,
                None,
                None
            ],
            gil_wait: micros(4500),
            ..Times::default()
        }));
        assert!(!delayed(Times {
            total,
            queue: Duration::from_millis(1),
            phases: [
                None,
                None,
                micros(1000),
                micros(2000),
                None,
                None,
                None,
                None,
                None
            ],
            gil_wait: micros(2500),
            ..Times::default()
        }));
        assert!(delayed(Times {
            total,
            phases: [None, None, None, None, None, micros(1000), None, None, None],
            loop_held: micros(5500),
            ..Times::default()
        }));

        // The collector's time is in part the request's own work, and
        // is not a wait.

        assert!(!delayed(Times {
            total,
            phases: [None, None, None, None, None, micros(1000), None, None, None],
            loop_held: micros(3000),
            gc_pause: micros(2500),
            ..Times::default()
        }));
    }

    #[test]
    fn a_request_without_phases_is_drawn_from_its_queue_and_application_time() {
        let made = bar(&Times {
            total: Duration::from_millis(4),
            queue: Duration::from_millis(1),
            application: Duration::from_millis(3),
            ..Times::default()
        });

        let phases: Vec<_> = made.spans.iter().map(|span| span.phase).collect();
        assert_eq!(phases, ["queue", "handler"]);
        assert_eq!(made.spans[1].width, "75.0");
    }
}
