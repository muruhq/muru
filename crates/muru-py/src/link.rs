//! The worker side of the edge-to-worker link: one request per connection,
//! connections kept open (design specification section 5).
//!
//! Each connection is served by one task. It reads a REQUEST frame, runs the
//! request on an application thread (WSGI) or as a task on the event loop
//! (ASGI), forwards BODY frames to `wsgi.input` or the application's
//! `receive()` until the request body ends or the edge sends ABORT, and
//! writes the response as RESPONSE, BODY and END frames, coalescing small
//! chunks as section 5.4 describes. A CONTINUE frame goes out when the
//! application first reads a body the client is holding back (section
//! 5.5). When both directions have ended the connection is idle again and
//! the next REQUEST may follow. The edge closing the connection cancels
//! the request.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsFd as _, AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::{BufMut, Bytes, BytesMut};
use muru_proto::frame::{self, flag, kind};
use muru_proto::worker::v1 as pb;
use prost::Message;
use pyo3::prelude::*;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::sync::mpsc;

use muru_proto::buffers;
use muru_proto::reader::LinkReader;
use muru_proto::socket::{self, LinkWriter};

use crate::asgi;
use crate::handoff;
use crate::outgoing;
use crate::pool::Shared;
use crate::record;
use crate::wsgi::{self, Outgoing};

/// Errors from the link server.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The largest WebSocket message the worker declares it takes (section
/// 5.6): any the edge lets through, since the limit is the edge's to
/// enforce for each path (section 4.18), closing a socket with 1009 for
/// more, and a message larger than a frame crosses the link in pieces.
const MAX_MESSAGE_SIZE: u32 = u32::MAX;

/// Flush settings from section 5.4, fixed for the spike.
const COALESCE_MIN_BYTES: usize = 16 * 1024;
const COALESCE_MAX_DELAY: Duration = Duration::from_millis(10);

/// Payloads up to this size are copied into one buffer with their header.
const SMALL_PAYLOAD: usize = 16 * 1024;

type Reader = LinkReader;
type Writer = LinkWriter;

/// Python callables run at points in the worker's life (section 6.3).
pub struct Lifecycle {
    /// Runs when the stop signal arrives, before requests in flight finish.
    pub on_drain: Option<Py<PyAny>>,
    /// Runs after the application threads have stopped.
    pub on_exit: Option<Py<PyAny>>,
    /// Runs on SIGUSR1.
    pub on_reopen_logs: Option<Py<PyAny>>,
    /// A descriptor whose end of file means the host is gone.
    pub lifeline: Option<i32>,
    /// A descriptor the worker writes a status line to every second
    /// (section 7.6): the host reads it for timeouts and recycling.
    pub report: Option<i32>,
    /// Runs on SIGUSR2: the host asks for memory to be given back
    /// (section 7.7).
    pub on_reclaim: Option<Py<PyAny>>,
    /// How often the report carries the worker's memory.
    pub memory_interval: Duration,
    /// The worker's end of the control connection to the host (section
    /// 11.7): a stream socket carrying one JSON request per line.
    pub control: Option<i32>,
    /// Answers a control request: called with the request line and the
    /// requests in flight, returns the response line.
    pub on_control: Option<Py<PyAny>>,
    /// How long open WebSockets keep running once the worker is told to
    /// stop, before they are closed with 1001.
    pub websocket_drain: Duration,
    /// How long the requests then get to finish, the host's shutdown
    /// timeout, before the worker stops waiting for them.
    pub drain: Duration,
    /// How long the worker keeps for its shutdown work once it stops
    /// waiting for requests, before the host kills it.
    pub exit_grace: Duration,
}

/// What a signal asks of the worker.
enum Asked {
    Stop,
    ReopenLogs,
    Reclaim,
}

/// How often the worker reports to the host.
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

impl Lifecycle {
    /// Call `on_exit` with the seconds left before the host kills the
    /// worker, reporting any exception.
    fn call_exit(hook: Option<&Py<PyAny>>, left: Duration) {
        if let Some(hook) = hook {
            Python::attach(|py| {
                if let Err(error) = hook.call1(py, (left.as_secs_f64(),)) {
                    wsgi::report(py, &error, "the on_exit hook failed");
                }
            });
        }
    }

    /// Call the hook `name` with the interpreter attached, reporting any
    /// exception.
    fn call(hook: Option<&Py<PyAny>>, name: &str) {
        if let Some(hook) = hook {
            Python::attach(|py| {
                if let Err(error) = hook.call0(py) {
                    wsgi::report(py, &error, &format!("the {name} hook failed"));
                }
            });
        }
    }
}

/// Bind the socket and serve link connections until SIGTERM or SIGINT, then
/// let the application threads finish their work.
pub fn serve(socket_path: &str, shared: Arc<Shared>, lifecycle: Lifecycle) -> Result<(), BoxError> {
    // One thread does the link's work: with two, each request has them wake
    // each other to share out what one can do (issue 1486). Nothing on it may
    // wait for the GIL, which would stop the whole link (issue 1488): what
    // the event loop has to be told goes through `wakes`, and what needs the
    // interpreter runs on a blocking thread.

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("muru-link")
        .enable_all()
        .build()?;

    let accepting = Arc::clone(&shared);
    let reopen_logs = lifecycle.on_reopen_logs.as_ref();
    let reclaim = lifecycle.on_reclaim.as_ref();
    let lifeline = lifecycle.lifeline;
    let report = lifecycle.report;
    let memory_interval = lifecycle.memory_interval;

    // Section 11.7: the control thread answers the host's questions,
    // attaching to the interpreter only to do so.

    if let (Some(fd), Some(handler)) = (lifecycle.control, lifecycle.on_control.as_ref()) {
        let handler = Python::attach(|py| handler.clone_ref(py));
        let control_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("muru-control".to_owned())
            .spawn(move || control_thread(fd, handler, control_shared))?;
    }

    let watchdog_stop = Arc::new(AtomicBool::new(false));
    let stop_watchdog = Arc::clone(&watchdog_stop);

    let served: Result<(), BoxError> = runtime.block_on(async move {
        let _ = std::fs::remove_file(socket_path);
        let listener = UnixListener::bind(socket_path)?;

        // Every link connection accepted takes the listener's send buffer
        // (section 5.1), so a large response is not carried in steps of
        // the system's default.

        if let Err(error) = buffers::set_send_buffer(&listener) {
            eprintln!("muru: the worker link kept the system's send buffer: {error}");
        }

        // The socket's directory carries the edge's group (section 10.9),
        // and the socket opens to that group whatever the umask left.

        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o660))?;
        let mut signals = Signals::new()?;

        // Issue 673: what arrived while the worker was starting is acted
        // on now that the server's own handling is there.

        crate::startup_signals::replay();
        let mut lifeline = Lifeline::new(lifeline)?;

        // The first report says the worker is listening; the rest keep
        // the host informed of what it is doing. On a thread of its own,
        // so the host's view (and its hard timeout, section 7.6) never
        // waits on the link's runtime.

        if let Some(fd) = report {
            let report_shared = Arc::clone(&accepting);
            let stop = Arc::clone(&watchdog_stop);
            std::thread::Builder::new()
                .name("muru-report".to_owned())
                .spawn(move || report_thread(fd, &report_shared, memory_interval, &stop))?;
        }

        // Section 7.6: the watchdog interrupts requests past the soft
        // timeout, on a thread of its own so that waiting to attach never
        // holds up the link.

        if let Some(timeout) = accepting.soft_timeout.as_ref().map(|timeout| timeout.after) {
            let watchdog_shared = Arc::clone(&accepting);
            let stop = Arc::clone(&watchdog_stop);
            std::thread::Builder::new()
                .name("muru-watchdog".to_owned())
                .spawn(move || watchdog_loop(&watchdog_shared, timeout, &stop, report))?;
        }

        // Section 7.6: the loop stall watchdog needs no interpreter, so it
        // notices a loop held by code that never lets go.

        if let Some(timeout) = accepting.loop_stall {
            let stop = Arc::clone(&watchdog_stop);
            std::thread::Builder::new()
                .name("muru-loop-watch".to_owned())
                .spawn(move || loop_watch(timeout, &stop, report))?;
        }

        // Section 7.6: the interpreter's heartbeat. A thread attaches to
        // the interpreter every half second, which a thread holding the
        // GIL in a call that never returns stops, and a watchdog that
        // needs no interpreter notices when it has not for the GIL stall
        // timeout.

        if let Some(timeout) = accepting.gil_stall {
            GIL_BEAT_MS.store(clock_ms().max(1), Ordering::Relaxed);
            let stop = Arc::clone(&watchdog_stop);
            std::thread::Builder::new()
                .name("muru-gil-beat".to_owned())
                .spawn(move || gil_beat(&stop))?;
            let stop = Arc::clone(&watchdog_stop);
            std::thread::Builder::new()
                .name("muru-gil-watch".to_owned())
                .spawn(move || gil_watch(timeout, &stop, report))?;
        }

        // Section 5.5: the edge is told how far a request that has had no
        // response head for a while has got, without the interpreter.

        tokio::spawn(Arc::clone(&accepting).tell_progress());

        // Issue 1356: a failed accept is not the end of the worker. One
        // of the listening socket itself still is.

        let mut failures = muru_common::accept::Failures::new();

        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(serve_connection(stream, Arc::clone(&accepting)));
                    }
                    Err(error) => {
                        let Some(retry) = failures.failed(&error) else {
                            return Err(error.into());
                        };

                        if let Some(report) = retry.report {
                            eprintln!(
                                "muru: a connection from the edge could not be accepted: {report}"
                            );
                        }

                        if let Some(pause) = retry.pause {
                            tokio::time::sleep(pause).await;
                        }
                    }
                },
                asked = signals.next() => match asked {
                    Asked::Stop => break,
                    Asked::ReopenLogs => Lifecycle::call(reopen_logs, "on_reopen_logs"),
                    Asked::Reclaim => Lifecycle::call(reclaim, "on_reclaim"),
                },
                () = lifeline.gone() => {
                    eprintln!("muru: the host is gone, stopping");
                    break;
                }
            }
        }

        Ok(())
    });

    // Section 7.6: the host kills the worker its stop budget after telling
    // it to stop, so everything here is measured from that moment. The
    // requests get no longer than the WebSockets' grace and the shutdown
    // timeout, whatever on_drain took, which leaves the exit grace for the
    // shutdown work below. In a shutdown with a budget of its own the host
    // may say sooner (`stop_within`), and the wait gives way to the exit
    // grace then too.

    // Section 5.3 (issue 986): no link connection takes a request from
    // here, and each tells the edge so and closes once the request it
    // has, if any, has ended.

    shared.stop_link();

    let told = Instant::now();
    let budget_end = told + lifecycle.websocket_drain + lifecycle.drain + lifecycle.exit_grace;
    let exit_grace = lifecycle.exit_grace;
    let kill_at = move || match STOP_BY_MS.load(Ordering::Relaxed) {
        0 => budget_end,
        by => budget_end.min(Instant::now() + Duration::from_millis(by.saturating_sub(clock_ms()))),
    };
    let requests_end = move || {
        kill_at()
            .checked_sub(exit_grace)
            .unwrap_or_else(Instant::now)
    };
    Lifecycle::call(lifecycle.on_drain.as_ref(), "on_drain");

    // Requests already running finish on their threads, or on the event
    // loop, while the runtime still carries their responses. No new one
    // starts on a thread from here.

    shared.close_pools();

    // A connection that had a request's first bytes when the worker was
    // told to stop is waited for as a request in flight is, the request
    // not being counted as one until its head is read.

    let wait = |deadline: Instant| {
        while (shared.in_flight() > 0 || shared.link_busy() > 0)
            && Instant::now() < deadline.min(requests_end())
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // Open WebSockets keep running for their grace, then are closed with
    // 1001 (section 5.6), and what is left gets the shutdown timeout. A
    // thread still running a request at the end is left behind: it ends
    // with the process.

    if shared.asgi.is_some() {
        wait(told + lifecycle.websocket_drain);
        shared.close_websockets();
    }

    wait(budget_end);
    shared.join_pools(requests_end());
    stop_watchdog.store(true, Ordering::Relaxed);
    Lifecycle::call_exit(
        lifecycle.on_exit.as_ref(),
        kill_at().saturating_duration_since(Instant::now()),
    );

    // The connections have said they are stopping by now, each a small
    // frame written as the stop was seen; the runtime carries them, so
    // it is kept for a moment while any is still open.

    let said_by = kill_at().min(Instant::now() + LINK_CLOSE_WAIT);

    while shared.link_open() > 0 && Instant::now() < said_by {
        std::thread::sleep(Duration::from_millis(1));
    }

    drop(runtime);
    served
}

/// How long a stopping worker waits, at the end, for its link
/// connections to have told the edge and closed.
const LINK_CLOSE_WAIT: Duration = Duration::from_millis(500);

/// How often the watchdog looks for requests past the soft timeout.
const WATCHDOG_INTERVAL: Duration = Duration::from_millis(100);

/// Interrupt requests past the soft timeout until told to stop (section
/// 7.6), logging each one with where it was and telling the host, which
/// makes it an event (section 11.7).
fn watchdog_loop(shared: &Arc<Shared>, timeout: Duration, stop: &AtomicBool, report: Option<i32>) {
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(WATCHDOG_INTERVAL);

        if stop.load(Ordering::Relaxed) {
            break;
        }

        let interrupted = Python::attach(|py| shared.interrupt_overdue(py));

        for request in interrupted {
            let message = request.message(timeout);

            // Section 11.7: the host logs the event, so the worker says
            // it only when there is no host to tell.

            match report {
                Some(fd) => report_event(
                    fd,
                    "request.soft_timeout",
                    "warning",
                    &message,
                    Some(&request.request_id),
                ),
                None => eprintln!("muru: {message}, interrupting it"),
            }
        }
    }
}

/// When the host wants this worker gone (`stop_within`), in milliseconds
/// of `clock_ms`, or 0 when it has not said.
static STOP_BY_MS: AtomicU64 = AtomicU64::new(0);

/// When the event loop last beat, in milliseconds since the first look
/// at the clock, or 0 before it first did.
static LOOP_BEAT_MS: AtomicU64 = AtomicU64::new(0);

/// How often the loop stall watchdog looks at the heartbeat.
const LOOP_WATCH_INTERVAL: Duration = Duration::from_millis(250);

fn clock_ms() -> u64 {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    let started = STARTED.get_or_init(Instant::now);
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// How often the event loop beats.
const LOOP_BEAT_INTERVAL: Duration = Duration::from_millis(500);

/// The last stretches the event loop was held, for a request's record
/// (section 11.7), each as when it ended and how long it was: a late
/// beat says the loop was held from when the beat was due until it ran.
static HELD: Mutex<VecDeque<(Instant, Duration)>> = Mutex::new(VecDeque::new());

/// The most stretches kept.
const HELD_KEPT: usize = 128;

/// A stretch shorter than this is the timer's own lateness, not a hold.
const HELD_AT_LEAST: Duration = Duration::from_millis(1);

/// Record that the event loop has run (section 7.6), and how much later
/// than due it ran (section 7.3).
pub fn loop_beat() {
    crate::signals::LOOP_WAITING.has_a_loop();
    let now = clock_ms().max(1);
    let last = LOOP_BEAT_MS.swap(now, Ordering::Relaxed);

    if last == 0 {
        return;
    }

    let interval = Duration::from_millis(now.saturating_sub(last));
    let late = interval.saturating_sub(LOOP_BEAT_INTERVAL);
    crate::signals::LOOP_LAG.record(late);

    if late >= HELD_AT_LEAST && crate::record::asked() {
        let mut held = HELD.lock().expect("loop stretches poisoned");
        held.push_back((Instant::now(), late));

        if held.len() > HELD_KEPT {
            held.pop_front();
        }
    }
}

/// The stretches between `since` and `until` in which the event loop was
/// held, each as when it began after `since` and how long it lasted
/// within the two, counting one still under way, in order: the longest
/// `most` of them (issue 737). None in a worker with no loop, or when the
/// loop was never held.
pub(crate) fn loop_held(since: Instant, until: Instant, most: usize) -> Vec<(Duration, Duration)> {
    let last = LOOP_BEAT_MS.load(Ordering::Relaxed);

    if last == 0 {
        return Vec::new();
    }

    let late =
        Duration::from_millis(clock_ms().saturating_sub(last)).saturating_sub(LOOP_BEAT_INTERVAL);
    let running = (late >= HELD_AT_LEAST).then(|| (Instant::now(), late));
    let held = HELD.lock().expect("loop stretches poisoned");
    overlaps_held(held.iter().copied().chain(running), since, until, most)
}

/// The overlaps of the stretches, each as when it ended and how long it
/// was, with the time from `since` to `until`: when each began after
/// `since` and its length, the longest `most` of them, in order.
fn overlaps_held(
    stretches: impl Iterator<Item = (Instant, Duration)>,
    since: Instant,
    until: Instant,
    most: usize,
) -> Vec<(Duration, Duration)> {
    let mut overlaps: Vec<(Duration, Duration)> = stretches
        .filter_map(|(ended, length)| {
            let from = ended.checked_sub(length).unwrap_or(ended).max(since);
            let overlap = ended.min(until).checked_duration_since(from)?;
            (overlap >= HELD_AT_LEAST).then(|| (from.duration_since(since), overlap))
        })
        .collect();

    // The longest are kept past the cap, then put back in order.

    overlaps.sort_by_key(|(_, overlap)| std::cmp::Reverse(*overlap));
    overlaps.truncate(most);
    overlaps.sort_by_key(|(from, _)| *from);
    overlaps
}

/// Tell the host, once a stall, when the event loop has gone longer than
/// `timeout` without beating, so that it replaces the worker as for the
/// hard timeout (section 7.6).
fn loop_watch(timeout: Duration, stop: &AtomicBool, report: Option<i32>) {
    let mut reported = false;

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(LOOP_WATCH_INTERVAL);
        let beat = LOOP_BEAT_MS.load(Ordering::Relaxed);

        if beat == 0 {
            continue;
        }

        let silent = Duration::from_millis(clock_ms().saturating_sub(beat));

        if silent <= timeout {
            reported = false;
            continue;
        }

        if reported {
            continue;
        }

        reported = true;
        let message = format!(
            "the event loop has not run for {:.1} s, past the loop stall timeout of {}",
            silent.as_secs_f64(),
            wsgi::describe_seconds(timeout)
        );

        match report {
            Some(fd) => report_event(fd, "worker.loop_stalled", "error", &message, None),
            None => eprintln!("muru: {message}"),
        }
    }
}

/// When a thread last attached to the interpreter (section 7.6), in
/// milliseconds of `clock_ms`, or 0 before the heartbeat started.
static GIL_BEAT_MS: AtomicU64 = AtomicU64::new(0);

/// How often the heartbeat thread attaches to the interpreter.
const GIL_BEAT_INTERVAL: Duration = Duration::from_millis(500);

/// Attach to the interpreter every half second and record the time
/// (section 7.6). A thread that holds the GIL without returning to the
/// interpreter, in a C call or a deadlock, keeps this thread from
/// attaching, and the record goes stale for the watchdog to see. On a
/// free-threaded build attaching never waits for other threads, so the
/// record stays fresh there.
fn gil_beat(stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(GIL_BEAT_INTERVAL);

        if stop.load(Ordering::Relaxed) {
            break;
        }

        Python::attach(|_py| GIL_BEAT_MS.store(clock_ms().max(1), Ordering::Relaxed));
    }
}

/// Tell the host, once a stall, when no thread has attached to the
/// interpreter for longer than `timeout`, so that it replaces the worker
/// as for the hard timeout (section 7.6).
fn gil_watch(timeout: Duration, stop: &AtomicBool, report: Option<i32>) {
    let mut reported = false;

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(LOOP_WATCH_INTERVAL);
        let beat = GIL_BEAT_MS.load(Ordering::Relaxed);

        if beat == 0 {
            continue;
        }

        let silent = Duration::from_millis(clock_ms().saturating_sub(beat));

        if silent <= timeout {
            reported = false;
            continue;
        }

        if reported {
            continue;
        }

        reported = true;
        let message = format!(
            "no thread has run Python for {:.1} s, past the GIL stall timeout of {}",
            silent.as_secs_f64(),
            wsgi::describe_seconds(timeout)
        );

        match report {
            Some(fd) => report_event(fd, "worker.gil_stalled", "error", &message, None),
            None => eprintln!("muru: {message}"),
        }
    }
}

/// Write an event for the host to raise on the report descriptor, as one
/// line beside the status lines, with the request it is about, if any.
fn report_event(fd: i32, kind: &str, level: &str, message: &str, request_id: Option<&str>) {
    let request = request_id
        .map(|id| format!(",\"request_id\":{}", serde_json_string(id)))
        .unwrap_or_default();
    let line = format!(
        "{{\"event\":{},\"level\":{},\"message\":{}{request}}}\n",
        serde_json_string(kind),
        serde_json_string(level),
        serde_json_string(message)
    );

    // SAFETY: write from a buffer this frame owns, on the descriptor the
    // host handed over for reports; a line under PIPE_BUF is written
    // whole or not at all, and a failed write loses only this event.

    unsafe {
        libc::write(fd, line.as_ptr().cast(), line.len());
    }
}

/// The read end of the host's pipe: readable only at end of file, when
/// the host and its write end are gone (section 2.4).
struct Lifeline {
    fd: Option<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>>,
}

impl Lifeline {
    fn new(fd: Option<i32>) -> io::Result<Self> {
        let Some(raw) = fd else {
            return Ok(Self { fd: None });
        };

        // SAFETY: the descriptor was inherited from the host for this
        // purpose and nothing else in the worker holds it, so owning and
        // closing it here is sound.

        let owned = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(raw) };

        // SAFETY: fcntl on a descriptor this process owns, setting a flag.

        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFL);

            if flags >= 0 {
                libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }

        // SAFETY: the descriptor is valid and owned by `owned`, which is
        // neither closed nor replaced while the AsyncFd holds it.

        let fd = unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(owned, tokio::io::Interest::READABLE)?
        };

        Ok(Self { fd: Some(fd) })
    }

    /// Resolve when the host is gone; never, without a lifeline.
    async fn gone(&mut self) {
        let Some(fd) = &self.fd else {
            return std::future::pending().await;
        };

        loop {
            let Ok(mut guard) = fd.readable().await else {
                return;
            };
            let mut buffer = [0u8; 8];

            // SAFETY: read into a buffer this stack frame owns, on a
            // descriptor this struct owns.

            let read = unsafe {
                libc::read(
                    std::os::fd::AsRawFd::as_raw_fd(fd.get_ref()),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };

            if read == 0 {
                return;
            }

            if read < 0 && std::io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }

            if read < 0 {
                return;
            }
        }
    }
}

/// What the control connection is written through: an answer goes out
/// whole, whichever thread has it.
type ControlWriter = Mutex<std::os::unix::net::UnixStream>;

/// Write one answer line, reporting whether the connection still takes them.
fn write_answer(writer: &ControlWriter, text: &str) -> bool {
    use std::io::Write as _;

    let mut line = String::with_capacity(text.len() + 1);
    line.push_str(text);
    line.push('\n');

    writer
        .lock()
        .expect("control writer poisoned")
        .write_all(line.as_bytes())
        .is_ok()
}

/// Answer one request line through the Python handler, attaching to the
/// interpreter for it. An error says which request it answers, since the
/// host matches answers to requests by id and these need not come in the
/// order the requests did.
fn python_answer(line: &str, handler: &Py<PyAny>, shared: &Shared) -> String {
    let answer = Python::attach(|py| {
        let active = shared.active_requests(py)?;
        let names = crate::pool::thread_names(py)?;
        let reply = handler.call1(py, (line, active, names))?;
        reply.extract::<String>(py)
    });

    match answer {
        Ok(text) => text,
        Err(error) => match control_id(line) {
            Some(id) => format!(
                "{{\"id\":{id},\"ok\":false,\"error\":{}}}",
                serde_json_string(&error.to_string())
            ),
            None => format!(
                "{{\"ok\":false,\"error\":{}}}",
                serde_json_string(&error.to_string())
            ),
        },
    }
}

/// Answer control requests from the host, one JSON line each, until the
/// connection closes. What needs no interpreter is answered here, and
/// the rest handed to the Python handler with the requests in flight,
/// its answer written back as one line. An operation over a period runs
/// on a thread of its own, so this one is free for the requests a stuck
/// worker is asked (section 11.7); only one runs at a time per worker,
/// and a second is refused.
fn control_thread(fd: i32, handler: Py<PyAny>, shared: Arc<Shared>) {
    use std::io::BufRead as _;

    // SAFETY: the descriptor was inherited from the host for this
    // purpose and nothing else in the worker holds it.

    let socket =
        unsafe { <std::os::unix::net::UnixStream as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    crate::pool::name_this_thread("muru-control");
    let _ = socket.set_nonblocking(false);
    let Ok(writer) = socket.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(writer));
    let reader = std::io::BufReader::new(socket);
    let handler = Arc::new(handler);
    let period_running = Arc::new(AtomicBool::new(false));

    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };

        if line.trim().is_empty() {
            continue;
        }

        // Section 7.6: the host says how long this worker has in a shutdown
        // with a budget of its own. No answer goes back: the host has
        // moved on to stopping the worker.

        if let Some(ms) = stop_within_request(&line) {
            STOP_BY_MS.store((clock_ms() + ms).max(1), Ordering::Relaxed);
            continue;
        }

        // Section 11.7: the bookkeeping is answered here, without the
        // interpreter, so a worker whose threads hold it still says which
        // request each thread serves while its stacks are read from
        // outside.

        if let Some(id) = bookkeeping_request(&line) {
            if !write_answer(&writer, &bookkeeping_answer(id, &shared)) {
                break;
            }

            continue;
        }

        // And what each side holds, for `debug status`, which asks each
        // worker as of now rather than reading its last report.

        if let Some(id) = slots_request(&line) {
            let text = format!(
                "{{\"id\":{id},\"ok\":true,\"result\":{{{}}}}}",
                shared.sides().json_members()
            );

            if !write_answer(&writer, &text) {
                break;
            }

            continue;
        }

        // Section 7.6: so is giving up the requests of a condemned worker,
        // whose stuck code may hold the interpreter for good.

        if let Some((id, which, error, reason)) = abandon_request(&line) {
            let given_up: Vec<String> = shared
                .abandon(which, &error, &reason)
                .iter()
                .map(|request| serde_json_string(request))
                .collect();
            let text = format!(
                "{{\"id\":{id},\"ok\":true,\"result\":{{\"abandoned\":[{}]}}}}",
                given_up.join(",")
            );

            if !write_answer(&writer, &text) {
                break;
            }

            continue;
        }

        // An operation over a period goes to a thread of its own, one at a
        // time, so the requests above keep being answered through it.

        if period_operation(&line) {
            let running = Arc::clone(&period_running);

            if running
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                let text = format!(
                    "{{\"id\":{},\"ok\":false,\"error\":{}}}",
                    control_id(&line).unwrap_or(0),
                    serde_json_string(PERIOD_BUSY)
                );

                if !write_answer(&writer, &text) {
                    break;
                }

                continue;
            }

            let writer = Arc::clone(&writer);
            let handler = Arc::clone(&handler);
            let shared = Arc::clone(&shared);
            let started = std::thread::Builder::new()
                .name("muru-control-period".to_owned())
                .spawn(move || {
                    crate::pool::name_this_thread("muru-control-period");
                    let text = python_answer(&line, &handler, &shared);
                    running.store(false, Ordering::SeqCst);
                    write_answer(&writer, &text);
                });

            if let Err(error) = started {
                eprintln!("muru: could not start a debug operation: {error}");
                period_running.store(false, Ordering::SeqCst);
            }

            continue;
        }

        if !write_answer(&writer, &python_answer(&line, &handler, &shared)) {
            break;
        }
    }
}

/// The answer to an operation over a period while another is running.
const PERIOD_BUSY: &str =
    "another long debug operation is running in this worker; try again when it has finished";

/// Whether a request line asks for something that runs over a period,
/// as the host writes it: `profile`, `trace`, `exec`, whose code runs for
/// as long as it runs, or `memory` with `"trace": true` and no snapshot to
/// keep or compare.
fn period_operation(line: &str) -> bool {
    if ["profile", "trace", "exec"]
        .iter()
        .any(|op| line.contains(&format!("\"op\": \"{op}\"")))
    {
        return true;
    }

    line.contains("\"op\": \"memory\"")
        && line.contains("\"trace\": true")
        && control_string(line, "snapshot").is_none_or(|snapshot| snapshot.is_empty())
}

/// The milliseconds a request line says the worker has left, as the host
/// writes it: `{"op": "stop_within", "args": {"ms": N}}`.
fn stop_within_request(line: &str) -> Option<u64> {
    if !line.contains("\"op\": \"stop_within\"") {
        return None;
    }

    let rest = line.split_once("\"ms\": ")?.1;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// The id of a request line asking for the bookkeeping, as the host
/// writes it: `{"id": N, "op": "bookkeeping", ...}`.
fn bookkeeping_request(line: &str) -> Option<i64> {
    if !line.contains("\"op\": \"bookkeeping\"") {
        return None;
    }

    control_id(line)
}

/// The id of a request line asking what each side holds, as the host
/// writes it: `{"id": N, "op": "slots", ...}`.
fn slots_request(line: &str) -> Option<i64> {
    if !line.contains("\"op\": \"slots\"") {
        return None;
    }

    control_id(line)
}

/// A request line asking the worker to give up requests, as the host
/// writes it: `{"id": N, "op": "abandon", "args": {"which": "oldest" or
/// "all", "reason": R, "error": E}}`, where the reason is a word and the
/// error a sentence with no quotes or backslashes in it.
fn abandon_request(line: &str) -> Option<(i64, crate::pool::Abandon, String, String)> {
    if !line.contains("\"op\": \"abandon\"") {
        return None;
    }

    let which = if line.contains("\"which\": \"all\"") {
        crate::pool::Abandon::All
    } else {
        crate::pool::Abandon::Oldest
    };
    let error = control_string(line, "error").unwrap_or_default();
    let reason = control_string(line, "reason").unwrap_or_default();
    Some((control_id(line)?, which, error, reason))
}

/// The id of a control request line: the number after `"id": `.
fn control_id(line: &str) -> Option<i64> {
    let rest = line.split_once("\"id\": ")?.1;
    let end = rest
        .find(|c: char| c != '-' && !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// A string argument of a control request line, which the host writes
/// without quotes or backslashes in it.
fn control_string(line: &str, key: &str) -> Option<String> {
    let rest = line.split_once(&format!("\"{key}\": \""))?.1;
    Some(rest.split_once('"')?.0.to_owned())
}

/// The requests in flight, with the thread serving each, and the
/// runtime's thread names, as an answer line.
fn bookkeeping_answer(id: i64, shared: &Shared) -> String {
    let requests: Vec<String> = shared
        .active_summary()
        .into_iter()
        .map(|request| {
            format!(
                "{{\"request_id\":{},\"method\":{},\"path\":{},\"elapsed_ms\":{},\"thread\":{},\"native\":{},\"sync_threads\":[{}],\"sync_native\":[{}],\"thread_index\":{},\"timed_out\":{},\"exempt\":{},\"abandoned\":{},\"app_phase\":{},\"blocked_on\":{}}}",
                serde_json_string(&request.request_id),
                serde_json_string(&request.method),
                serde_json_string(&request.path),
                request.elapsed_ms,
                request
                    .thread
                    .map_or_else(|| "null".to_owned(), |thread| thread.to_string()),
                request
                    .native
                    .map_or_else(|| "null".to_owned(), |native| native.to_string()),
                identifiers(&request.sync),
                identifiers(&request.sync_native),
                request
                    .thread_index
                    .map_or_else(|| "null".to_owned(), |index| index.to_string()),
                request.timed_out,
                request.exempt,
                request.abandoned,
                request
                    .app_phase
                    .map_or_else(|| "null".to_owned(), serde_json_string),
                request
                    .blocked_on
                    .map_or_else(|| "null".to_owned(), serde_json_string),
            )
        })
        .collect();
    let names: Vec<String> = crate::pool::thread_name_list()
        .into_iter()
        .map(|(ident, name)| format!("\"{ident}\":{}", serde_json_string(&name)))
        .collect();

    format!(
        "{{\"id\":{id},\"ok\":true,\"result\":{{\"active\":[{}],\"names\":{{{}}}}}}}",
        requests.join(","),
        names.join(",")
    )
}

/// Thread identifiers as the members of a JSON array.
fn identifiers(threads: &[u64]) -> String {
    threads
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// A string as a JSON literal, escaped by hand so the runtime needs no
/// JSON dependency for one error message.
fn serde_json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');

    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }

    out.push('"');
    out
}

/// Write a status line to the report descriptor every second: requests
/// in flight, the age of the oldest, and requests served, and every
/// `memory_interval` the worker's memory too. A write that cannot
/// complete at once (the host is behind) is skipped.
fn report_thread(fd: i32, shared: &Shared, memory_interval: Duration, stop: &AtomicBool) {
    // SAFETY: fcntl on a descriptor inherited for this purpose, setting
    // a flag; the descriptor stays open for the life of the worker.

    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);

        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    let mut last_measured: Option<Instant> = None;

    loop {
        let mut line = format!(
            "{{\"in_flight\":{},\"oldest_ms\":{},\"requests\":{},\"modules\":{},\"modules_us\":{},\"load_us\":{}",
            shared.in_flight(),
            shared.oldest_ms(),
            shared.total(),
            record::modules_loaded(),
            record::modules_us(),
            record::load_us()
        );

        // Section 11.7: what each side holds, as of this report, for a
        // status the worker cannot answer live.

        let sides = shared.sides().json_members();

        if !sides.is_empty() {
            line.push(',');
            line.push_str(&sides);
        }

        if last_measured.is_none_or(|at| at.elapsed() >= memory_interval) {
            last_measured = Some(Instant::now());

            if let Some(memory) = crate::memory::measure() {
                line.push_str(&format!(
                    ",\"rss\":{},\"pss\":{},\"uss\":{}",
                    memory.rss, memory.pss, memory.uss
                ));
            }
        }

        // Issue 1303: what the worker says of its own contention is
        // counters it already holds, so it goes with every line and not
        // at the memory interval, which is for the costly measurement.

        line.push_str(&crate::signals::report_fields());
        line.push_str(&crate::pool::thread_report_fields());

        line.push_str("}\n");

        // SAFETY: write from a buffer this frame owns, on a descriptor
        // the host handed over for reports; a short or failed write is
        // ignored, since the next report replaces it.

        unsafe {
            libc::write(fd, line.as_ptr().cast(), line.len());
        }

        // Section 7.6: each request past its deadline, a line of its own
        // in every report while it lasts, so the host, which raises the
        // event once, misses none for a write skipped. The path is cut so
        // a line stays shorter than a pipe writes whole.

        for request in shared.past_deadline(PAST_DEADLINE_LIMIT) {
            let path: String = request.path.chars().take(200).collect();
            let line = format!(
                "{{\"past_deadline\":{{\"request_id\":{},\"method\":{},\"path\":{},\"age_ms\":{},\"responding\":{}}}}}\n",
                serde_json_string(&request.request_id),
                serde_json_string(&request.method),
                serde_json_string(&path),
                request.age_ms,
                request.responding
            );

            // SAFETY: as above; a line skipped is sent again with the
            // next report.

            unsafe {
                libc::write(fd, line.as_ptr().cast(), line.len());
            }
        }

        std::thread::sleep(REPORT_INTERVAL);

        if stop.load(Ordering::Relaxed) {
            break;
        }
    }
}

/// The most requests past their deadline one report names (section 7.6).
const PAST_DEADLINE_LIMIT: usize = 16;

/// The signals a worker acts on: SIGTERM and SIGINT stop it, SIGUSR1 asks
/// it to reopen its logs, SIGUSR2 to give memory back.
struct Signals {
    term: tokio::signal::unix::Signal,
    int: tokio::signal::unix::Signal,
    usr1: tokio::signal::unix::Signal,
    usr2: tokio::signal::unix::Signal,
}

impl Signals {
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};

        Ok(Self {
            term: signal(SignalKind::terminate())?,
            int: signal(SignalKind::interrupt())?,
            usr1: signal(SignalKind::user_defined1())?,
            usr2: signal(SignalKind::user_defined2())?,
        })
    }

    /// Wait for a signal and say what it asks.
    async fn next(&mut self) -> Asked {
        tokio::select! {
            _ = self.term.recv() => Asked::Stop,
            _ = self.int.recv() => Asked::Stop,
            _ = self.usr1.recv() => Asked::ReopenLogs,
            _ = self.usr2.recv() => Asked::Reclaim,
        }
    }
}

/// Whether the edge takes HOLD frames, as its HELLO said (section 5.5).
static EDGE_HOLDS: AtomicBool = AtomicBool::new(false);

async fn serve_connection(stream: tokio::net::UnixStream, shared: Arc<Shared>) {
    let (reader, mut writer) = match socket::split(stream) {
        Ok(halves) => halves,
        Err(error) => {
            eprintln!("muru: a connection from the edge could not be served: {error}");
            return;
        }
    };

    let mut reader = LinkReader::new(reader);

    // Whether the edge takes PROGRESS frames is kept for the connection:
    // while one edge takes the place of another both have requests here,
    // and the earlier may not know the frame (issue 1451).

    let progress = match frame::read(&mut reader).await {
        Ok(Some(hello)) if hello.kind == kind::HELLO => {
            let Ok(hello) = pb::Hello::decode(hello.payload) else {
                return;
            };

            if !same_major(&hello.protocol_version) {
                return;
            }

            // Section 5.5: an edge that takes HOLD frames says so, and
            // every connection is the one edge's.

            EDGE_HOLDS.store(hello.holds, Ordering::Relaxed);
            EDGE_TOTALS.store(hello.totals, Ordering::Relaxed);
            hello.progress
        }
        _ => return,
    };

    // Section 5.1: the edge acts on what HELLO declares. A worker declares
    // the threads of its shared pool when anything it serves runs on
    // them, and its loop's concurrency when it has a loop; the edge
    // holds a count for each and charges a request to the side its mount
    // runs on, which worker_type says for the default mount and
    // mount_pools for each named one.

    let default_is_asgi = shared
        .asgi
        .as_ref()
        .is_some_and(|asgi| asgi.runner.is_some());
    let hello = pb::Hello {
        holds: false,
        totals: false,
        progress: false,
        protocol_version: pb::PROTOCOL_VERSION.to_owned(),
        worker_type: if default_is_asgi { "asgi" } else { "wsgi" }.to_owned(),
        slots: if shared.uses_threads() {
            u32::try_from(shared.threads).unwrap_or(u32::MAX)
        } else {
            0
        },
        async_slots: shared
            .asgi
            .as_ref()
            .map(|asgi| u32::try_from(asgi.concurrency).unwrap_or(u32::MAX))
            .unwrap_or_default(),
        websockets: shared.asgi.is_some() && (default_is_asgi || shared.handoff),
        files: true,
        max_message_size: MAX_MESSAGE_SIZE,
        grpc_methods: shared.grpc_methods.clone(),
        mount_pools: shared.mount_pools(),
        websocket_mounts: shared.websocket_mounts(),
        worker: shared.worker,
        pid: std::process::id(),
        records: true,
    };

    if frame::write(&mut writer, kind::HELLO, 0, hello.encode_to_vec().into())
        .await
        .is_err()
    {
        return;
    }

    let mut early: Option<frame::Frame> = None;
    let _open = shared.link_opened();
    let mut stopped = shared.link_stopped();

    loop {
        // Section 5.3 (issue 986): a worker told to stop takes no more
        // requests. It says so on each connection before closing it, so
        // the edge knows that a request it has just written here, which
        // this side will never read, was not started. The stop comes
        // first: a request whose bytes are here already is not started
        // either.

        if early.is_none() {
            use tokio::io::AsyncBufReadExt;

            let arrived = tokio::select! {
                biased;
                _ = stopped.wait_for(|stopped| *stopped) => None,
                buffered = reader.fill_buf() => Some(buffered.is_ok_and(|buffered| !buffered.is_empty())),
            };

            match arrived {
                None => return say_stopping(&mut writer).await,
                Some(false) => return,
                Some(true) => {}
            }
        }

        // The request counts as the connection's from its first bytes,
        // and the stop is looked at again once it does, so the worker
        // either sees the connection busy and waits for it, or the
        // connection sees the stop.

        let _busy = shared.link_busied();

        if shared.link_stopping() {
            return say_stopping(&mut writer).await;
        }

        let request = match early.take() {
            Some(request) => request,
            None => match frame::read(&mut reader).await {
                Ok(Some(request)) if request.kind == kind::REQUEST => request,
                // An ABORT or CLOSE for a request that had already ended
                // when the edge sent it: nothing to do.
                Ok(Some(request)) if request.kind == kind::ABORT || request.kind == kind::CLOSE => {
                    continue;
                }
                _ => return,
            },
        };

        let request_end = request.is_end();

        // The head is in the one place for as long as the request lasts:
        // each step it is passed to would have room of its own for it in
        // this task (issue 1562).

        let Ok(head) = pb::RequestHead::decode(request.payload).map(Arc::new) else {
            return;
        };

        // Section 5.7: the request's stored uploads arrived with its first
        // bytes, one descriptor for each reference, in order.

        let mut uploads = Vec::with_capacity(head.uploads.len());

        for _ in 0..head.uploads.len() {
            match reader.get_mut().take_fd() {
                Some(fd) => uploads.push(fd),
                None => return,
            }
        }

        match handle_request(
            &mut reader,
            &mut writer,
            head,
            uploads,
            request_end,
            progress,
            &shared,
        )
        .await
        {
            Ok(next) => early = next,
            // A request no thread would take, the worker having closed
            // its pools to stop, was not started.
            Err(error) if not_started(&error) => return say_stopping(&mut writer).await,
            Err(_) => return,
        }
    }
}

/// Tell the edge the worker is stopping and takes no more requests on
/// the connection, which the caller then closes.
async fn say_stopping(writer: &mut Writer) {
    let _ = frame::write(writer, kind::STOPPING, 0, Bytes::new()).await;
}

/// Marks the error of a request that was refused before any of it ran.
#[derive(Debug)]
struct NotStarted;

impl std::fmt::Display for NotStarted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the worker is shutting down")
    }
}

impl std::error::Error for NotStarted {}

/// Whether an error says a request was refused before any of it ran.
fn not_started(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<NotStarted>())
}

/// What the request direction brought while the response was in progress.
enum Interrupt {
    /// The response completed; nothing more to watch for.
    Done,
    /// The edge has no more use for the request: the client has gone.
    Abort,
    /// The edge closed the connection.
    Closed,
    /// The next request, when the edge saw the response end before this
    /// side stopped watching.
    Request(frame::Frame),
}

/// After the request body has ended, keep watching the request direction
/// until the response completes, for an ABORT (the client went away) or
/// the edge closing the connection. Waiting on the buffer rather than a
/// frame keeps the wait cancel-safe: a frame is only read once its first
/// bytes are there, and then in full.
async fn watch_request(reader: &mut Reader, done: &tokio::sync::Notify) -> io::Result<Interrupt> {
    use tokio::io::AsyncBufReadExt;

    tokio::select! {
        biased;
        _ = done.notified() => Ok(Interrupt::Done),
        buffered = reader.fill_buf() => {
            if buffered?.is_empty() {
                return Ok(Interrupt::Closed);
            }

            match frame::read(reader).await? {
                None => Ok(Interrupt::Closed),
                Some(next) if next.kind == kind::ABORT => Ok(Interrupt::Abort),
                Some(next) if next.kind == kind::REQUEST => Ok(Interrupt::Request(next)),
                Some(next) => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected frame type {} after the request body", next.kind),
                )),
            }
        }
    }
}

fn same_major(version: &str) -> bool {
    version.split('.').next() == pb::PROTOCOL_VERSION.split('.').next()
}

/// The end of a request the edge gave up before the application had it.
pub(crate) fn given_up() -> Outgoing {
    Outgoing::Abort {
        error: "the request was given up before it started".to_owned(),
        reason: "client_gone".to_owned(),
        detail: String::new(),
    }
}

/// Serve one request. `uploads` are its stored files' descriptors, held
/// until the request ends (section 4.11).
async fn handle_request(
    reader: &mut Reader,
    writer: &mut Writer,
    head: Arc<pb::RequestHead>,
    uploads: Vec<OwnedFd>,
    request_end: bool,
    progress: bool,
    shared: &Arc<Shared>,
) -> io::Result<Option<frame::Frame>> {
    // Section 6.7: the head names the mount; an ASGI mount's request
    // goes to the loop, a WSGI mount's to the thread pool.

    // ADR 0033: a worker of a group that serves a subset of the mounts
    // says so, and the edge's reason names the fault, rather than
    // dropping the connection as a crash would.

    let Some(mount) = shared.mount(&head.mount) else {
        let end = pb::End {
            error: format!("this worker does not serve the mount {:?}", head.mount),
            reason: "mount_not_loaded".to_owned(),
            ..Default::default()
        };
        frame::write(writer, kind::END, 0, end.encode_to_vec().into()).await?;

        // Section 11.7: a record asked for is sent, saying what failed.

        if head.record {
            let record = pb::WorkerRecord {
                outcome: "failed".to_owned(),
                reason: end.reason,
                error: end.error,
                ..Default::default()
            };
            write_record(writer, &record).await?;
        }

        return Ok(None);
    };

    if let (Some(_), Some(runner)) = (&shared.asgi, mount.runner.clone()) {
        return handle_asgi_request(
            reader,
            writer,
            head,
            uploads,
            request_end,
            progress,
            shared,
            runner,
            &mount,
        )
        .await;
    }

    // Section 6.7: a mount with threads of its own runs on them, unless
    // the edge gave the request a shared thread the mount borrows.

    let pool: &crate::pool::Pool = match &mount.pool {
        Some(own) if !head.borrowed => own,
        _ => &shared.pool,
    };

    let app = mount.app;
    let cancelled = Arc::new(AtomicBool::new(false));
    let (body_tx, body_rx) = mpsc::channel::<Bytes>(8);
    let (out_tx, mut out_rx) = outgoing::channel();
    let done = tokio::sync::Notify::new();
    let (request_id, interrupt, timing) = shared.request_started(&head, progress);
    let body_interrupt = Arc::clone(&interrupt);
    shared.request_outgoing(request_id, out_tx.clone());
    let websocket = head.scope == pb::Scope::Websocket as i32;

    // Section 11.7: when the edge asked for a record, the request's log
    // records are kept from when its job runs until the record is sent.
    // The job holds the GIL; this task must not wait for it (issue 836).

    let trace = shared.request_trace(request_id);
    let edge_id = head.request_id.clone();
    let hint = shared.hint_context(&head);
    let job_trace = trace.clone();
    let job_edge_id = edge_id.clone();

    // Section 6.14: the request may be handed to the event loop, which
    // then finishes it; the slot is how this task learns of it.

    let slot = Arc::new(handoff::Slot::default());
    let offer = handoff::Handoff {
        enabled: mount.handoff && shared.asgi.is_some(),
        slot: Arc::clone(&slot),
        runtime: tokio::runtime::Handle::current(),
        cancelled: Arc::clone(&cancelled),
        state: None,
    };
    let worker_shared = Arc::clone(shared);
    let reads_cpu = timing.reads_cpu();
    let early = Arc::clone(&cancelled);
    let job = crate::pool::Job::serving(Arc::clone(shared), request_id, reads_cpu, move |py| {
        // Section 5.5: a request the edge gave up while it waited for this
        // thread is not started, since nobody wants its response.

        if early.load(Ordering::Relaxed) {
            drop(uploads);
            let _ = out_tx.tell(given_up());
            worker_shared.request_finished(request_id);
            return;
        }

        if let Some(trace) = &job_trace {
            record::start_logs(py, &job_edge_id, trace);
        }

        let fds: Vec<RawFd> = uploads.iter().map(AsRawFd::as_raw_fd).collect();
        let handed_off = wsgi::run(
            py,
            &worker_shared,
            request_id,
            &app,
            head,
            &fds,
            body_rx,
            out_tx,
            &offer,
            interrupt,
        );

        if handed_off {
            offer.slot.keep_uploads(uploads);
        } else {
            drop(uploads);
            worker_shared.request_finished(request_id);
        }
    });

    if !pool.spawn(job) {
        shared.request_finished(request_id);
        return Err(io::Error::other(NotStarted));
    }

    // A WebSocket upgrade reaches a WSGI mount only when it may be handed
    // off (section 6.14). Handed off, it runs as any other WebSocket;
    // otherwise the WSGI response is the answer to the upgrade.

    let mut first: Option<Outgoing> = None;

    if websocket {
        loop {
            match out_rx.recv().await {
                Some(Outgoing::Handoff { .. }) => {
                    let channel = slot.channel().expect("a handoff sets the channel first");
                    write_detach(writer, true).await?;
                    return Box::pin(handle_websocket(
                        reader,
                        writer,
                        Output::Open(None, out_rx),
                        shared,
                        channel,
                        &done,
                        request_id,
                    ))
                    .await;
                }

                // A breakpoint before the handoff or the response: the
                // edge is told, and the wait for either goes on.
                Some(Outgoing::Hold { held }) => write_hold(writer, held).await?,

                // The same goes for how far the request has got.
                Some(Outgoing::Progress(progress)) => {
                    write_progress(writer, Some(&timing), &progress).await?;
                }
                other => {
                    first = other;
                    break;
                }
            }
        }
    }

    let read_side = async {
        let mut body_tx = Some(body_tx);

        if !request_end {
            loop {
                let Some(next) = frame::read(reader).await? else {
                    cancelled.store(true, Ordering::Relaxed);
                    body_interrupt.cut_body();
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the edge closed the connection during the request body",
                    ));
                };
                let end = next.is_end();

                match next.kind {
                    kind::BODY => {
                        if let Some(tx) = &body_tx
                            && !next.payload.is_empty()
                            && tx.send(next.payload).await.is_err()
                        {
                            // The application stopped reading; discard the rest.

                            body_tx = None;
                        }

                        if end {
                            break;
                        }
                    }
                    kind::END => break,
                    kind::ABORT => {
                        // The edge has no more use for the request. Whatever
                        // the application has not read is gone, and its
                        // iteration stops; the connection stays usable. A
                        // read of the body learns that it was cut short
                        // (issue 1234).

                        cancelled.store(true, Ordering::Relaxed);
                        body_interrupt.cut_body();

                        if let Some(channel) = slot.channel() {
                            channel.disconnect();
                        }

                        break;
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("unexpected frame type {other} in a request body"),
                        ));
                    }
                }
            }
        }

        drop(body_tx);

        // Section 5.5: a client that goes away while the response is in
        // progress is an ABORT, which stops the iteration, or disconnects
        // the application the request was handed to.

        loop {
            match watch_request(reader, &done).await? {
                Interrupt::Done => return Ok(None),
                Interrupt::Request(next) => return Ok(Some(next)),
                Interrupt::Abort => {
                    cancelled.store(true, Ordering::Relaxed);

                    if let Some(channel) = slot.channel() {
                        channel.disconnect();
                    }
                }
                Interrupt::Closed => {
                    cancelled.store(true, Ordering::Relaxed);

                    if let Some(channel) = slot.channel() {
                        channel.disconnect();
                    }

                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the edge closed the connection during the response",
                    ));
                }
            }
        }
    };
    let write_side = async {
        let result = write_response_after(
            first,
            out_rx,
            writer,
            trace.as_deref(),
            Some(&hint),
            Some(&timing),
        )
        .await;

        if let Some(channel) = slot.channel() {
            channel.complete();
        }

        done.notify_one();
        result
    };

    let (read_result, write_result) = tokio::join!(read_side, write_side);

    // Section 6.14: a request handed to the event loop is over when its
    // application's response is, and it is counted as finished here.

    if let Some(channel) = slot.channel() {
        channel.disconnect();
        shared.request_finished(request_id);
    }

    let early = read_result?;
    write_result?;

    // Section 11.7: the worker's part of the record follows the response.

    if let Some(trace) = trace {
        let logs = record::take_logs(edge_id, Arc::clone(&trace)).await;
        let record = trace.to_message(cancelled.load(Ordering::Relaxed), logs);
        write_record(writer, &record).await?;
    }

    Ok(early)
}

/// Send the worker's part of a request's record, on a RECORD frame after
/// the response (section 11.7).
async fn write_record(writer: &mut Writer, record: &pb::WorkerRecord) -> io::Result<()> {
    frame::write(writer, kind::RECORD, 0, record.encode_to_vec().into()).await
}

/// What came first for an ASGI request: its task started, or the loop or
/// the control thread sent something while the start still waited for
/// the GIL (issue 842).
enum Begun {
    /// The start finished, with the request's channel or why it failed.
    Started(Result<Result<Py<asgi::Channel>, String>, tokio::sync::oneshot::error::RecvError>),
    /// An item of output, or the output closing.
    Sent(Option<Outgoing>),
}

/// The response the write side of an ASGI request has to send.
enum Output {
    /// Still to write: an item already taken from the output, if one
    /// was, and the output.
    Open(Option<Outgoing>, outgoing::Receiver),
    /// The request was given up before its task started and its end is
    /// written, with this result.
    Ended(io::Result<()>),
}

impl Output {
    /// Write an HTTP response or a WebSocket's, unless it has ended.
    async fn write_response(
        self,
        writer: &mut Writer,
        trace: Option<&record::Trace>,
        hint: Option<&crate::pool::HintContext>,
        timing: Option<&crate::timing::Timing>,
    ) -> io::Result<()> {
        match self {
            Self::Open(first, rx) => {
                write_response_after(first, rx, writer, trace, hint, timing).await
            }
            Self::Ended(written) => written,
        }
    }

    /// Write a gRPC call's response, unless it has ended.
    async fn write_grpc_response(
        self,
        writer: &mut Writer,
        timing: &crate::timing::Timing,
    ) -> io::Result<()> {
        match self {
            Self::Open(first, rx) => write_grpc_response(first, rx, writer, timing).await,
            Self::Ended(written) => written,
        }
    }
}

/// Run one request as a task on the event loop: body frames become
/// `http.request` messages for the application's `receive()`, ABORT or the
/// end of the response becomes `http.disconnect`, and the output goes
/// through the same coalescing writer as a WSGI response.
#[allow(clippy::too_many_arguments)] // one call site; each argument is a distinct part of the request
async fn handle_asgi_request(
    reader: &mut Reader,
    writer: &mut Writer,
    head: Arc<pb::RequestHead>,
    uploads: Vec<OwnedFd>,
    request_end: bool,
    progress: bool,
    shared: &Arc<Shared>,
    runner: Arc<Py<PyAny>>,
    mount: &crate::pool::Mount,
) -> io::Result<Option<frame::Frame>> {
    let (out_tx, mut out_rx) = outgoing::channel();
    let done = tokio::sync::Notify::new();

    // The task starts on the loop now; the channel is how the two sides
    // of this function reach it. The uploads stay open until this
    // function returns, when the request has ended, which for a request
    // handed to WSGI is after its WSGI response.

    let (request_id, interrupt, timing) = shared.request_started(&head, progress);
    shared.request_outgoing(request_id, out_tx.clone());

    // Section 11.7: when the edge asked for a record, the request's log
    // records are kept from before the task starts until it is sent;
    // starting the task keeps them.

    let trace = shared.request_trace(request_id);

    if let Some(trace) = &trace {
        trace.on_loop();
    }

    let aborted = AtomicBool::new(false);
    let offer = asgi::Offer {
        enabled: mount.handoff,
        pool: mount.pool.clone(),
        interrupt,
    };

    // Issue 842: starting the task takes the GIL, which another thread
    // may hold for as long as the worker lives, so a thread of its own does
    // it while this task reads the request's output. The control thread
    // gives up a request that cannot finish through that output, and an
    // abort that comes before the task has started is written as the
    // request's end at once.

    let Some(asgi) = &shared.asgi else {
        shared.request_finished(request_id);
        return Err(io::Error::other("the worker has no event loop"));
    };
    let (reply, mut start) = tokio::sync::oneshot::channel();
    asgi.starts.put(asgi::Start {
        request: asgi::Request {
            shared: Arc::clone(shared),
            runner,
            head: Arc::clone(&head),
            uploads: uploads.iter().map(AsRawFd::as_raw_fd).collect(),
            tx: out_tx,
            id: request_id,
            offer,
            trace: trace.clone(),
            timing: Arc::clone(&timing),
            runtime: tokio::runtime::Handle::current(),
        },
        reply,
    });

    // How far the request has got is told meanwhile, since the wait for
    // the GIL is one of the things there is to tell of (issue 1451). An
    // edge that cannot be told has gone, which the read side finds.

    let begun = loop {
        let begun = tokio::select! {
            biased;
            started = &mut start => Begun::Started(started),
            item = out_rx.recv() => Begun::Sent(item),
        };

        match begun {
            Begun::Sent(Some(Outgoing::Progress(progress))) => {
                let _ = write_progress(writer, Some(&timing), &progress).await;
            }
            begun => break begun,
        }
    };

    // An abort first is the request's end whichever side sent it, as the
    // write sides would write it, and the start is waited for after. The
    // loop sends anything else only once the start has let go of the GIL,
    // so the start is about to finish and the item is kept for the write
    // side.

    let (started, output) = match begun {
        Begun::Started(started) => (started, Output::Open(None, out_rx)),
        Begun::Sent(Some(abort @ Outgoing::Abort { .. })) => {
            let written =
                write_response_after(Some(abort), out_rx, writer, trace.as_deref(), None, None)
                    .await;
            ((&mut start).await, Output::Ended(written))
        }
        Begun::Sent(item) => ((&mut start).await, Output::Open(item, out_rx)),
    };

    let channel = match started {
        Ok(Ok(channel)) => channel,
        Ok(Err(error)) => {
            shared.request_finished(request_id);
            return Err(io::Error::other(format!(
                "the worker is shutting down: {error}"
            )));
        }
        Err(error) => {
            shared.request_finished(request_id);
            return Err(io::Error::other(format!(
                "starting the request on the event loop failed: {error}"
            )));
        }
    };

    let channel = channel.get();

    // Each of these is a box of its own, since this task otherwise has room
    // for the larger of them whatever it serves (issue 1562).

    if head.scope == pb::Scope::Websocket as i32 {
        return Box::pin(handle_websocket(
            reader, writer, output, shared, channel, &done, request_id,
        ))
        .await;
    }

    if head.scope == pb::Scope::Grpc as i32 {
        return Box::pin(handle_grpc(
            reader, writer, output, shared, channel, &done, request_id, &head, &timing,
        ))
        .await;
    }

    let read_side = async {
        if request_end {
            channel.deliver(Bytes::new(), false).await;
        } else {
            loop {
                let Some(next) = frame::read(reader).await? else {
                    channel.disconnect();
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the edge closed the connection during the request body",
                    ));
                };
                let end = next.is_end();

                match next.kind {
                    kind::BODY => {
                        if !next.payload.is_empty() || end {
                            channel.deliver(next.payload, !end).await;
                        }

                        if end {
                            break;
                        }
                    }
                    kind::END => {
                        channel.deliver(Bytes::new(), false).await;
                        break;
                    }
                    kind::ABORT => {
                        aborted.store(true, Ordering::Relaxed);
                        channel.disconnect();
                        break;
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("unexpected frame type {other} in a request body"),
                        ));
                    }
                }
            }
        }

        // Section 5.5: the client going away is http.disconnect.

        loop {
            match watch_request(reader, &done).await? {
                Interrupt::Done => return Ok(None),
                Interrupt::Request(next) => return Ok(Some(next)),
                Interrupt::Abort => {
                    aborted.store(true, Ordering::Relaxed);
                    channel.disconnect();
                }
                Interrupt::Closed => {
                    channel.disconnect();
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the edge closed the connection during the response",
                    ));
                }
            }
        }
    };
    let write_side = async {
        let hint = shared.hint_context(&head);
        let result = output
            .write_response(writer, trace.as_deref(), Some(&hint), Some(&timing))
            .await;
        channel.complete();
        done.notify_one();
        result
    };

    // The response is over: a receive() still waiting gets http.disconnect.

    let (read_result, write_result) = tokio::join!(read_side, write_side);
    channel.disconnect();
    shared.request_finished(request_id);

    let early = read_result?;
    write_result?;

    // Section 11.7: the worker's part of the record follows the response.

    if let Some(trace) = trace {
        let logs = record::take_logs(head.request_id.clone(), Arc::clone(&trace)).await;
        let record = trace.to_message(aborted.load(Ordering::Relaxed), logs);
        write_record(writer, &record).await?;
    }

    Ok(early)
}

/// Run one WebSocket (section 5.6): MESSAGE frames from the edge become
/// `websocket.receive` messages and its CLOSE `websocket.disconnect`, while
/// the application's accept, messages and close go out through the writer.
/// Until the application accepts, the edge may still see the request end
/// with an ordinary response, which the write side signals as done.
async fn handle_websocket(
    reader: &mut Reader,
    writer: &mut Writer,
    output: Output,
    shared: &Arc<Shared>,
    channel: &asgi::Channel,
    done: &tokio::sync::Notify,
    request_id: u64,
) -> io::Result<Option<frame::Frame>> {
    use tokio::io::AsyncBufReadExt;

    let mut draining = shared.draining();
    let mut drained = false;
    let mut pieces = frame::Pieces::default();

    let read_side = async {
        channel.deliver_connect().await;

        loop {
            // Before the accept, the response ending (a decline) ends the
            // request; after it, only the edge's CLOSE does. A worker told
            // to stop closes an accepted socket itself and waits for the
            // edge's CLOSE in answer. The drain arm is not gated on the
            // accept: a precondition is read once, as the select is built,
            // which is before the application has accepted a socket that
            // has just connected, and the loop only comes round again on
            // a client message. close_for_drain leaves an unaccepted
            // socket alone itself.

            let ended = tokio::select! {
                biased;
                _ = done.notified(), if !channel.accepted() => None,
                _ = draining.wait_for(|draining| *draining), if !drained => {
                    drained = true;
                    channel.close_for_drain();
                    continue;
                }
                buffered = reader.fill_buf() => Some(buffered.map(|buffered| buffered.is_empty())),
            };

            match ended {
                None => return Ok(None),
                Some(Ok(false)) => {}
                Some(Ok(true)) => {
                    channel.disconnect_with(1006, "the edge closed the connection");
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the edge closed the connection during a WebSocket",
                    ));
                }
                Some(Err(error)) => {
                    channel.disconnect_with(1006, "the edge closed the connection");
                    return Err(error);
                }
            }

            let Some(next) = frame::read(reader).await? else {
                channel.disconnect_with(1006, "the edge closed the connection");
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the edge closed the connection during a WebSocket",
                ));
            };

            match next.kind {
                kind::MESSAGE => {
                    if let Some((flags, payload)) = pieces.take(next) {
                        channel
                            .deliver_message(payload, flags & flag::TEXT != 0)
                            .await;
                    }
                }
                kind::CLOSE => {
                    let close = pb::Close::decode(next.payload).unwrap_or_default();
                    let code = u16::try_from(close.code).unwrap_or(1005);
                    channel.disconnect_with(code, &close.reason);
                    return Ok(None);
                }
                kind::ABORT => {
                    channel.disconnect_with(1006, "the client went away");
                    return Ok(None);
                }
                kind::REQUEST => return Ok(Some(next)),
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unexpected frame type {other} on a WebSocket"),
                    ));
                }
            }
        }
    };
    let write_side = async {
        let timing = shared.request_timing(request_id);
        let result = output
            .write_response(writer, None, None, timing.as_deref())
            .await;
        channel.complete();
        done.notify_one();
        result
    };

    let (read_result, write_result) = tokio::join!(read_side, write_side);
    channel.disconnect_with(1006, "the connection ended");
    shared.request_finished(request_id);

    let early = read_result?;
    write_result?;
    Ok(early)
}

/// Run one gRPC call (section 6.13): MESSAGE frames from the edge become
/// `grpc.message` events, its END `grpc.end`, and ABORT or the end of the
/// call `grpc.disconnect`, while the application's metadata, messages and
/// trailers go out as RESPONSE, MESSAGE and END. A streaming call runs as
/// long as it needs to, outside the soft timeout.
#[allow(clippy::too_many_arguments)] // one call site; each argument is a distinct part of the call
async fn handle_grpc(
    reader: &mut Reader,
    writer: &mut Writer,
    output: Output,
    shared: &Arc<Shared>,
    channel: &asgi::Channel,
    done: &tokio::sync::Notify,
    request_id: u64,
    head: &pb::RequestHead,
    timing: &crate::timing::Timing,
) -> io::Result<Option<frame::Frame>> {
    let path = String::from_utf8_lossy(&head.raw_path);
    let streaming = shared
        .grpc_methods
        .iter()
        .find(|method| {
            method.path == path
                || (method.path.ends_with('/') && path.starts_with(method.path.as_str()))
        })
        .is_none_or(|method| method.client_streaming || method.server_streaming);

    if streaming {
        shared.request_exempt(request_id);
    }

    let read_side = async {
        loop {
            let Some(next) = frame::read(reader).await? else {
                channel.disconnect();
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the edge closed the connection during a gRPC call",
                ));
            };

            match next.kind {
                kind::MESSAGE => channel.deliver_message(next.payload, false).await,
                kind::END => {
                    channel.deliver_end().await;
                    break;
                }
                kind::ABORT => {
                    channel.disconnect();
                    break;
                }
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unexpected frame type {other} in a gRPC call"),
                    ));
                }
            }
        }

        // Section 5.5: the client going away is grpc.disconnect.

        loop {
            match watch_request(reader, done).await? {
                Interrupt::Done => return Ok(None),
                Interrupt::Request(next) => return Ok(Some(next)),
                Interrupt::Abort => channel.disconnect(),
                Interrupt::Closed => {
                    channel.disconnect();
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the edge closed the connection during a gRPC call",
                    ));
                }
            }
        }
    };
    let write_side = async {
        let result = output.write_grpc_response(writer, timing).await;
        channel.complete();
        done.notify_one();
        result
    };

    let (read_result, write_result) = tokio::join!(read_side, write_side);
    channel.disconnect();
    shared.request_finished(request_id);

    let early = read_result?;
    write_result?;
    Ok(early)
}

/// Answer a path hint (section 4.9): open the file beneath the mount's
/// roots on the blocking pool, and send the head saying how that went,
/// with the END flag when it was not opened, or followed by the file's
/// descriptor and its variant's, each on a FILE frame with the PATH_HINT
/// flag.
async fn write_hinted(
    writer: &mut Writer,
    mut head: pb::ResponseHead,
    hint: &crate::pool::HintContext,
    path: String,
    timing: Option<&crate::timing::Timing>,
) -> io::Result<()> {
    let hints = Arc::clone(&hint.hints);
    let encodings = hint.encodings.clone();
    let asked = path.clone();
    let opened = tokio::task::spawn_blocking(move || hints.open(&asked, &encodings))
        .await
        .unwrap_or(Err(pb::PathHintOutcome::Missing));

    let outcome = match &opened {
        Ok(_) => pb::PathHintOutcome::Opened,
        Err(outcome) => *outcome,
    };

    head.path_hint = Some(pb::PathHint {
        path,
        outcome: outcome as i32,
    });

    let Ok(opened) = opened else {
        return write_ending(writer, kind::RESPONSE, head.encode_to_vec().into(), timing).await;
    };

    // The last frame has a descriptor with it, so the totals go before
    // the head.

    if let Some(totals) = totals_frame(timing) {
        writer.write_all(&totals).await?;
    }

    frame::write(writer, kind::RESPONSE, 0, head.encode_to_vec().into()).await?;

    let files: Vec<(String, std::fs::File)> = std::iter::once((String::new(), opened.file))
        .chain(opened.variant)
        .collect();
    let last = files.len() - 1;

    for (index, (encoding, file)) in files.into_iter().enumerate() {
        let flags = flag::PATH_HINT | if index == last { flag::END } else { 0 };
        let hint = pb::FileHint {
            encoding,
            ..Default::default()
        }
        .encode_to_vec();
        let encoded = frame::encode(kind::FILE, flags, &hint);
        muru_proto::descriptors::write_with_fd(writer, &encoded, file.as_fd()).await?;
    }

    Ok(())
}

/// Turn a gRPC call's output into frames as it comes, each message on its
/// own: the head, the messages, and an END with the trailers or the
/// application's failure. `first`, when given, was already taken from
/// the output.
async fn write_grpc_response(
    mut first: Option<Outgoing>,
    mut rx: outgoing::Receiver,
    writer: &mut Writer,
    timing: &crate::timing::Timing,
) -> io::Result<()> {
    loop {
        let item = match first.take() {
            Some(item) => Some(item),
            None => rx.recv().await,
        };

        match item {
            Some(Outgoing::Head { headers, .. }) => {
                let head = pb::ResponseHead {
                    status: 200,
                    headers: headers
                        .into_iter()
                        .map(|(name, value)| pb::Header {
                            name: Bytes::from(name),
                            value: Bytes::from(value),
                        })
                        .collect(),
                    flush: pb::FlushPolicy::Immediate as i32,
                    ..Default::default()
                };
                frame::write(writer, kind::RESPONSE, 0, head.encode_to_vec().into()).await?;
            }
            Some(Outgoing::Message { data, .. }) => {
                frame::write(writer, kind::MESSAGE, 0, data).await?;
            }
            Some(Outgoing::Trailers(trailers)) => {
                let end = pb::End {
                    trailers: trailers
                        .into_iter()
                        .map(|(name, value)| pb::Header {
                            name: Bytes::from(name),
                            value: Bytes::from(value),
                        })
                        .collect(),
                    ..Default::default()
                };
                return frame::write(writer, kind::END, 0, end.encode_to_vec().into()).await;
            }
            Some(Outgoing::Abort {
                error,
                reason,
                detail,
            }) => {
                // The edge turns the failure into the call's status.

                let end = pb::End {
                    error,
                    reason,
                    detail,
                    ..Default::default()
                };
                return frame::write(writer, kind::END, 0, end.encode_to_vec().into()).await;
            }
            Some(Outgoing::Finished) | None => {
                let end = pb::End {
                    error: "the application returned without finishing the call".to_owned(),
                    reason: "app_error".to_owned(),
                    ..Default::default()
                };
                return frame::write(writer, kind::END, 0, end.encode_to_vec().into()).await;
            }
            Some(Outgoing::Progress(progress)) => {
                write_progress(writer, Some(timing), &progress).await?;
            }
            Some(_) => {}
        }
    }
}

/// Turn the application's output into frames, coalescing small chunks.
/// `first`, when given, was already taken from the channel. `hint` is how
/// a path hint in the response's headers is answered (section 4.9); none
/// for a WebSocket's or a response that cannot carry one.
async fn write_response_after(
    mut first: Option<Outgoing>,
    mut rx: outgoing::Receiver,
    writer: &mut Writer,
    trace: Option<&record::Trace>,
    hint: Option<&crate::pool::HintContext>,
    timing: Option<&crate::timing::Timing>,
) -> io::Result<()> {
    let mut pending_head: Option<Bytes> = None;
    let mut head_written = false;
    let mut content_length: Option<u64> = None;
    let mut sent: u64 = 0;
    let mut ended = false;
    let mut buffer = BytesMut::new();
    let mut deadline: Option<Instant> = None;
    let mut immediate = false;
    let mut first_block_sent = false;

    // After a 101 the stream carries WebSocket messages, not a body.

    let mut upgraded = false;

    loop {
        let item = match (first.take(), deadline) {
            (Some(item), _) => Some(Some(item)),
            (None, Some(at)) => tokio::select! {
                item = rx.recv() => Some(item),
                _ = tokio::time::sleep_until(at.into()) => None,
            },
            (None, None) => Some(rx.recv().await),
        };

        // Section 11.7: what the writer takes of the response, for the
        // record when the edge asked for one.

        if let (Some(trace), Some(taken)) = (trace, &item) {
            trace.observe(taken.as_ref());
        }

        // Section 6.14: a handoff tells the edge which side the request
        // is on now, before anything of the response.

        if let Some(Some(Outgoing::Handoff { to_loop })) = item {
            write_detach(writer, to_loop).await?;
            continue;
        }

        // The bridge says when the request is over; the channel closing
        // without that only means the application thread died.

        let item = match item {
            Some(Some(Outgoing::Finished)) => Some(None),
            other => other,
        };

        match item {
            None => {
                // The delay expired with data waiting.

                let data = buffer.split().freeze();
                sent += data.len() as u64;
                let end = content_length == Some(sent);
                write_body(
                    writer,
                    &mut pending_head,
                    &mut head_written,
                    data,
                    end,
                    timing,
                )
                .await?;
                ended |= end;
                deadline = None;
            }
            Some(None) => {
                // The application finished.

                if ended {
                    return Ok(());
                }

                if upgraded {
                    return write_close(writer, 1000, "", false).await;
                }

                if !buffer.is_empty() {
                    let data = buffer.split().freeze();
                    sent += data.len() as u64;
                    let short = content_length.is_some_and(|length| sent < length);
                    write_body(
                        writer,
                        &mut pending_head,
                        &mut head_written,
                        data,
                        !short,
                        timing,
                    )
                    .await?;

                    if !short {
                        return Ok(());
                    }
                }

                if let Some(head) = pending_head.take() {
                    if content_length.is_some_and(|length| length > 0) {
                        frame::write(writer, kind::RESPONSE, 0, head).await?;
                        head_written = true;
                    } else {
                        return write_ending(writer, kind::RESPONSE, head, timing).await;
                    }
                }

                if !head_written {
                    // Nothing at all arrived: the bridge always sends a head, so
                    // this means the application thread died.

                    return Ok(());
                }

                let mut end = pb::End::default();
                fill_totals(&mut end, timing);

                if let Some(length) = content_length.filter(|&length| sent < length) {
                    end.error = format!(
                        "the response ended after {sent} of the {length} bytes its Content-Length declared"
                    );
                    eprintln!("muru: {}", end.error);
                }

                return frame::write(writer, kind::END, 0, end.encode_to_vec().into()).await;
            }
            Some(Some(Outgoing::Head {
                status,
                reason,
                mut headers,
                flush,
            })) => {
                // Section 4.9 (issue 848): a path hint is taken from the
                // headers and answered with the file, opened here.

                let hinted = hint
                    .filter(|_| status != 101)
                    .and_then(|hint| Some((hint, hint.hints.take(&mut headers)?)));

                immediate = flush == pb::FlushPolicy::Immediate;
                content_length = headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(b"content-length"))
                    .and_then(|(_, value)| std::str::from_utf8(value).ok()?.trim().parse().ok());
                let mut head = pb::ResponseHead {
                    status,
                    reason,
                    headers: headers
                        .into_iter()
                        .map(|(name, value)| pb::Header {
                            name: Bytes::from(name),
                            value: Bytes::from(value),
                        })
                        .collect(),
                    flush: flush as i32,
                    imports_ms: trace.map_or(0.0, record::Trace::imports_ms),
                    import_wait_ms: trace.map_or(0.0, record::Trace::import_wait_ms),
                    ..Default::default()
                };

                // Section 5.3: every head says where the worker's part
                // of the request went.

                if let Some(timing) = timing {
                    timing.fill(&mut head);
                }

                // The file replaces whatever body the application sends
                // with the hint, which is read and dropped.

                if let Some((hint, path)) = hinted {
                    write_hinted(writer, head, hint, path, timing).await?;
                    head_written = true;
                    ended = true;
                    continue;
                }

                if status == 101 {
                    // The WebSocket is accepted: the head goes out now and
                    // messages follow it.

                    frame::write(writer, kind::RESPONSE, 0, head.encode_to_vec().into()).await?;
                    head_written = true;
                    upgraded = true;
                    continue;
                }

                pending_head = Some(head.encode_to_vec().into());

                if content_length == Some(0) {
                    // No body will follow; send the head now and finish.

                    let head = pending_head.take().unwrap_or_default();
                    write_ending(writer, kind::RESPONSE, head, timing).await?;
                    head_written = true;
                    ended = true;
                }
            }
            Some(Some(Outgoing::Body(mut data))) => {
                if ended {
                    continue;
                }

                // Nothing beyond the declared Content-Length is sent.

                if let Some(length) = content_length {
                    let remaining = length.saturating_sub(sent + buffer.len() as u64);

                    if (data.len() as u64) > remaining {
                        data.truncate(usize::try_from(remaining).unwrap_or(usize::MAX));
                    }
                }

                if immediate || !first_block_sent {
                    first_block_sent = true;

                    if !buffer.is_empty() {
                        let buffered = buffer.split().freeze();
                        sent += buffered.len() as u64;
                        write_body(
                            writer,
                            &mut pending_head,
                            &mut head_written,
                            buffered,
                            false,
                            timing,
                        )
                        .await?;
                    }

                    sent += data.len() as u64;
                    let end = content_length == Some(sent);
                    write_body(
                        writer,
                        &mut pending_head,
                        &mut head_written,
                        data,
                        end,
                        timing,
                    )
                    .await?;
                    ended |= end;
                } else {
                    buffer.extend_from_slice(&data);

                    if buffer.len() >= COALESCE_MIN_BYTES {
                        let buffered = buffer.split().freeze();
                        sent += buffered.len() as u64;
                        let end = content_length == Some(sent);
                        write_body(
                            writer,
                            &mut pending_head,
                            &mut head_written,
                            buffered,
                            end,
                            timing,
                        )
                        .await?;
                        ended |= end;
                        deadline = None;
                    } else if deadline.is_none() {
                        deadline = Some(Instant::now() + COALESCE_MAX_DELAY);
                    }
                }
            }
            Some(Some(Outgoing::File {
                fd,
                offset,
                length,
                more,
            })) => {
                if ended {
                    continue;
                }

                // Section 5.7: what was buffered goes first, then the head
                // if it is still waiting, then the hint with the descriptor
                // attached. The range is cut to the declared Content-Length.

                if !buffer.is_empty() {
                    let buffered = buffer.split().freeze();
                    sent += buffered.len() as u64;
                    write_body(
                        writer,
                        &mut pending_head,
                        &mut head_written,
                        buffered,
                        false,
                        timing,
                    )
                    .await?;
                }

                if let Some(head) = pending_head.take() {
                    frame::write(writer, kind::RESPONSE, 0, head).await?;
                    head_written = true;
                }

                let length = match content_length {
                    Some(declared) => length.min(declared.saturating_sub(sent)),
                    None => length,
                };

                sent += length;
                let end = !more || content_length == Some(sent);
                let hint = pb::FileHint {
                    offset,
                    length,
                    ..Default::default()
                }
                .encode_to_vec();
                let flags = if end { flag::END } else { 0 };

                if end && let Some(totals) = totals_frame(timing) {
                    writer.write_all(&totals).await?;
                }

                let encoded = frame::encode(kind::FILE, flags, &hint);
                muru_proto::descriptors::write_with_fd(writer, &encoded, fd.as_fd()).await?;
                drop(fd);
                ended |= end;
                first_block_sent = true;
                deadline = None;
            }
            Some(Some(Outgoing::Finished)) => unreachable!("mapped to the end of output above"),
            Some(Some(Outgoing::Handoff { .. })) => unreachable!("written above"),
            Some(Some(Outgoing::Hold { held })) => {
                // Section 5.5: the edge stops the deadline's clock
                // before the head and the response idle timeout's after
                // it (issue 1283). Once the response has ended, or on a
                // WebSocket, nothing is said.

                if !ended && !upgraded {
                    write_hold(writer, held).await?;
                }
            }
            Some(Some(Outgoing::Progress(progress))) => {
                // Section 5.5: a request on a thread is told of after its
                // head too. Once the response has ended the connection may
                // be another request's.

                if !ended && !upgraded {
                    write_progress(writer, timing, &progress).await?;
                }
            }
            Some(Some(Outgoing::Continue)) => {
                // The application is reading the body. The edge may pass
                // that on as 100 Continue (section 5.5); after the response
                // has ended it no longer matters.

                if !ended {
                    frame::write(writer, kind::CONTINUE, 0, Bytes::new()).await?;
                }
            }
            Some(Some(Outgoing::Message { data, text })) => {
                if upgraded {
                    let flags = if text { flag::TEXT } else { 0 };
                    frame::write_message(writer, flags, data).await?;
                }
            }
            Some(Some(Outgoing::Trailers(_))) => {
                // Only a gRPC call sends trailers, through its own writer.
            }
            Some(Some(Outgoing::Close {
                code,
                reason,
                draining,
            })) => {
                if upgraded {
                    return write_close(writer, code, &reason, draining).await;
                }
            }
            Some(Some(Outgoing::Abort {
                error,
                reason,
                detail,
            })) => {
                if ended {
                    return Ok(());
                }

                if upgraded {
                    eprintln!("muru: {error}");
                    return write_close(writer, 1011, "internal error", false).await;
                }

                if !buffer.is_empty() {
                    let buffered = buffer.split().freeze();
                    write_body(
                        writer,
                        &mut pending_head,
                        &mut head_written,
                        buffered,
                        false,
                        timing,
                    )
                    .await?;
                }

                // A head the writer was still holding never reached the
                // edge, so the failure is reported in its place and the
                // edge answers with its error page.

                pending_head.take();
                let mut end = pb::End {
                    error,
                    reason,
                    detail,
                    ..Default::default()
                };
                fill_totals(&mut end, timing);
                return frame::write(writer, kind::END, 0, end.encode_to_vec().into()).await;
            }
        }
    }
}

/// Tell the edge a debugger holds the request at a breakpoint, or has
/// let it go (section 5.5), when the edge said it takes the frame.
async fn write_hold(writer: &mut Writer, held: bool) -> io::Result<()> {
    if !EDGE_HOLDS.load(Ordering::Relaxed) {
        return Ok(());
    }

    let hold = pb::Hold { held }.encode_to_vec();
    frame::write(writer, kind::HOLD, 0, hold.into()).await
}

/// Tell the edge how far the request has got (section 5.5, issue 1451).
/// The next PROGRESS frame may follow once this one is written.
async fn write_progress(
    writer: &mut Writer,
    timing: Option<&crate::timing::Timing>,
    progress: &pb::Progress,
) -> io::Result<()> {
    let payload = progress.encode_to_vec();
    let written = frame::write(writer, kind::PROGRESS, 0, payload.into()).await;

    if let Some(timing) = timing {
        timing.told();
    }

    written
}

/// Tell the edge a request moved to the event loop, or to the thread
/// pool (section 6.14).
async fn write_detach(writer: &mut Writer, to_loop: bool) -> io::Result<()> {
    let target = if to_loop {
        pb::detach::Target::Loop
    } else {
        pb::detach::Target::Threads
    };
    let detach = pb::Detach {
        target: target as i32,
    };
    frame::write(writer, kind::DETACH, 0, detach.encode_to_vec().into()).await
}

async fn write_close(
    writer: &mut Writer,
    code: u16,
    reason: &str,
    draining: bool,
) -> io::Result<()> {
    let close = pb::Close {
        code: u32::from(code),
        reason: reason.to_owned(),
        draining,
    };
    frame::write(writer, kind::CLOSE, 0, close.encode_to_vec().into()).await
}

/// Whether the edge takes TOTALS frames, as its HELLO said (section 5.3).
static EDGE_TOTALS: AtomicBool = AtomicBool::new(false);

/// Put what the request waited for where its worker measures a wait on the END
/// frame that ends its response (section 5.3), for an edge that reads it.
fn fill_totals(end: &mut pb::End, timing: Option<&crate::timing::Timing>) {
    if let Some(timing) = timing
        && EDGE_TOTALS.load(Ordering::Relaxed)
    {
        timing.fill_totals(end);
    }
}

/// The TOTALS frame that goes before a frame whose END flag ends the
/// response, encoded: what the request waited for where its worker measures a wait,
/// which a response with no END frame has nowhere else to say. None for
/// an edge that does not take the frame, and without a timing.
fn totals_frame(timing: Option<&crate::timing::Timing>) -> Option<BytesMut> {
    let timing = timing.filter(|_| EDGE_TOTALS.load(Ordering::Relaxed))?;
    let mut totals = pb::End::default();
    timing.fill_totals(&mut totals);
    Some(frame::encode(kind::TOTALS, 0, &totals.encode_to_vec()))
}

/// Write a frame that ends the response with its END flag, after the
/// request's totals, in one write.
async fn write_ending(
    writer: &mut Writer,
    kind: u8,
    payload: Bytes,
    timing: Option<&crate::timing::Timing>,
) -> io::Result<()> {
    let Some(mut buffer) = totals_frame(timing) else {
        return frame::write(writer, kind, flag::END, payload).await;
    };

    buffer.reserve(frame::HEADER_LEN + payload.len());
    frame::put_header(&mut buffer, kind, flag::END, payload.len());
    buffer.put_slice(&payload);
    writer.write_all(&buffer).await
}

/// Write a body chunk, with the response head in the same write when it is
/// still pending, and the END flag when this is the last chunk, which the
/// request's totals then go before.
async fn write_body(
    writer: &mut Writer,
    pending_head: &mut Option<Bytes>,
    head_written: &mut bool,
    data: Bytes,
    end: bool,
    timing: Option<&crate::timing::Timing>,
) -> io::Result<()> {
    let flags = if end { flag::END } else { 0 };
    let totals = if end { totals_frame(timing) } else { None };
    let small = data.len() <= SMALL_PAYLOAD;

    // The head, the totals and a small chunk go in one write.

    if pending_head.is_some() || (totals.is_some() && small) {
        let head = pending_head.take();
        *head_written |= head.is_some();
        let mut buffer = BytesMut::with_capacity(
            3 * frame::HEADER_LEN
                + head.as_ref().map_or(0, Bytes::len)
                + totals.as_ref().map_or(0, BytesMut::len)
                + if small { data.len() } else { 0 },
        );

        if let Some(head) = &head {
            frame::put_header(&mut buffer, kind::RESPONSE, 0, head.len());
            buffer.put_slice(head);
        }

        if let Some(totals) = &totals {
            buffer.put_slice(totals);
        }

        if small {
            frame::put_header(&mut buffer, kind::BODY, flags, data.len());
            buffer.put_slice(&data);
            return writer.write_all(&buffer).await;
        }

        writer.write_all(&buffer).await?;
        return frame::write(writer, kind::BODY, flags, data).await;
    }

    if let Some(totals) = &totals {
        writer.write_all(totals).await?;
    }

    frame::write(writer, kind::BODY, flags, data).await
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{overlaps_held, period_operation, stop_within_request};

    #[test]
    fn the_holds_of_the_loop_are_the_parts_within_the_request() {
        let since = Instant::now();
        let ms = Duration::from_millis;

        // A stretch that began before the request counts from its start;
        // a short one is the timer's lateness; past the cap the longest
        // are kept, in order.

        let stretches = [
            (since + ms(30), ms(50)),
            (since + ms(100), ms(40)),
            (since + ms(200), Duration::from_micros(500)),
        ];
        let end = since + ms(500);
        assert_eq!(
            overlaps_held(stretches.into_iter(), since, end, 64),
            vec![(ms(0), ms(30)), (ms(60), ms(40))]
        );
        assert_eq!(
            overlaps_held(stretches.into_iter(), since, end, 1),
            vec![(ms(60), ms(40))]
        );

        // One that ended before the request is not part of it, and one
        // that ran past its end counts until then.

        assert_eq!(
            overlaps_held([(since, ms(80))].into_iter(), since + ms(1), end, 64),
            Vec::new()
        );
        assert_eq!(
            overlaps_held([(since + ms(600), ms(300))].into_iter(), since, end, 64),
            vec![(ms(300), ms(200))]
        );
    }

    #[test]
    fn the_operations_over_a_period_are_told_from_the_rest() {
        assert!(period_operation(
            r#"{"id": 1, "op": "profile", "args": {}}"#
        ));
        assert!(period_operation(r#"{"id": 1, "op": "trace", "args": {}}"#));
        assert!(period_operation(
            r#"{"id": 1, "op": "exec", "args": {"code": "1"}}"#
        ));
        assert!(period_operation(
            r#"{"id": 1, "op": "memory", "args": {"trace": true, "snapshot": ""}}"#
        ));
        assert!(!period_operation(
            r#"{"id": 1, "op": "memory", "args": {"trace": false}}"#
        ));
        assert!(!period_operation(
            r#"{"id": 1, "op": "memory", "args": {"trace": true, "snapshot": "take"}}"#
        ));
        assert!(!period_operation(
            r#"{"id": 1, "op": "stacks", "args": {}}"#
        ));
    }

    #[test]
    fn the_time_a_worker_is_told_it_has_is_read_from_the_line() {
        assert_eq!(
            stop_within_request(r#"{"op": "stop_within", "args": {"ms": 2500}}"#),
            Some(2500)
        );
        assert_eq!(stop_within_request(r#"{"op": "stacks", "args": {}}"#), None);
    }
}
