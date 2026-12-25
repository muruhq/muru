//! The CPU clocks of the application threads (design specification
//! section 5.5, issue 1451): what a thread has used, read by the thread
//! itself or by another while it runs. Neither needs the interpreter, so
//! the CPU time of a request that holds the GIL is read like any other's.
//!
//! A clock counts the user and the system time of its one thread. What
//! the threads and processes an application starts use is on their own.

use std::sync::Mutex;

/// The CPU time the calling thread has used, in nanoseconds; none where
/// the system does not say.
pub fn this_thread() -> Option<u64> {
    read_clock(libc::CLOCK_THREAD_CPUTIME_ID)
}

fn read_clock(clock: libc::clockid_t) -> Option<u64> {
    let mut used = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };

    // SAFETY: the pointer is to a timespec that lives for the call, which
    // writes nothing else. A clock the system does not have is an error it
    // returns.

    let outcome = unsafe { libc::clock_gettime(clock, &raw mut used) };

    (outcome == 0).then(|| {
        (used.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(used.tv_nsec as u64)
    })
}

/// One thread's CPU clock, as another thread reads it. It names the
/// thread and does not keep it: reading it once the thread has ended may
/// read another's, so what holds one sees to it that the thread lives.
struct Clock {
    #[cfg(target_os = "macos")]
    port: libc::mach_port_t,
    #[cfg(not(target_os = "macos"))]
    id: libc::clockid_t,
}

#[cfg(target_os = "macos")]
impl Clock {
    /// The calling thread's.
    fn of_this_thread() -> Option<Self> {
        // SAFETY: both are asked about the calling thread, which exists.
        // The port is the thread's own and takes no reference to it.

        let port = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
        (port != 0).then_some(Self { port })
    }

    /// The CPU time its thread has used, in nanoseconds.
    fn read(&self) -> Option<u64> {
        let mut info = std::mem::MaybeUninit::<libc::thread_basic_info>::zeroed();
        let mut count = libc::THREAD_BASIC_INFO_COUNT;

        // SAFETY: `count` says how large `info` is, and the call writes no
        // more than that. A port that names no thread is an error it
        // returns. Zeroed, the structure of integers is valid whatever the
        // call writes of it.

        let (outcome, info) = unsafe {
            let outcome = libc::thread_info(
                self.port,
                libc::THREAD_BASIC_INFO as libc::thread_flavor_t,
                info.as_mut_ptr().cast(),
                &raw mut count,
            );
            (outcome, info.assume_init())
        };

        let nanos = |time: libc::time_value_t| {
            time.seconds as u64 * 1_000_000_000 + time.microseconds as u64 * 1_000
        };

        (outcome == libc::KERN_SUCCESS).then(|| nanos(info.user_time) + nanos(info.system_time))
    }
}

#[cfg(not(target_os = "macos"))]
impl Clock {
    /// The calling thread's.
    fn of_this_thread() -> Option<Self> {
        // The libc crate has no binding of it.

        unsafe extern "C" {
            fn pthread_getcpuclockid(
                thread: libc::pthread_t,
                clock: *mut libc::clockid_t,
            ) -> libc::c_int;
        }

        let mut id: libc::clockid_t = 0;

        // SAFETY: asked about the calling thread, which exists, with a
        // clock identifier this frame owns to write to.

        let outcome = unsafe { pthread_getcpuclockid(libc::pthread_self(), &raw mut id) };
        (outcome == 0).then_some(Self { id })
    }

    /// The CPU time its thread has used, in nanoseconds.
    fn read(&self) -> Option<u64> {
        read_clock(self.id)
    }
}

/// An application thread's CPU clock, for as long as the thread lives.
/// The lock is held while the clock is read, and the thread takes it
/// before it ends, so the thread read is always the one meant.
pub struct ThreadClock(Mutex<Option<Clock>>);

impl ThreadClock {
    /// The calling thread's, which calls `ended` before it ends.
    pub fn of_this_thread() -> Self {
        Self(Mutex::new(Clock::of_this_thread()))
    }

    /// The CPU time the thread has used, in nanoseconds, read from any
    /// thread; none once the thread has ended.
    pub fn read(&self) -> Option<u64> {
        self.0
            .lock()
            .expect("thread clock poisoned")
            .as_ref()
            .and_then(Clock::read)
    }

    /// The thread is about to end.
    pub fn ended(&self) {
        self.0.lock().expect("thread clock poisoned").take();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use super::*;

    fn spin(until: Duration) {
        let started = this_thread().expect("a clock");

        while Duration::from_nanos(this_thread().expect("a clock") - started) < until {
            std::hint::black_box(());
        }
    }

    #[test]
    fn a_thread_is_read_from_outside_while_it_runs_and_not_once_it_has_ended() {
        let (clocks, given) = mpsc::channel();
        let (go, told) = mpsc::channel::<()>();

        let thread = std::thread::spawn(move || {
            let clock = Arc::new(ThreadClock::of_this_thread());
            clocks.send(Arc::clone(&clock)).expect("a reader");
            spin(Duration::from_millis(30));
            told.recv().expect("a word");
            clock.ended();
        });

        let clock = given.recv().expect("a clock");
        let deadline = Instant::now() + Duration::from_secs(20);

        while clock.read().expect("a live thread") < 25_000_000 {
            assert!(Instant::now() < deadline, "the thread's time does not grow");
            std::thread::sleep(Duration::from_millis(5));
        }

        // One that waits uses none, whatever this thread does.

        std::thread::sleep(Duration::from_millis(100));
        let waiting = clock.read().expect("a live thread");
        spin(Duration::from_millis(50));
        let after = clock.read().expect("a live thread");
        assert!(after - waiting < 20_000_000, "{waiting} then {after}");

        go.send(()).expect("the thread");
        thread.join().expect("the thread");
        assert_eq!(clock.read(), None);
    }

    /// The two ways of reading a thread agree, so that what one began the
    /// other may end.
    #[test]
    fn a_thread_reads_of_itself_what_another_reads_of_it() {
        let clock = ThreadClock::of_this_thread();
        spin(Duration::from_millis(20));
        let own = this_thread().expect("a clock");
        let outside = clock.read().expect("a live thread");
        assert!(own.abs_diff(outside) < 10_000_000, "{own} and {outside}");
    }
}
