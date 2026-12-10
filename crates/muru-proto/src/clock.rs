//! The clock the edge and a worker both read (design specification
//! section 5.3), so that one can say how long a frame took to reach the
//! other. `std::time::Instant` cannot be sent between processes, and the
//! wall clock steps; `CLOCK_MONOTONIC` is the same for every process of a
//! machine and never goes back.

use std::time::Duration;

/// The longest difference between two readings that is taken as a time a
/// frame spent crossing the link. Anything longer says the two readings
/// were not of the same clock, as when a worker runs in a time namespace
/// of its own.
pub const LONGEST_CROSSING: Duration = Duration::from_secs(60);

/// The monotonic clock, in nanoseconds since its arbitrary start. Never
/// 0, which the protocol keeps for no reading.
pub fn monotonic_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };

    // SAFETY: the pointer is to a timespec that lives for the call, which
    // writes nothing else.

    let outcome = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };

    if outcome != 0 {
        return 1;
    }

    let nanos = (now.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(now.tv_nsec as u64);
    nanos.max(1)
}

/// The time from the reading `sent`, taken by the other side of the link,
/// to the reading `received`, taken by this one. None when either is
/// absent, when `received` is the earlier, or when they are further apart
/// than a crossing can be: the readings were then not of one clock, and
/// the difference says nothing.
pub fn crossing(sent: u64, received: u64) -> Option<Duration> {
    if sent == 0 || received == 0 {
        return None;
    }

    let nanos = received.checked_sub(sent)?;
    let crossing = Duration::from_nanos(nanos);
    (crossing <= LONGEST_CROSSING).then_some(crossing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_does_not_go_back() {
        let first = monotonic_ns();
        let second = monotonic_ns();

        assert!(first > 0);
        assert!(second >= first);
    }

    #[test]
    fn a_crossing_is_the_difference_of_two_readings_of_one_clock() {
        assert_eq!(crossing(1_000, 26_000), Some(Duration::from_micros(25)));
        assert_eq!(crossing(5, 5), Some(Duration::ZERO));
    }

    #[test]
    fn a_negative_or_absurd_difference_is_dropped() {
        // The receiver's clock reads earlier than the sender's: they are
        // not the same clock.

        assert_eq!(crossing(26_000, 1_000), None);

        // Neither side gave a reading.

        assert_eq!(crossing(0, 1_000), None);
        assert_eq!(crossing(1_000, 0), None);

        // Further apart than any crossing.

        let far = LONGEST_CROSSING.as_nanos() as u64 + 2_000;
        assert_eq!(crossing(1_000, far), None);
    }
}
