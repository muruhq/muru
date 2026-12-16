//! What a listener does when accepting a connection fails (design
//! specification section 4.18, issue 1356). A failure is the one
//! connection's, which the client gave up before it was accepted, or the
//! process's or the system's, which is out of descriptors or memory, or
//! the listener's own. Only the last ends an accept loop: after either of
//! the others the loop goes on, so the connections already open are
//! served, pausing after a shortage so that it does not spin while the
//! connection it could not take waits in the backlog.

use std::time::{Duration, Instant};

/// How long an accept loop waits after a shortage before it accepts
/// again. The connection it could not take is still in the backlog, so
/// accepting at once would fail again until something is closed; this
/// long is short beside a client's own timeout, and bounds the failures
/// to ten a second.
pub const PAUSE: Duration = Duration::from_millis(100);

/// The least time between two reports of a listener's failures, the
/// failures between being counted in the next report.
pub const REPORT_EVERY: Duration = Duration::from_secs(10);

/// What a failed accept was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The one connection: it was reset or abandoned before it was
    /// accepted, or the network or a firewall refused it. The next
    /// accept is as good as any.
    Connection,
    /// The process or the system is out of something: descriptors,
    /// socket buffers or memory. Accepting works again once some is
    /// free.
    Resources,
    /// The listening socket itself, which no later accept will mend.
    Listener,
}

impl Failure {
    /// What the failure is called as a metric's label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Connection => "connection",
            Self::Resources => "resources",
            Self::Listener => "listener",
        }
    }
}

/// What a failed accept was about, from its error. The errors of a
/// connection are those accept(2) says to treat as a connection that
/// went away: its own, and those the network had pending for it.
pub fn classify(error: &std::io::Error) -> Failure {
    let Some(code) = error.raw_os_error() else {
        return Failure::Listener;
    };

    match code {
        libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM => Failure::Resources,

        libc::ECONNABORTED
        | libc::ECONNRESET
        | libc::EPROTO
        | libc::EPERM
        | libc::EINTR
        | libc::ETIMEDOUT
        | libc::ENETDOWN
        | libc::ENETUNREACH
        | libc::EHOSTDOWN
        | libc::EHOSTUNREACH
        | libc::ENOPROTOOPT
        | libc::EOPNOTSUPP => Failure::Connection,

        #[cfg(target_os = "linux")]
        libc::ENONET => Failure::Connection,

        _ => Failure::Listener,
    }
}

/// What an accept loop does after a failure it survives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retry {
    /// What the failure was about.
    pub failure: Failure,
    /// How long to wait before accepting again, none for a failure of
    /// the one connection.
    pub pause: Option<Duration>,
    /// What to log, when this failure is one to report: the error, and
    /// how many failures went unreported since the last report.
    pub report: Option<String>,
}

/// The failures of one accept loop, for reporting them no more often
/// than every [`REPORT_EVERY`].
#[derive(Debug, Default)]
pub struct Failures {
    reported: Option<Instant>,
    unreported: u64,
}

impl Failures {
    /// No failure yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Take note of a failed accept. `Some` is a failure the loop goes
    /// on after; `None` is one of the listener itself, which ends it.
    pub fn failed(&mut self, error: &std::io::Error) -> Option<Retry> {
        self.failed_at(error, Instant::now())
    }

    /// [`Failures::failed`] at a given time.
    pub fn failed_at(&mut self, error: &std::io::Error, now: Instant) -> Option<Retry> {
        let failure = classify(error);

        if failure == Failure::Listener {
            return None;
        }

        let due = self
            .reported
            .is_none_or(|reported| now.duration_since(reported) >= REPORT_EVERY);

        let report = if due {
            let unreported = std::mem::take(&mut self.unreported);
            self.reported = Some(now);

            Some(match (failure, unreported) {
                (Failure::Resources, 0) => format!("{error}; accepting goes on after a pause"),
                (_, 0) => error.to_string(),
                (_, 1) => format!("{error} (1 failure before it was not logged)"),
                (_, count) => format!("{error} ({count} failures before it were not logged)"),
            })
        } else {
            self.unreported += 1;
            None
        };

        Some(Retry {
            failure,
            pause: (failure == Failure::Resources).then_some(PAUSE),
            report,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(code: i32) -> std::io::Error {
        std::io::Error::from_raw_os_error(code)
    }

    #[test]
    fn a_shortage_pauses_and_a_lost_connection_does_not() {
        let mut failures = Failures::new();
        let now = Instant::now();

        for code in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
            let retry = failures.failed_at(&error(code), now).unwrap();
            assert_eq!(retry.failure, Failure::Resources, "{code}");
            assert_eq!(retry.pause, Some(PAUSE), "{code}");
        }

        for code in [libc::ECONNABORTED, libc::EPROTO, libc::EPERM] {
            let retry = failures.failed_at(&error(code), now).unwrap();
            assert_eq!(retry.failure, Failure::Connection, "{code}");
            assert_eq!(retry.pause, None, "{code}");
        }
    }

    #[test]
    fn a_failure_of_the_listener_ends_the_loop() {
        let mut failures = Failures::new();

        for code in [libc::EBADF, libc::EINVAL, libc::ENOTSOCK] {
            assert_eq!(failures.failed(&error(code)), None, "{code}");
        }

        let other = std::io::Error::other("not from the system");
        assert_eq!(failures.failed(&other), None);
    }

    #[test]
    fn failures_are_reported_once_in_a_while_with_the_count_between() {
        let mut failures = Failures::new();
        let start = Instant::now();

        let first = failures.failed_at(&error(libc::EMFILE), start).unwrap();
        let report = first.report.expect("the first failure is reported");
        assert!(report.contains("accepting goes on"), "{report}");

        // Those within the interval are counted and not reported.

        for millis in [100, 200, 9_900] {
            let at = start + Duration::from_millis(millis);
            let retry = failures.failed_at(&error(libc::EMFILE), at).unwrap();
            assert_eq!(retry.report, None, "{millis}");
            assert_eq!(retry.pause, Some(PAUSE));
        }

        let later = failures
            .failed_at(&error(libc::EMFILE), start + REPORT_EVERY)
            .unwrap();
        let report = later
            .report
            .expect("a failure after the interval is reported");
        assert!(
            report.contains("3 failures before it were not logged"),
            "{report}"
        );

        // The count starts again.

        let after = failures
            .failed_at(&error(libc::ECONNABORTED), start + REPORT_EVERY * 2)
            .unwrap();
        let report = after.report.unwrap();
        assert!(!report.contains("not logged"), "{report}");
    }
}
