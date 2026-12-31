//! The worker's part of a development run's request record (design
//! specification section 11.7): what the worker saw of one request, kept
//! only when the request head asked for a record, and sent to the edge on
//! a RECORD frame after the response.
//!
//! The times are taken where the worker already handles each piece of the
//! response: start_response or the head, the body as the link's writer
//! takes it, and the application's end. The log records are kept by the
//! runtime library's record factory, by the request's id. What held the
//! request up is taken where the worker already measures it: the GIL
//! waits of section 7.3, the garbage collector's totals of section 11.1
//! read at the start and the end, and the event loop's late heartbeats.
//! The modules the request loaded for the first time in the worker are
//! kept by the runtime library's finder (issue 738), by the request's id.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use muru_proto::worker::v1 as pb;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

use crate::wsgi::Outgoing;

/// The runtime library's functions that keep a request's log records,
/// and those that keep the panels code in the worker adds (issue 677):
/// each start and take.
static CAPTURE: PyOnceLock<Capture> = PyOnceLock::new();

struct Capture {
    logs_start: Py<PyAny>,
    logs_take: Py<PyAny>,
    panels_start: Py<PyAny>,
    panels_take: Py<PyAny>,
    imports_start: Py<PyAny>,
    imports_take: Py<PyAny>,
}

/// The most waits for the GIL, and stretches with the event loop held,
/// a record carries one by one (issue 737); the rest are only counted.
const STRETCHES_KEPT: usize = 64;

/// Set once the edge has asked for a record, which it does only in a
/// development run: until then the pool and the event loop's heartbeat
/// keep nothing for one.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Whether the edge has asked this worker for a record.
pub(crate) fn asked() -> bool {
    ASKED.load(Ordering::Relaxed)
}

/// The modules the worker has loaded since the runtime library's finder
/// went in, for its status reports (issue 738).
static MODULES_LOADED: AtomicU64 = AtomicU64::new(0);

/// The time of those loads, the outermost summed, in microseconds
/// (issue 753).
static MODULES_US: AtomicU64 = AtomicU64::new(0);

/// How long the worker's own load of the application took, with
/// per-worker imports, in microseconds; 0 when the host loaded it
/// (issue 753).
static LOAD_US: AtomicU64 = AtomicU64::new(0);

/// How many modules the worker has loaded since the fork.
pub(crate) fn modules_loaded() -> u64 {
    MODULES_LOADED.load(Ordering::Relaxed)
}

/// How long the modules the worker has loaded since the fork took, the
/// outermost loads summed, in microseconds.
pub(crate) fn modules_us() -> u64 {
    MODULES_US.load(Ordering::Relaxed)
}

/// How long the worker's own load of the application took, in
/// microseconds, 0 when it did not load it.
pub(crate) fn load_us() -> u64 {
    LOAD_US.load(Ordering::Relaxed)
}

/// Count a module the worker has loaded for the first time, as the
/// runtime library's finder does once each load ends, with its
/// milliseconds when it is not nested in another load.
#[pyfunction]
#[pyo3(signature = (ms = 0.0))]
pub fn module_loaded(ms: f64) {
    MODULES_LOADED.fetch_add(1, Ordering::Relaxed);
    MODULES_US.fetch_add((ms.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
}

/// Note how long the worker took to load the application itself, with
/// per-worker imports, for its status reports.
#[pyfunction]
pub fn worker_loaded(ms: f64) {
    LOAD_US.store((ms.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
}

/// What a request spent loading modules for the first time, the
/// outermost loads summed, as the runtime library's finder tells it
/// each load's milliseconds: read as the response head goes to the edge,
/// for its `Server-Timing` (issue 738).
#[pyclass(frozen)]
pub struct ImportTally(Arc<AtomicU64>);

#[pymethods]
impl ImportTally {
    fn __call__(&self, ms: f64) {
        let nanos = (ms.max(0.0) * 1_000_000.0) as u64;
        self.0.fetch_add(nanos, Ordering::Relaxed);
    }
}

/// What the worker saw of one request, for its record.
#[derive(Debug)]
pub struct Trace {
    /// When the worker took the request.
    started: Instant,
    /// The same moment on the wall clock, for the log records' times.
    started_wall: SystemTime,
    /// The garbage collector's totals then, by generation.
    gc_before: [(u64, u64); 4],
    /// The request's first-time module loads so far, in nanoseconds.
    imports: Arc<AtomicU64>,
    /// Its waits so far on modules other threads were loading, in
    /// nanoseconds (issue 787).
    import_waits: Arc<AtomicU64>,
    /// Whether the request's log records were taken, so that a job the
    /// pool runs only after its request was given up does not start
    /// keeping them again (issue 836).
    logs_taken: AtomicBool,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// The body's source when nothing more particular is known:
    /// `iterable` for WSGI, `asgi_body` for ASGI.
    default_source: &'static str,
    thread: String,
    start_response: Option<Duration>,
    first_byte: Option<Duration>,
    last_byte: Option<Duration>,
    close: Option<Duration>,
    body_bytes: u64,
    body_source: Option<&'static str>,
    sent_by_edge: bool,
    error: Option<Failure>,
    /// From the worker taking the request to a thread having it.
    thread_wait: Option<Duration>,
    /// The waits for the GIL on the request's behalf: their sum, how
    /// many, the first, and the first `STRETCHES_KEPT` of them as when
    /// each began and how long it lasted.
    gil_wait: Duration,
    gil_waits: u32,
    gil_first: Option<Duration>,
    gil_stretches: Vec<(Duration, Duration)>,
    /// Evidence captured of the request's failure, such as its stack at
    /// the soft timeout (issue 706).
    captures: Vec<pb::RecordCapture>,
}

#[derive(Debug)]
struct Failure {
    error: String,
    reason: String,
    traceback: String,
    phase: &'static str,
}

impl Trace {
    /// A trace of a request the worker took at `started`, whose body comes
    /// from `default_source` unless something more particular is seen.
    pub fn new(started: Instant, default_source: &'static str) -> Self {
        let elapsed = started.elapsed();
        ASKED.store(true, Ordering::Relaxed);

        Self {
            started,
            started_wall: SystemTime::now() - elapsed,
            gc_before: crate::gc::totals(),
            imports: Arc::default(),
            import_waits: Arc::default(),
            logs_taken: AtomicBool::new(false),
            state: Mutex::new(State {
                default_source,
                ..State::default()
            }),
        }
    }

    /// Keep evidence of the request's failure for its record (issue 706):
    /// the event that captured it, its message, and the stack of the
    /// request's thread as text.
    pub fn capture(&self, kind: &str, message: &str, stack: String) {
        let at_unix_ms = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);

        self.state().captures.push(pb::RecordCapture {
            kind: kind.to_owned(),
            at_unix_ms,
            message: message.to_owned(),
            stack,
        });
    }

    /// The request runs on the event loop, as ASGI: its body is the
    /// application's `http.response.body` messages.
    pub fn on_loop(&self) {
        let mut state = self.state();
        state.default_source = "asgi_body";
        state.thread = "event loop".to_owned();
    }

    fn at(&self) -> Duration {
        self.started.elapsed()
    }

    /// The milliseconds the request has spent so far loading modules for
    /// the first time, the outermost loads summed.
    pub fn imports_ms(&self) -> f64 {
        self.imports.load(Ordering::Relaxed) as f64 / 1_000_000.0
    }

    /// The milliseconds the request has spent so far waiting on modules
    /// other threads were loading for the first time.
    pub fn import_wait_ms(&self) -> f64 {
        self.import_waits.load(Ordering::Relaxed) as f64 / 1_000_000.0
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("request trace poisoned")
    }

    /// The thread that runs the application, by its name.
    pub fn thread(&self, name: &str) {
        self.state().thread = name.to_owned();
    }

    /// An application thread took the request at `ready`, and then
    /// waited `waited` for the GIL.
    pub fn picked_up(&self, ready: Instant, waited: Duration) {
        let at = ready.saturating_duration_since(self.started);
        self.state().thread_wait.get_or_insert(at);

        if crate::signals::gil_enabled() {
            self.add_gil(at, waited);
        }
    }

    /// A thread was there to start the request at `ready`, and then waited
    /// `waited` for the GIL. A build without one has no GIL wait.
    pub fn gil(&self, ready: Instant, waited: Duration) {
        if crate::signals::gil_enabled() {
            self.add_gil(ready.saturating_duration_since(self.started), waited);
        }
    }

    fn add_gil(&self, at: Duration, waited: Duration) {
        let mut state = self.state();
        state.gil_wait += waited;
        state.gil_waits += 1;
        state.gil_first.get_or_insert(waited);

        if state.gil_stretches.len() < STRETCHES_KEPT {
            state.gil_stretches.push((at, waited));
        }
    }

    /// The application called start_response; the first call counts.
    pub fn start_response(&self) {
        let at = self.at();
        self.state().start_response.get_or_insert(at);
    }

    /// The body comes from this source, unless one was named before.
    pub fn body_source(&self, source: &'static str) {
        self.state().body_source.get_or_insert(source);
    }

    /// The link's writer took an item of the response from the
    /// application: note the head, the body's bytes, a failure and the end.
    pub fn observe(&self, item: Option<&Outgoing>) {
        let at = self.at();
        let mut state = self.state();

        match item {
            Some(Outgoing::Head { .. }) => {
                state.start_response.get_or_insert(at);
            }
            Some(Outgoing::Body(data)) if !data.is_empty() => {
                state.first_byte.get_or_insert(at);
                state.last_byte = Some(at);
                state.body_bytes += data.len() as u64;
            }
            Some(Outgoing::File { length, .. }) => {
                state.first_byte.get_or_insert(at);
                state.last_byte = Some(at);
                state.body_bytes += length;
                state.sent_by_edge = true;

                let source = if state.default_source == "asgi_body" {
                    "pathsend"
                } else {
                    "file_wrapper"
                };
                state.body_source.get_or_insert(source);
            }
            Some(Outgoing::Abort {
                error,
                reason,
                detail,
            }) => {
                let phase = if state.first_byte.is_some() {
                    "iteration"
                } else {
                    "call"
                };

                state.error.get_or_insert(Failure {
                    error: error.clone(),
                    reason: reason.clone(),
                    traceback: detail.clone(),
                    phase,
                });
            }
            Some(Outgoing::Finished) | None => {
                state.close.get_or_insert(at);
            }
            Some(_) => {}
        }
    }

    /// The worker's part of the record, with the request's log records:
    /// `cancelled` when the edge gave the request up before it ended.
    pub fn to_message(&self, cancelled: bool, logs: Logs) -> pb::WorkerRecord {
        let at = self.at();
        let mut state = self.state();

        // A response that failed ends the writer before the application's
        // end reaches it; the record is made once the application is done.

        let close = *state.close.get_or_insert(at);
        let millis = |at: Option<Duration>| at.map_or(0.0, |at| at.as_secs_f64() * 1000.0);

        let (outcome, reason) = match (&state.error, cancelled) {
            (_, true) => ("client_disconnected", "client_disconnected".to_owned()),
            (Some(failure), _) if failure.reason == "soft_timeout" => {
                ("timeout", failure.reason.clone())
            }
            (Some(failure), _) => ("failed", failure.reason.clone()),
            (None, false) => ("completed", String::new()),
        };

        // The collections that ended meanwhile, and the stretches the
        // event loop was held, the longest named on its own, which belong
        // to the worker and not the request.

        let gc = gc_during(&self.gc_before, &crate::gc::totals());
        let held = crate::link::loop_held(self.started, self.started + close, STRETCHES_KEPT);
        let (loop_lag_at, loop_lag) = held
            .iter()
            .copied()
            .max_by_key(|(_, length)| *length)
            .unwrap_or((Duration::ZERO, Duration::ZERO));
        let stretches = |kept: &[(Duration, Duration)]| {
            kept.iter()
                .map(|(at, length)| pb::Stretch {
                    at: millis(Some(*at)),
                    ms: millis(Some(*length)),
                })
                .collect()
        };

        let started_wall = self.started_wall;
        let lines = logs
            .kept
            .into_iter()
            .map(|(created, level, logger, message)| {
                let created = UNIX_EPOCH + Duration::from_secs_f64(created.max(0.0));
                let at = created
                    .duration_since(started_wall)
                    .map_or(0.0, |since| since.as_secs_f64() * 1000.0);

                pb::LogLine {
                    at,
                    level,
                    logger,
                    message,
                }
            })
            .collect();

        pb::WorkerRecord {
            thread: state.thread.clone(),
            to_start_response: millis(state.start_response),
            to_first_byte: millis(state.first_byte),
            to_last_byte: millis(state.last_byte),
            to_close: millis(state.close),
            body_bytes: state.body_bytes,
            body_source: if state.body_bytes == 0 && state.body_source.is_none() {
                String::new()
            } else {
                state.body_source.unwrap_or(state.default_source).to_owned()
            },
            sent_by_edge: state.sent_by_edge,
            outcome: outcome.to_owned(),
            reason,
            error_phase: state
                .error
                .as_ref()
                .map(|failure| failure.phase.to_owned())
                .unwrap_or_default(),
            error: state
                .error
                .as_ref()
                .map(|failure| failure.error.clone())
                .unwrap_or_default(),
            traceback: state
                .error
                .as_ref()
                .map(|failure| failure.traceback.clone())
                .unwrap_or_default(),
            logs: lines,
            logs_dropped: logs.dropped,
            panels: logs.panels,
            captures: std::mem::take(&mut state.captures),
            thread_wait: millis(state.thread_wait),
            gil_wait: millis(Some(state.gil_wait)),
            gil_waits: state.gil_waits,
            gil_wait_first: millis(state.gil_first),
            gc,
            loop_lag: millis(Some(loop_lag)),
            loop_lag_at: millis(Some(loop_lag_at)),
            gil_wait_stretches: stretches(&state.gil_stretches),
            loop_held_stretches: stretches(&held),
            module_loads: logs.module_loads,
            modules_loaded: logs.modules_loaded,
            modules_ms: logs.modules_ms,
            import_waits: logs.import_waits,
        }
    }
}

/// The collections between two reads of the collector's totals, for each
/// generation that had any.
fn gc_during(before: &[(u64, u64); 4], after: &[(u64, u64); 4]) -> Vec<pb::GcDuring> {
    before
        .iter()
        .zip(after)
        .enumerate()
        .filter(|(_, (before, after))| after.0 > before.0)
        .map(|(slot, (before, after))| pb::GcDuring {
            generation: crate::gc::name(slot).to_owned(),
            collections: u32::try_from(after.0 - before.0).unwrap_or(u32::MAX),
            ms: after.1.saturating_sub(before.1) as f64 / 1_000_000.0,
        })
        .collect()
}

/// What the runtime library kept of a request for its record: its log
/// records, each one's time on the wall clock, level, logger and message,
/// with how many were past the limit; and the panels code in the
/// worker added (issue 677); and the modules it loaded for the first
/// time in the worker (issue 738), with how many in all and their time.
#[derive(Debug, Default)]
pub struct Logs {
    kept: Vec<(f64, String, String, String)>,
    dropped: u32,
    panels: Vec<pb::RecordPanel>,
    module_loads: Vec<pb::ModuleLoad>,
    modules_loaded: u32,
    modules_ms: f64,
    import_waits: Vec<pb::ImportWait>,
}

fn capture(py: Python<'_>) -> PyResult<&Capture> {
    CAPTURE.get_or_try_init(py, || {
        let logging = py.import("muru.logging")?;
        let panels = py.import("muru.panels")?;
        let imports = py.import("muru._imports")?;

        Ok(Capture {
            logs_start: logging.getattr("_capture_start")?.unbind(),
            logs_take: logging.getattr("_capture_take")?.unbind(),
            panels_start: panels.getattr("_start")?.unbind(),
            panels_take: panels.getattr("_take")?.unbind(),
            imports_start: imports.getattr("_start")?.unbind(),
            imports_take: imports.getattr("_take")?.unbind(),
        })
    })
}

/// Start keeping a request's log records, panels and first-time module
/// loads, the loads on the clock of its `trace`.
///
/// It runs on a thread that holds the interpreter already, the pool's
/// or the event loop's, never on the request's task: a request that
/// arrives while another thread holds the GIL must still read what the
/// worker sends it, such as being given up at a GIL stall (issue 836).
pub fn start_logs(py: Python<'_>, request_id: &str, trace: &Trace) {
    if trace.logs_taken.load(Ordering::Relaxed) {
        return;
    }

    let started = capture(py).and_then(|capture| {
        capture.logs_start.call1(py, (request_id,))?;
        capture.panels_start.call1(py, (request_id,))?;

        let tally = Py::new(py, ImportTally(Arc::clone(&trace.imports)))?;
        let waits = Py::new(py, ImportTally(Arc::clone(&trace.import_waits)))?;
        let since = trace.started.elapsed().as_secs_f64();
        capture
            .imports_start
            .call1(py, (request_id, tally, since, waits))
    });

    if let Err(error) = started {
        tracing::debug!(%error, "the request's log records cannot be kept");
    }
}

/// Stop keeping a request's log records and panels, and take them, on a
/// blocking thread, so that the request's task never waits for the GIL
/// on the link's runtime (issue 836).
pub async fn take_logs(request_id: String, trace: Arc<Trace>) -> Logs {
    tokio::task::spawn_blocking(move || {
        Python::attach(|py| {
            trace.logs_taken.store(true, Ordering::Relaxed);
            taken_logs(py, &request_id)
        })
    })
    .await
    .unwrap_or_default()
}

/// Take a request's log records, panels and module loads.
fn taken_logs(py: Python<'_>, request_id: &str) -> Logs {
    let Ok(capture) = capture(py) else {
        return Logs::default();
    };

    let (kept, dropped) = capture
        .logs_take
        .call1(py, (request_id,))
        .and_then(|taken| taken.extract::<(Vec<(f64, String, String, String)>, u32)>(py))
        .unwrap_or_default();

    let panels = capture
        .panels_take
        .call1(py, (request_id,))
        .and_then(|taken| panels(taken.bind(py)))
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "the request's panels cannot be taken");
            Vec::new()
        });

    let (loads, modules_loaded, modules_ms, waits) = capture
        .imports_take
        .call1(py, (request_id,))
        .and_then(|taken| taken.extract::<TakenLoads>(py))
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "the request's module loads cannot be taken");
            TakenLoads::default()
        });

    Logs {
        kept,
        dropped,
        panels,
        module_loads: loads
            .into_iter()
            .map(
                |(at, ms, module, trigger, depth, deferred)| pb::ModuleLoad {
                    module,
                    at,
                    ms,
                    depth,
                    trigger,
                    deferred,
                },
            )
            .collect(),
        modules_loaded,
        modules_ms,
        import_waits: waits
            .into_iter()
            .map(|(at, ms, module, loader)| pb::ImportWait {
                module,
                at,
                ms,
                loader,
            })
            .collect(),
    }
}

/// A request's loads as `muru._imports._take` gives them: each one's
/// start, length, module, trigger, depth and whether it resolved a
/// deferred import; how many in all; the outermost loads' time; and its
/// waits on other threads' loads, each one's start, length, module and
/// the request loading it.
type TakenLoads = (
    Vec<(f64, f64, String, String, u32, bool)>,
    u32,
    f64,
    Vec<(f64, f64, String, String)>,
);

/// One panel as `muru.panels._take` gives it: its name, title, spans,
/// values, tables (caption, columns, rows), how many entries it dropped,
/// and its text with whether that is markdown.
type TakenPanel<'py> = (
    String,
    String,
    Bound<'py, PyAny>,
    Vec<(String, String)>,
    Vec<(String, Vec<String>, Vec<Vec<String>>)>,
    u32,
    String,
    bool,
);

/// The panels as `muru.panels._take` gives them.
fn panels(taken: &Bound<'_, PyAny>) -> PyResult<Vec<pb::RecordPanel>> {
    let mut panels = Vec::new();

    for item in taken.try_iter()? {
        let item = item?;
        let (name, title, spans, values, tables, dropped, text, markdown): TakenPanel<'_> =
            item.extract()?;

        panels.push(pb::RecordPanel {
            name,
            title,
            spans: self::spans(&spans)?,
            values: values
                .into_iter()
                .map(|(name, value)| pb::RecordValue { name, value })
                .collect(),
            tables: tables
                .into_iter()
                .map(|(caption, columns, rows)| pb::RecordTable {
                    caption,
                    columns,
                    rows: rows
                        .into_iter()
                        .map(|cells| pb::RecordRow { cells })
                        .collect(),
                })
                .collect(),
            dropped,
            text,
            markdown,
        });
    }

    Ok(panels)
}

/// One span as `muru.panels._span` gives it: name, start, duration,
/// category, the spans beneath, which may nest, whether it failed, the
/// moment of an event, and its segments (issue 737).
type TakenSpan<'py> = (
    String,
    f64,
    f64,
    String,
    Bound<'py, PyAny>,
    bool,
    Option<f64>,
    Vec<(f64, f64, String, String)>,
);

/// Spans as `muru.panels._span` gives them.
fn spans(taken: &Bound<'_, PyAny>) -> PyResult<Vec<pb::RecordSpan>> {
    let mut spans = Vec::new();

    for item in taken.try_iter()? {
        let item = item?;
        let (name, start, duration, category, children, failed, at, segments): TakenSpan<'_> =
            item.extract()?;

        spans.push(pb::RecordSpan {
            name,
            start,
            duration,
            category,
            children: self::spans(&children)?,
            failed,
            at,
            segments: segments
                .into_iter()
                .map(|(start, duration, label, detail)| pb::RecordSegment {
                    start,
                    duration,
                    label,
                    detail,
                })
                .collect(),
        });
    }

    Ok(spans)
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;

    #[test]
    fn the_record_follows_the_response_as_the_writer_takes_it() {
        let trace = Trace::new(Instant::now(), "iterable");
        trace.thread("muru-wsgi-0");
        trace.start_response();
        trace.observe(Some(&Outgoing::Head {
            status: 200,
            reason: String::new(),
            headers: Vec::new(),
            flush: pb::FlushPolicy::Coalesce,
        }));
        trace.observe(Some(&Outgoing::Body(Bytes::from_static(b"hello "))));
        trace.observe(Some(&Outgoing::Body(Bytes::new())));
        trace.observe(Some(&Outgoing::Body(Bytes::from_static(b"world"))));
        trace.observe(None);

        let record = trace.to_message(false, Logs::default());
        assert_eq!(record.thread, "muru-wsgi-0");
        assert_eq!(record.body_bytes, 11);
        assert_eq!(record.body_source, "iterable");
        assert_eq!(record.outcome, "completed");
        assert!(record.to_start_response <= record.to_first_byte);
        assert!(record.to_first_byte <= record.to_last_byte);
        assert!(record.to_last_byte <= record.to_close);
        assert!(record.error_phase.is_empty());
    }

    #[test]
    fn a_failure_names_its_phase_and_a_gone_client_wins() {
        let failed = Trace::new(Instant::now(), "asgi_body");
        failed.observe(Some(&Outgoing::Abort {
            error: "the application raised an exception".to_owned(),
            reason: "app_error".to_owned(),
            detail: "Traceback ...".to_owned(),
        }));
        let record = failed.to_message(false, Logs::default());
        assert_eq!(
            (record.outcome.as_str(), record.error_phase.as_str()),
            ("failed", "call")
        );
        assert_eq!(record.traceback, "Traceback ...");
        assert_eq!(record.body_source, "");

        let timed_out = Trace::new(Instant::now(), "iterable");
        timed_out.observe(Some(&Outgoing::Body(Bytes::from_static(b"x"))));
        timed_out.observe(Some(&Outgoing::Abort {
            error: String::new(),
            reason: "soft_timeout".to_owned(),
            detail: String::new(),
        }));
        let record = timed_out.to_message(false, Logs::default());
        assert_eq!(
            (record.outcome.as_str(), record.error_phase.as_str()),
            ("timeout", "iteration")
        );

        let gone = Trace::new(Instant::now(), "iterable");
        assert_eq!(
            gone.to_message(true, Logs::default()).outcome,
            "client_disconnected"
        );
    }

    #[test]
    fn what_held_the_request_up_is_on_its_record() {
        let started = Instant::now();
        let trace = Trace::new(started, "iterable");
        trace.state().thread_wait = Some(Duration::from_millis(3));
        trace.add_gil(Duration::from_millis(3), Duration::from_millis(2));
        trace.add_gil(Duration::from_millis(9), Duration::from_millis(1));
        let record = trace.to_message(false, Logs::default());
        assert!((record.thread_wait - 3.0).abs() < 1e-9);
        assert!((record.gil_wait - 3.0).abs() < 1e-9);
        assert_eq!(record.gil_waits, 2);
        assert!((record.gil_wait_first - 2.0).abs() < 1e-9);

        // Each wait is kept as when it began and how long it lasted, up
        // to the cap, past which the waits are only counted.

        let waits: Vec<(f64, f64)> = record
            .gil_wait_stretches
            .iter()
            .map(|wait| (wait.at, wait.ms))
            .collect();
        assert_eq!(waits, vec![(3.0, 2.0), (9.0, 1.0)]);

        let many = Trace::new(started, "iterable");

        for _ in 0..STRETCHES_KEPT + 5 {
            many.add_gil(Duration::ZERO, Duration::from_millis(1));
        }

        let record = many.to_message(false, Logs::default());
        assert_eq!(record.gil_waits as usize, STRETCHES_KEPT + 5);
        assert_eq!(record.gil_wait_stretches.len(), STRETCHES_KEPT);

        // A thread that took the request later counts from the worker
        // taking it.

        let later = Trace::new(started, "iterable");
        later
            .state()
            .thread_wait
            .get_or_insert(Duration::from_millis(5));
        assert!(later.to_message(false, Logs::default()).thread_wait >= 5.0);

        // Only the generations with collections in between are named.

        let gc = gc_during(
            &[(4, 1_000_000), (1, 0), (0, 0), (0, 0)],
            &[(6, 3_500_000), (1, 0), (1, 2_000_000), (0, 0)],
        );
        assert_eq!(gc.len(), 2);
        assert_eq!((gc[0].generation.as_str(), gc[0].collections), ("0", 2));
        assert!((gc[0].ms - 2.5).abs() < 1e-9);
        assert_eq!((gc[1].generation.as_str(), gc[1].collections), ("2", 1));
    }

    #[test]
    fn a_file_the_edge_sends_is_named_by_the_interface() {
        let (read, _write) = std::os::unix::net::UnixStream::pair().unwrap();
        let trace = Trace::new(Instant::now(), "iterable");
        trace.observe(Some(&Outgoing::File {
            fd: read.into(),
            offset: 0,
            length: 4096,
            more: false,
        }));
        let record = trace.to_message(false, Logs::default());
        assert_eq!(record.body_source, "file_wrapper");
        assert!(record.sent_by_edge);
        assert_eq!(record.body_bytes, 4096);
    }

    #[test]
    fn log_records_are_placed_on_the_requests_clock() {
        let trace = Trace::new(Instant::now(), "iterable");
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + 0.05;
        let logs = Logs {
            kept: vec![(
                created,
                "WARNING".to_owned(),
                "shop".to_owned(),
                "low stock".to_owned(),
            )],
            dropped: 3,
            ..Logs::default()
        };
        let record = trace.to_message(false, logs);
        assert_eq!(record.logs.len(), 1);
        assert!(
            (40.0..1000.0).contains(&record.logs[0].at),
            "{}",
            record.logs[0].at
        );
        assert_eq!(record.logs_dropped, 3);
    }
}
