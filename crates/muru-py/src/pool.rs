//! State shared by every request in a worker, and the application thread
//! pool that runs them.
//!
//! The pool is a fixed set of threads created when the worker starts and
//! kept for its whole life (design specification section 6.5). Each thread
//! attaches to the interpreter once, so it has a stable Python thread state
//! and thread-local storage that survives from one request to the next, and
//! detaches while it waits for work. Every job runs inside its own copy of
//! the thread's context variables, so values set during one request are gone
//! when the next request runs on the same thread.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::asgi::{Asgi, Channel};
use crate::cpu::{self, ThreadClock};
use crate::progress::{self, Place, Told};
use crate::queue::Queue;

/// A request the soft timeout interrupted (section 7.6).
pub struct Interrupted {
    /// The request identifier.
    pub request_id: String,
    /// The method.
    pub method: String,
    /// The path and query.
    pub path: String,
    /// Where its thread was, innermost frame first, when it could be read
    /// (section 11.7).
    pub place: Option<String>,
}

impl Interrupted {
    /// What the event says of the request, past a soft timeout of `after`.
    pub fn message(&self, after: Duration) -> String {
        let place = self
            .place
            .as_deref()
            .map(|place| format!(" at {place}"))
            .unwrap_or_default();

        format!(
            "request {} {} {} ran past the soft timeout of {}{place}",
            self.request_id,
            self.method,
            self.path,
            crate::wsgi::describe_seconds(after)
        )
    }
}

/// A request in flight past the edge's deadline for it (section 7.6),
/// which the host makes an event.
pub struct PastDeadline {
    /// The request identifier.
    pub request_id: String,
    /// The method.
    pub method: String,
    /// The path and query.
    pub path: String,
    /// How long the worker has had it, in milliseconds.
    pub age_ms: u64,
    /// Its response had begun by the deadline, so the client was not
    /// answered 504 (issue 1556).
    pub responding: bool,
}

/// A thread's whole stack as a traceback writes it, outermost first, with
/// its source lines (issue 706), keeping the innermost 64 frames.
fn thread_stack(py: Python<'_>, thread: u64) -> Option<String> {
    let frame = py
        .import("sys")
        .ok()?
        .call_method0("_current_frames")
        .ok()?
        .get_item(thread)
        .ok()?;
    let traceback = py.import("traceback").ok()?;
    let lines = traceback
        .call_method1("format_stack", (frame,))
        .ok()?
        .extract::<Vec<String>>()
        .ok()?;
    let skipped = lines.len().saturating_sub(STACK_FRAMES);
    let mut stack = String::new();

    if skipped > 0 {
        stack.push_str(&format!("  ... {skipped} outer frames not shown\n"));
    }

    for line in &lines[skipped..] {
        stack.push_str(line);
    }

    Some(stack.trim_end().to_owned())
}

/// The innermost frames a capture's stack keeps.
const STACK_FRAMES: usize = 64;

/// The innermost frames of a thread as `file line N in function`,
/// innermost first, read without opening source files.
fn thread_place(py: Python<'_>, thread: u64) -> Option<String> {
    let frame = py
        .import("sys")
        .ok()?
        .call_method0("_current_frames")
        .ok()?
        .get_item(thread)
        .ok()?;
    let traceback = py.import("traceback").ok()?;
    let walk = traceback.call_method1("walk_stack", (frame,)).ok()?;
    let options = PyDict::new(py);
    options.set_item("limit", 3).ok()?;
    options.set_item("lookup_lines", false).ok()?;
    let summary = traceback
        .getattr("StackSummary")
        .ok()?
        .call_method("extract", (walk,), Some(&options))
        .ok()?;
    let mut places = Vec::new();

    for entry in summary.try_iter().ok()? {
        let entry = entry.ok()?;
        let file: String = entry.getattr("filename").ok()?.extract().ok()?;
        let line: Option<u64> = entry.getattr("lineno").ok()?.extract().ok()?;
        let name: String = entry.getattr("name").ok()?.extract().ok()?;
        let file = std::path::Path::new(&file)
            .file_name()
            .map_or(file.clone(), |name| name.to_string_lossy().into_owned());
        places.push(format!("{file} line {} in {name}", line.unwrap_or(0)));
    }

    (!places.is_empty()).then(|| places.join(", called from "))
}

/// One request in flight, for the worker's soft timeout, the host's hard
/// timeout and inspection (sections 7.6 and 11.7).
pub struct RequestInfo {
    /// When the worker took it.
    pub started: Instant,
    /// The edge's request id.
    pub request_id: String,
    /// The method.
    pub method: String,
    /// The path, as received.
    pub path: String,
    /// When the edge gives up on it, in milliseconds since the epoch;
    /// 0 for none.
    pub deadline_unix_ms: u64,
    /// The Python thread serving it, once one has picked it up.
    pub thread: Option<u64>,
    /// That thread's native identifier, for a reader from outside.
    pub native: Option<u64>,
    /// That thread among the worker's application threads, whose index
    /// the access record has (issue 1408).
    pub on_thread: Option<Arc<AppThread>>,
    /// What the edge has been told of how far the request has got, with
    /// PROGRESS frames (section 5.5, issue 1451); none for an edge that
    /// does not take them.
    pub told: Option<Told>,
    /// The threads of the event loop's pool for synchronous code that
    /// are running the request's code now (section 6.6), by their Python
    /// identifiers: an ASGI request holds one for each `sync_to_async`
    /// or `asyncio.to_thread` call it awaits.
    pub sync: Vec<u64>,
    /// Those threads' native identifiers, for a reader from outside.
    pub sync_native: Vec<u64>,
    /// The channel of an ASGI request, whose task the soft timeout cancels.
    pub channel: Option<Py<Channel>>,
    /// Wakes a bridge call the application thread is blocked in.
    pub interrupt: Arc<Interrupt>,
    /// The soft timeout has fired for this request.
    pub timed_out: bool,
    /// Exempt from the timeouts: a streaming response or a WebSocket
    /// (section 7.6), which run as long as they need to.
    pub exempt: bool,
    /// An accepted WebSocket, which holds no slot the status counts
    /// (section 11.7).
    pub websocket: bool,
    /// The request's way out to the edge, for giving it up (section 7.6)
    /// when the host condemns the worker and the code serving it cannot
    /// be interrupted.
    pub outgoing: Option<tokio::sync::mpsc::Sender<crate::wsgi::Outgoing>>,
    /// Given up: the edge has answered the client, whatever the
    /// application thread still does.
    pub abandoned: bool,
    /// What the worker sees of the request, when the edge asked for a
    /// record of it (section 11.7).
    pub trace: Option<Arc<crate::record::Trace>>,
    /// Where the request's time goes before its response head (section
    /// 5.3), which every response head reports.
    pub timing: Arc<crate::timing::Timing>,
}

/// Which of a condemned worker's requests to give up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abandon {
    /// The oldest, which is the one past the hard timeout.
    Oldest,
    /// Every one, when the whole worker is stalled.
    All,
}

/// What an application thread waits for in a bridge call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Wait {
    /// More of the request body.
    Input = 1,
    /// Room for more of the response, which the client takes slower than
    /// the application makes it.
    Output = 2,
}

/// The soft timeout's way into a bridge call the application thread is
/// waiting in (section 7.6): a wait on the body channel or the response
/// channel races against this, so the thread returns to Python bytecode
/// at once, where the injected exception is raised.
pub struct Interrupt {
    /// What the application thread waits for in the bridge now, as a
    /// `Wait`; 0 for nothing (section 11.7).
    waiting: AtomicU8,
    fired: AtomicBool,
    /// Whether the request body stopped before its end (issue 1234).
    body_cut: AtomicBool,
    notify: tokio::sync::Notify,
    runtime: tokio::runtime::Handle,
}

impl Interrupt {
    fn new(runtime: tokio::runtime::Handle) -> Self {
        Self {
            waiting: AtomicU8::new(0),
            fired: AtomicBool::new(false),
            body_cut: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
            runtime,
        }
    }

    /// Wake every wait, now and later.
    pub fn fire(&self) {
        self.fired.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Whether the soft timeout has fired.
    pub fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    /// Record that the request body stopped before its end: the client
    /// went away or stopped sending, or the edge gave the body up. Set
    /// before the body's channel closes, so a read that finds it closed
    /// knows why.
    pub fn cut_body(&self) {
        self.body_cut.store(true, Ordering::SeqCst);
    }

    /// Whether the request body stopped before its end.
    pub fn body_cut(&self) -> bool {
        self.body_cut.load(Ordering::SeqCst)
    }

    /// What the application thread waits for in the bridge now, as
    /// inspection names it: `input` for more of the request body,
    /// `output` for room for its response, none for nothing.
    pub fn waiting(&self) -> Option<&'static str> {
        match self.waiting.load(Ordering::Relaxed) {
            1 => Some("input"),
            2 => Some("output"),
            _ => None,
        }
    }

    /// Block the calling thread on `future`, a wait for `wait`,
    /// returning None if the interrupt fires first. Called with the
    /// interpreter detached.
    pub fn block_on<F: std::future::Future>(&self, wait: Wait, future: F) -> Option<F::Output> {
        self.waiting.store(wait as u8, Ordering::Relaxed);

        let output = self.runtime.block_on(async {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if self.fired() {
                return None;
            }

            tokio::select! {
                output = future => Some(output),
                () = notified => None,
            }
        });

        self.waiting.store(0, Ordering::Relaxed);
        output
    }
}

/// A unit of work for an application thread.
pub struct Job {
    /// The request it serves, noted as being on the thread as soon as the
    /// thread takes the job, before its wait for the GIL.
    request: Option<(Arc<Shared>, u64)>,
    /// Whether the thread reads its CPU clock for the request.
    reads_cpu: bool,
    run: Box<dyn for<'py> FnOnce(Python<'py>) + Send + 'static>,
}

impl Job {
    /// A job that serves the request with this id in `shared`, for which
    /// the thread reads its CPU clock when `reads_cpu` says so.
    pub fn serving(
        shared: Arc<Shared>,
        request: u64,
        reads_cpu: bool,
        run: impl for<'py> FnOnce(Python<'py>) + Send + 'static,
    ) -> Self {
        Self {
            request: Some((shared, request)),
            reads_cpu,
            run: Box::new(run),
        }
    }

    /// The calling thread has taken the job, at `ready` by the monotonic
    /// clock. This needs no interpreter: a request that waits for the GIL
    /// behind one that never lets go of it is on its thread all the same.
    fn taken(&self, ready: u64) {
        if let Some((shared, request)) = &self.request {
            let used = self.reads_cpu.then(cpu::this_thread).flatten();

            if let Some(thread) = this_app_thread() {
                thread.usage().begin(ready, used);
            }

            shared.request_on_this_thread(*request, ready, used);
        }
    }
}

/// The names of the threads the runtime created, by Python thread
/// identifier, for inspection (section 11.7): Python's threading module
/// does not know them.
static THREAD_NAMES: Mutex<Option<HashMap<u64, String>>> = Mutex::new(None);

/// The same names by the threads' native identifiers, which is how a
/// reader from outside (PEP 768) knows threads on Linux (section 11.7).
static NATIVE_THREAD_NAMES: Mutex<Option<HashMap<u64, String>>> = Mutex::new(None);

/// Record the calling thread's name under its Python identifier and its
/// native one.
pub fn name_this_thread(name: &str) {
    // SAFETY: PyThread_get_thread_ident reads the calling thread's
    // identifier and needs no interpreter state.

    let ident = unsafe { ffi::PyThread_get_thread_ident() } as u64;

    for (map, key) in [
        (&THREAD_NAMES, ident),
        (&NATIVE_THREAD_NAMES, native_thread_id()),
    ] {
        map.lock()
            .expect("thread names poisoned")
            .get_or_insert_with(HashMap::new)
            .insert(key, name.to_owned());
    }
}

/// The calling thread's native identifier, as `threading.get_native_id()`
/// gives it.
pub fn native_thread_id() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // By its number, since glibc has a function for it only from 2.30
        // and the wheels are for 2.28 (issue 1506).
        // SAFETY: gettid takes no arguments and has no preconditions.

        (unsafe { libc::syscall(libc::SYS_gettid) }) as u64
    }

    #[cfg(target_os = "macos")]
    {
        let mut id: u64 = 0;

        // SAFETY: a null thread asks about the calling thread, and the
        // result is written to a u64 we own.

        unsafe {
            libc::pthread_threadid_np(0, &mut id);
        }

        id
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

/// The runtime's thread names by Python identifier, without the
/// interpreter.
pub fn thread_name_list() -> Vec<(u64, String)> {
    [&THREAD_NAMES, &NATIVE_THREAD_NAMES]
        .into_iter()
        .flat_map(|map| {
            map.lock()
                .expect("thread names poisoned")
                .as_ref()
                .map(|known| {
                    known
                        .iter()
                        .map(|(ident, name)| (*ident, name.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect()
}

/// A request in flight, as the bookkeeping reports it without the
/// interpreter (section 11.7).
pub struct RequestSummary {
    /// The edge's request id.
    pub request_id: String,
    /// The method.
    pub method: String,
    /// The path and query.
    pub path: String,
    /// How long it has run.
    pub elapsed_ms: u64,
    /// The Python thread serving it, once one has picked it up.
    pub thread: Option<u64>,
    /// That thread's native identifier.
    pub native: Option<u64>,
    /// The threads running its synchronous code on a pool of the event
    /// loop's (section 6.6), by Python identifier.
    pub sync: Vec<u64>,
    /// Those threads' native identifiers.
    pub sync_native: Vec<u64>,
    /// The application thread it is on, by its index among the worker's.
    pub thread_index: Option<u32>,
    /// The soft timeout has fired for it.
    pub timed_out: bool,
    /// It is exempt from the timeouts.
    pub exempt: bool,
    /// The worker gave it up: the edge has answered the client.
    pub abandoned: bool,
    /// How far its WSGI application is: `call`, `iteration` or `close`;
    /// none before the call and for an ASGI application.
    pub app_phase: Option<&'static str>,
    /// What its thread waits for in the bridge: `input` or `output`.
    pub blocked_on: Option<&'static str>,
}

/// The runtime's thread names by Python identifier, as a dict.
pub fn thread_names(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let names = PyDict::new(py);

    if let Some(known) = THREAD_NAMES.lock().expect("thread names poisoned").as_ref() {
        for (ident, name) in known {
            names.set_item(ident, name)?;
        }
    }

    Ok(names)
}

/// One mount of a release (section 6.7): its application and, for an
/// ASGI mount, the runner scheduled on the loop for each request.
#[derive(Clone)]
pub struct Mount {
    /// The application callable, shared so a request's lookup needs no
    /// interpreter.
    pub app: Arc<Py<PyAny>>,
    /// The runner, when the mount is ASGI.
    pub runner: Option<Arc<Py<PyAny>>>,
    /// The mount's own threads, when it has them: those it reserves and
    /// the most requests it runs at once.
    pub threads: Option<(usize, usize)>,
    /// An ASGI mount's own limits, when it has any: the requests it runs
    /// at once and the open WebSockets it holds, 0 for one it does not
    /// set (section 6.7). The edge holds the slots.
    pub limits: Option<(usize, usize)>,
    /// The pool of its reserved threads, for a WSGI mount that reserves
    /// any; its other requests run on the shared pool.
    pub pool: Option<Arc<Pool>>,
    /// Its requests may be handed to the other interface (section 6.14).
    pub handoff: bool,
}

/// How a request's response answers a path hint (section 4.9): its
/// mount's settings, and the encodings the edge would serve a
/// precompressed variant in.
pub struct HintContext {
    /// The mount's path hint settings.
    pub hints: Arc<crate::sendfile::Hints>,
    /// Content-coding tokens, in the edge's order.
    pub encodings: Vec<String>,
}

/// The soft timeout (section 7.6): how long a request may run before it
/// is interrupted, and the exception class raised in its thread,
/// `muru.RequestTimeout`.
pub struct SoftTimeout {
    /// How long a request may run.
    pub after: Duration,
    /// The exception class to raise.
    pub error: Py<PyAny>,
}

/// State shared by every request handled by this worker.
pub struct Shared {
    /// The default mount's application callable, at /, shared so a
    /// request's lookup needs no interpreter.
    pub app: Arc<Py<PyAny>>,
    /// The named mounts (section 6.7), by name.
    pub mounts: HashMap<String, Mount>,
    /// The `wsgi.errors` stream (sys.stderr at start-up).
    pub errors: Py<PyAny>,
    /// Application threads, which is also the slot count announced in HELLO.
    pub threads: usize,
    /// wsgi.multiprocess: False only for single-process development runs (section 6.5).
    pub multiprocess: bool,
    /// The event loop side, when the application is ASGI (section 6.6).
    pub asgi: Option<Asgi>,
    /// The application thread pool.
    pub pool: Pool,
    /// The soft timeout (section 7.6), when one is set.
    pub soft_timeout: Option<SoftTimeout>,
    /// How long the event loop may go without beating before the host
    /// is told it has stalled (section 7.6); none without a loop.
    pub loop_stall: Option<std::time::Duration>,
    /// How long no thread may manage to attach to the interpreter before
    /// the host is told it has stalled (section 7.6); none turns the
    /// check off.
    pub gil_stall: Option<std::time::Duration>,
    /// The gRPC methods the mounts registered (section 6.13), for HELLO.
    pub grpc_methods: Vec<muru_proto::worker::v1::GrpcMethod>,
    /// The default mount's requests may be handed to the other
    /// interface (section 6.14).
    pub handoff: bool,
    /// The worker's index within its group, for HELLO.
    pub worker: u32,
    /// Each mount's path hint settings (section 4.9), by name, the
    /// default mount's under `""`.
    pub sendfile: HashMap<String, Arc<crate::sendfile::Hints>>,
    in_flight: AtomicU32,
    total: AtomicU64,
    next_id: AtomicU64,
    /// Section 6.6: for each pool synchronous code runs on, in the
    /// order of `SYNC_POOLS`, the threads running a call now, whether
    /// for a request in flight, one that has since ended, or nothing a
    /// request asked for, and the threads the pool has, 0 for a pool the
    /// worker does not have.
    sync_busy: [AtomicU32; SYNC_POOLS.len()],
    sync_threads: [AtomicU32; SYNC_POOLS.len()],
    /// The requests in flight, by id, for the timeouts (section 7.6)
    /// and for inspection (section 11.7).
    active: Mutex<HashMap<u64, RequestInfo>>,
    /// Set when the worker closes its open WebSockets on its way to
    /// stopping (section 5.6).
    draining: tokio::sync::watch::Sender<bool>,
    /// Set when the worker is told to stop (section 5.3, issue 986): a
    /// link connection takes no request from then on, and tells the
    /// edge so. The flag is what a connection decides by, and the
    /// channel wakes those waiting for a request.
    link_stopping: AtomicBool,
    link_stopped: tokio::sync::watch::Sender<bool>,
    /// The link connections open, and those that have a request's first
    /// bytes and have not yet finished with it.
    link_open: AtomicU32,
    link_busy: AtomicU32,
    /// The task that tells the edge how far requests have got (section
    /// 5.5) found none in flight, or an edge that is not told, and waits
    /// for the next request, and what wakes it. The flag changes only
    /// under the lock of `active`.
    teller_idle: AtomicBool,
    teller_wake: tokio::sync::Notify,
}

/// Counts a link connection as open, or as busy with a request, until it
/// is dropped.
pub struct LinkCount<'a>(&'a AtomicU32);

impl Drop for LinkCount<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Shared {
    /// Create the shared state for one worker, starting its thread pool.
    pub fn new(
        app: Py<PyAny>,
        mounts: HashMap<String, Mount>,
        errors: Py<PyAny>,
        threads: usize,
        multiprocess: bool,
        asgi: Option<Asgi>,
        soft_timeout: Option<SoftTimeout>,
    ) -> std::io::Result<Self> {
        let threads = threads.max(1);
        Ok(Self {
            app: Arc::new(app),
            mounts,
            errors,
            threads,
            multiprocess,
            asgi,
            pool: Pool::start("muru-app", threads)?,
            soft_timeout,
            loop_stall: None,
            gil_stall: None,
            grpc_methods: Vec::new(),
            handoff: false,
            worker: 0,
            sendfile: HashMap::new(),
            in_flight: AtomicU32::new(0),
            total: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
            sync_busy: [const { AtomicU32::new(0) }; SYNC_POOLS.len()],
            sync_threads: [const { AtomicU32::new(0) }; SYNC_POOLS.len()],
            active: Mutex::new(HashMap::new()),
            draining: tokio::sync::watch::channel(false).0,
            link_stopping: AtomicBool::new(false),
            link_stopped: tokio::sync::watch::channel(false).0,
            link_open: AtomicU32::new(0),
            link_busy: AtomicU32::new(0),
            teller_idle: AtomicBool::new(false),
            teller_wake: tokio::sync::Notify::new(),
        })
    }

    /// The worker is stopping: no link connection takes a request from
    /// here on.
    pub fn stop_link(&self) {
        self.link_stopping.store(true, Ordering::SeqCst);
        self.link_stopped.send_replace(true);
    }

    /// Whether the worker has been told to stop.
    pub fn link_stopping(&self) -> bool {
        self.link_stopping.load(Ordering::SeqCst)
    }

    /// Becomes true when the worker is told to stop, for a link
    /// connection waiting for a request.
    pub fn link_stopped(&self) -> tokio::sync::watch::Receiver<bool> {
        self.link_stopped.subscribe()
    }

    /// Count a link connection as open until the count is dropped.
    pub fn link_opened(&self) -> LinkCount<'_> {
        self.link_open.fetch_add(1, Ordering::SeqCst);
        LinkCount(&self.link_open)
    }

    /// Count a link connection as busy with a request, from the
    /// request's first bytes, until the count is dropped. The caller
    /// looks at `link_stopping` after this and not before, so a worker
    /// that stops sees the request counted or the connection sees the
    /// stop.
    pub fn link_busied(&self) -> LinkCount<'_> {
        self.link_busy.fetch_add(1, Ordering::SeqCst);
        LinkCount(&self.link_busy)
    }

    /// The link connections open.
    pub fn link_open(&self) -> u32 {
        self.link_open.load(Ordering::SeqCst)
    }

    /// The link connections that are busy with a request.
    pub fn link_busy(&self) -> u32 {
        self.link_busy.load(Ordering::SeqCst)
    }

    /// Whether the worker is closing its WebSockets to stop, for each
    /// open WebSocket to watch.
    pub fn draining(&self) -> tokio::sync::watch::Receiver<bool> {
        self.draining.subscribe()
    }

    /// Close every open WebSocket with 1001: the worker is stopping.
    pub fn close_websockets(&self) {
        self.draining.send_replace(true);
    }

    /// How the response to a request answers a path hint (section 4.9):
    /// its mount's settings, none refusing every hint, and the encodings
    /// its head says the edge would serve a variant in.
    pub fn hint_context(&self, head: &muru_proto::worker::v1::RequestHead) -> HintContext {
        HintContext {
            hints: self.sendfile.get(&head.mount).cloned().unwrap_or_default(),
            encodings: head.precompressed.clone(),
        }
    }

    /// The application a request head names: the default mount for an
    /// empty name, else the mount of that name. This runs on a link
    /// thread, so it must not attach to the interpreter: a request stuck
    /// in C code holding the GIL would block the thread, and with it the
    /// runtime's timers and every other connection (section 7.6).
    pub fn mount(&self, name: &str) -> Option<Mount> {
        if name.is_empty() {
            return Some(Mount {
                app: Arc::clone(&self.app),
                runner: self.asgi.as_ref().and_then(|asgi| asgi.runner.clone()),
                threads: None,
                limits: None,
                pool: None,
                handoff: self.handoff,
            });
        }

        self.mounts.get(name).cloned()
    }

    /// wsgi.multithread for a request to the mount (section 6.5): whether
    /// the pool serving it has more than one thread.
    pub fn multithread(&self, mount: &str) -> bool {
        match self.mounts.get(mount).and_then(|mount| mount.threads) {
            Some((_, max)) => max > 1,
            None => self.threads > 1,
        }
    }

    /// The named mounts that take WebSocket upgrades as websocket
    /// requests, for HELLO: an ASGI mount, and a WSGI mount that may
    /// hand its requests to ASGI (section 6.14). None without a loop.
    pub fn websocket_mounts(&self) -> Vec<String> {
        if self.asgi.is_none() {
            return Vec::new();
        }

        let mut names: Vec<String> = self
            .mounts
            .iter()
            .filter(|(_, mount)| mount.runner.is_some() || mount.handoff)
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }

    /// Every named mount, for HELLO (sections 5.1 and 6.7): the side it
    /// runs on, which is the count its requests are held against at the
    /// edge, and its own threads and limits when it has them, all 0 for
    /// one that shares its side's count. An ASGI mount's threads are
    /// those its handoffs to WSGI run on (section 6.14).
    pub fn mount_pools(&self) -> Vec<muru_proto::worker::v1::MountPool> {
        let clamp = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);

        let mut pools: Vec<_> = self
            .mounts
            .iter()
            .map(|(name, mount)| {
                let handoff_threads = match (mount.handoff, &mount.runner, mount.threads) {
                    (true, Some(_), Some((threads, _))) => threads,
                    _ => 0,
                };

                let own = mount.threads.filter(|_| handoff_threads == 0);

                let (reserved, max, connections) = match (own, mount.limits) {
                    (Some((reserved, max)), _) => (reserved, max, 0),
                    (None, Some((concurrency, connections))) => {
                        (concurrency, concurrency, connections)
                    }
                    (None, None) => (0, 0, 0),
                };

                muru_proto::worker::v1::MountPool {
                    mount: name.clone(),
                    reserved: clamp(reserved),
                    max: clamp(max),
                    connections: clamp(connections),
                    handoff_threads: clamp(handoff_threads),
                    on_loop: mount.runner.is_some(),
                }
            })
            .collect();
        pools.sort_by(|a, b| a.mount.cmp(&b.mount));
        pools
    }

    /// Whether anything the worker serves runs on the shared thread pool
    /// (section 6.7), which is when HELLO declares its threads: a WSGI
    /// default mount, a WSGI mount without threads of its own or that
    /// borrows, or an ASGI application that hands requests to WSGI
    /// (section 6.14) without threads of its own for them.
    pub fn uses_threads(&self) -> bool {
        let default_on_loop = self.asgi.as_ref().is_some_and(|asgi| asgi.runner.is_some());

        if !default_on_loop || self.handoff {
            return true;
        }

        self.mounts
            .values()
            .any(|mount| match (&mount.runner, mount.threads) {
                (None, None) => true,
                (None, Some((reserved, max))) => reserved < max,
                (Some(_), None) => mount.handoff,
                (Some(_), Some(_)) => false,
            })
    }

    /// Close the shared pool and the mounts' own: they take no new job and
    /// finish those queued.
    pub fn close_pools(&self) {
        self.pool.close();

        for mount in self.mounts.values() {
            if let Some(pool) = &mount.pool {
                pool.close();
            }
        }
    }

    /// Wait for the pools' threads to end, until `deadline`. A thread still
    /// running a request then is left to end with the process.
    pub fn join_pools(&self, deadline: Instant) {
        if let Some(asgi) = &self.asgi {
            asgi.starts.stop(deadline);
        }

        self.pool.join(deadline);

        for mount in self.mounts.values() {
            if let Some(pool) = &mount.pool {
                pool.join(deadline);
            }
        }
    }

    /// Count a request as started, returning its id for when it finishes,
    /// the interrupt its bridge waits race against, and its timing, whose
    /// first mark is this moment. Called on the link runtime, as soon as
    /// the request head is decoded. `progress` is whether the edge it
    /// came from takes PROGRESS frames.
    pub fn request_started(
        &self,
        head: &muru_proto::worker::v1::RequestHead,
        progress: bool,
    ) -> (u64, Arc<Interrupt>, Arc<crate::timing::Timing>) {
        let timing = Arc::new(crate::timing::Timing::decoded(
            head.dispatched_mono_ns,
            !head.no_cpu,
        ));
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(1, Ordering::Relaxed);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let interrupt = Arc::new(Interrupt::new(tokio::runtime::Handle::current()));
        let mut active = self.active.lock().expect("active requests poisoned");

        if self.teller_idle.load(Ordering::Relaxed) {
            self.teller_idle.store(false, Ordering::Relaxed);
            self.teller_wake.notify_one();
        }

        active.insert(
            id,
            RequestInfo {
                started: Instant::now(),
                request_id: head.request_id.clone(),
                method: head.method.clone(),
                deadline_unix_ms: head.deadline_unix_ms,
                path: if head.query.is_empty() {
                    String::from_utf8_lossy(&head.raw_path).into_owned()
                } else {
                    format!(
                        "{}?{}",
                        String::from_utf8_lossy(&head.raw_path),
                        String::from_utf8_lossy(&head.query)
                    )
                },
                thread: None,
                native: None,
                on_thread: None,
                told: progress.then(Told::default),
                sync: Vec::new(),
                sync_native: Vec::new(),
                channel: None,
                interrupt: Arc::clone(&interrupt),
                timed_out: false,
                exempt: false,
                websocket: false,
                outgoing: None,
                abandoned: false,
                trace: head
                    .record
                    .then(|| Arc::new(crate::record::Trace::new(Instant::now(), "iterable"))),
                timing: Arc::clone(&timing),
            },
        );
        drop(active);
        (id, interrupt, timing)
    }

    /// A request's timing (section 5.3); none once it has finished.
    pub fn request_timing(&self, id: u64) -> Option<Arc<crate::timing::Timing>> {
        self.active
            .lock()
            .expect("active requests poisoned")
            .get(&id)
            .map(|info| Arc::clone(&info.timing))
    }

    /// A request's record, when the edge asked for one, and its timing,
    /// read together.
    pub fn request_marks(
        &self,
        id: u64,
    ) -> (
        Option<Arc<crate::record::Trace>>,
        Option<Arc<crate::timing::Timing>>,
    ) {
        let active = self.active.lock().expect("active requests poisoned");

        match active.get(&id) {
            Some(info) => (info.trace.clone(), Some(Arc::clone(&info.timing))),
            None => (None, None),
        }
    }

    /// What the worker sees of a request the edge asked for a record of
    /// (section 11.7); none for any other.
    pub fn request_trace(&self, id: u64) -> Option<Arc<crate::record::Trace>> {
        self.active
            .lock()
            .expect("active requests poisoned")
            .get(&id)
            .and_then(|info| info.trace.clone())
    }

    /// Note a request's channel to the edge, for giving it up.
    pub fn request_outgoing(
        &self,
        id: u64,
        outgoing: tokio::sync::mpsc::Sender<crate::wsgi::Outgoing>,
    ) {
        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .get_mut(&id)
        {
            info.outgoing = Some(outgoing);
        }
    }

    /// Give up requests the host has condemned the worker over (section
    /// 7.6): each is ended towards the edge with the reason, so the client
    /// is answered now rather than when the worker is finally killed, and
    /// its application thread's output is dropped. This needs no
    /// interpreter, which the stuck code may hold. Returns the request ids
    /// given up.
    pub fn abandon(&self, which: Abandon, error: &str, reason: &str) -> Vec<String> {
        let mut active = self.active.lock().expect("active requests poisoned");

        let candidates: Vec<u64> = match which {
            Abandon::All => active
                .iter()
                .filter(|(_, info)| !info.exempt && !info.abandoned)
                .map(|(id, _)| *id)
                .collect(),
            Abandon::Oldest => active
                .iter()
                .filter(|(_, info)| !info.exempt && !info.abandoned)
                .min_by_key(|(_, info)| info.started)
                .map(|(id, _)| vec![*id])
                .unwrap_or_default(),
        };

        let mut given_up = Vec::new();

        for id in candidates {
            let Some(info) = active.get_mut(&id) else {
                continue;
            };
            let Some(outgoing) = &info.outgoing else {
                continue;
            };

            // Section 5.3: the response ends here for its thread, which
            // may never read its own clock again.

            if let Some(thread) = &info.on_thread {
                info.timing.cpu_read(|| thread.clock.read());
            }

            let abort = crate::wsgi::Outgoing::Abort {
                error: error.to_owned(),
                reason: reason.to_owned(),
                detail: String::new(),
            };

            if outgoing.try_send(abort).is_ok() {
                info.abandoned = true;
                given_up.push(info.request_id.clone());
            }
        }

        given_up
    }

    /// Note the channel of an ASGI request, for the soft timeout.
    pub fn request_channel(&self, id: u64, channel: Py<Channel>) {
        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .get_mut(&id)
        {
            info.channel = Some(channel);
        }
    }

    /// Exempt a request from the timeouts: its response streams, or it
    /// is a WebSocket (section 7.6).
    pub fn request_exempt(&self, id: u64) {
        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .get_mut(&id)
        {
            info.exempt = true;
        }
    }

    /// Note that a request became a WebSocket: exempt from the timeouts,
    /// and not a slot the status counts (section 11.7), since an open
    /// socket may stay for hours.
    pub fn request_websocket(&self, id: u64) {
        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .get_mut(&id)
        {
            info.exempt = true;
            info.websocket = true;
        }
    }

    /// Exempt the request a thread serves from the timeouts, while a
    /// debugger holds it (section 11.7). Returns whether the thread was
    /// serving one.
    pub fn exempt_thread(&self, thread: u64) -> bool {
        let mut active = self.active.lock().expect("active requests poisoned");

        let Some(info) = active.values_mut().find(|info| info.thread == Some(thread)) else {
            return false;
        };

        info.exempt = true;
        true
    }

    /// Tell the edge that a debugger holds the request a thread serves
    /// at a breakpoint (section 5.5), so the edge stops its deadline's
    /// clock. Returns the request's id, for letting it go, or none when
    /// the thread serves no request of its own, as on the event loop.
    pub fn hold_thread(&self, thread: u64) -> Option<String> {
        let active = self.active.lock().expect("active requests poisoned");
        let info = active.values().find(|info| info.thread == Some(thread))?;

        if let Some(outgoing) = &info.outgoing {
            let _ = outgoing.try_send(crate::wsgi::Outgoing::Hold { held: true });
        }

        Some(info.request_id.clone())
    }

    /// Tell the edge that the debugger has let the request go, when it
    /// is still in flight: its deadline's clock runs again.
    pub fn release_request(&self, request_id: &str) {
        let active = self.active.lock().expect("active requests poisoned");

        if let Some(outgoing) = active
            .values()
            .find(|info| info.request_id == request_id)
            .and_then(|info| info.outgoing.as_ref())
        {
            let _ = outgoing.try_send(crate::wsgi::Outgoing::Hold { held: false });
        }
    }

    /// Interrupt every request past the soft timeout that has not been
    /// interrupted yet (section 7.6): a WSGI request gets the timeout
    /// exception injected into its thread and its bridge waits woken, an
    /// ASGI request has its task cancelled. Returns what was interrupted,
    /// for the log and the event.
    pub fn interrupt_overdue(&self, py: Python<'_>) -> Vec<Interrupted> {
        let Some(timeout) = self.soft_timeout.as_ref() else {
            return Vec::new();
        };
        let now = Instant::now();
        let mut interrupted = Vec::new();
        let mut channels = Vec::new();

        // Section 11.7: where each overdue thread is, taken first, before
        // the exception unwinds it, and without the lock, since reading a
        // stack runs Python.

        let overdue: Vec<(u64, u64)> = self
            .active
            .lock()
            .expect("active requests poisoned")
            .iter()
            .filter(|(_, info)| {
                !info.timed_out
                    && !info.exempt
                    && now.saturating_duration_since(info.started) >= timeout.after
            })
            .filter_map(|(id, info)| info.thread.map(|thread| (*id, thread)))
            .collect();
        let places: HashMap<u64, String> = overdue
            .iter()
            .filter_map(|&(id, thread)| thread_place(py, thread).map(|place| (id, place)))
            .collect();

        // The whole stack, for the record of a request the edge asked for
        // one of (issue 706).

        let recorded: HashSet<u64> = self
            .active
            .lock()
            .expect("active requests poisoned")
            .iter()
            .filter(|(_, info)| info.trace.is_some())
            .map(|(id, _)| *id)
            .collect();
        let stacks: HashMap<u64, String> = overdue
            .iter()
            .filter(|(id, _)| recorded.contains(id))
            .filter_map(|&(id, thread)| thread_stack(py, thread).map(|stack| (id, stack)))
            .collect();

        // The injection happens under the lock, so a request that ends
        // meanwhile clears it under the same lock (see request_finished).
        // PyThreadState_SetAsyncExc never releases the interpreter, so
        // holding the lock while attached cannot deadlock.

        let mut active = self.active.lock().expect("active requests poisoned");

        for (id, info) in active.iter_mut() {
            if info.timed_out
                || info.exempt
                || now.saturating_duration_since(info.started) < timeout.after
            {
                continue;
            }

            info.timed_out = true;
            let request = Interrupted {
                request_id: info.request_id.clone(),
                method: info.method.clone(),
                path: info.path.clone(),
                place: places.get(id).cloned(),
            };

            // Issue 706: the request's record takes the event and the
            // stack before the interruption can end the request, since
            // the worker sends the record with the request's end.

            if let Some(trace) = &info.trace {
                trace.capture(
                    "request.soft_timeout",
                    &request.message(timeout.after),
                    stacks.get(id).cloned().unwrap_or_default(),
                );
            }

            interrupted.push(request);

            if let Some(channel) = &info.channel {
                channels.push(channel.clone_ref(py));
                continue;
            }

            if let Some(thread) = info.thread {
                // SAFETY: called with the interpreter attached; the thread
                // identifier came from PyThread_get_thread_ident on the
                // serving thread, and the exception is a class the host
                // handed over, kept alive by `timeout_error`.

                unsafe {
                    ffi::PyThreadState_SetAsyncExc(
                        thread as std::os::raw::c_long,
                        timeout.error.as_ptr(),
                    );
                }
            }

            info.interrupt.fire();
        }

        drop(active);

        // Cancelling a task calls into the loop, which may let go of the
        // interpreter, so it happens with the lock released.

        for channel in channels {
            channel.get().cancel(py);
        }

        interrupted
    }

    /// A WSGI request has been handed to the event loop (section 6.14):
    /// it is served by its channel's task now, not by the calling thread,
    /// so the soft timeout cancels the task, and a timeout exception
    /// already injected into the thread is withdrawn.
    pub fn request_handed_to_loop(&self, id: u64, channel: Py<Channel>) {
        let mut active = self.active.lock().expect("active requests poisoned");

        let Some(info) = active.get_mut(&id) else {
            return;
        };

        if info.timed_out
            && let Some(thread) = info.thread
        {
            // SAFETY: called on the request's own thread, attached, as
            // the handoff runs there; a null exception withdraws one.

            unsafe {
                if ffi::PyThread_get_thread_ident() as u64 == thread {
                    ffi::PyThreadState_SetAsyncExc(
                        thread as std::os::raw::c_long,
                        std::ptr::null_mut(),
                    );
                }
            }
        }

        // What it has used of its thread is read before it leaves it.

        info.timing.cpu_read(cpu::this_thread);
        info.thread = None;
        info.native = None;
        info.on_thread = None;
        info.channel = Some(channel);
    }

    /// An ASGI request has been handed to the thread pool (section 6.14):
    /// the soft timeout interrupts the thread that picks it up, not the
    /// task.
    pub fn request_handed_to_thread(&self, id: u64) {
        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .get_mut(&id)
        {
            info.channel = None;
        }
    }

    /// Section 6.6: a pool synchronous code runs on has `threads`
    /// threads, and `busy` of them are running a call when the pool is
    /// one the runtime samples and not one whose calls it is told of.
    /// Unknown pools are ignored.
    pub fn sync_pool(&self, pool: usize, threads: u32, busy: Option<u32>) {
        let (Some(size), Some(count)) = (self.sync_threads.get(pool), self.sync_busy.get(pool))
        else {
            return;
        };

        size.store(threads, Ordering::Relaxed);

        if let Some(busy) = busy {
            count.store(busy, Ordering::Relaxed);
        }
    }

    /// Section 6.6: the calling thread, one of a pool for synchronous
    /// code, has started a call. It is counted as busy in its pool, and
    /// recorded against the request in flight with the edge's id
    /// `request_id`, when the call was made in one.
    pub fn sync_entered(&self, request_id: Option<&str>, pool: usize) {
        if let Some(busy) = self.sync_busy.get(pool) {
            busy.fetch_add(1, Ordering::Relaxed);
        }

        let Some(request_id) = request_id else {
            return;
        };

        // SAFETY: PyThread_get_thread_ident reads the calling thread's
        // identifier and needs no interpreter state.

        let thread = unsafe { ffi::PyThread_get_thread_ident() } as u64;

        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .values_mut()
            .find(|info| info.request_id == request_id)
        {
            info.sync.push(thread);
            info.sync_native.push(native_thread_id());
        }
    }

    /// The calling thread has finished the call `sync_entered` was told
    /// of, for a request that may have ended meanwhile.
    pub fn sync_left(&self, request_id: Option<&str>, pool: usize) {
        // Never below nothing: a call that began before the worker
        // counted them is not one it counted.

        if let Some(count) = self.sync_busy.get(pool) {
            let mut busy = count.load(Ordering::Relaxed);

            while busy > 0 {
                match count.compare_exchange_weak(
                    busy,
                    busy - 1,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(now) => busy = now,
                }
            }
        }

        let Some(request_id) = request_id else {
            return;
        };

        // SAFETY: as in `sync_entered`.

        let thread = unsafe { ffi::PyThread_get_thread_ident() } as u64;

        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .values_mut()
            .find(|info| info.request_id == request_id)
            && let Some(index) = info.sync.iter().position(|held| *held == thread)
        {
            // The two lists are filled and emptied together, so a
            // thread has the same place in both.

            info.sync.swap_remove(index);
            info.sync_native.swap_remove(index);
        }
    }

    /// Note which Python thread serves a request, from `ready` by the
    /// monotonic clock: the calling one, which need not be attached to
    /// the interpreter and has used `used` of its CPU clock.
    pub fn request_on_this_thread(&self, id: u64, ready: u64, used: Option<u64>) {
        // SAFETY: PyThread_get_thread_ident reads the calling thread's
        // identifier and needs no interpreter state.

        let thread = unsafe { ffi::PyThread_get_thread_ident() };

        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .get_mut(&id)
        {
            info.thread = Some(thread as u64);
            info.native = Some(native_thread_id());
            info.on_thread = this_app_thread();
            info.timing.taken(ready);
            info.timing.cpu_from(used);
        }
    }

    /// The calling thread is done with a request it took, which another
    /// thread finishes, or ended without serving it: it is on none. A
    /// timeout exception injected as the request ended, which nothing
    /// raised, is withdrawn, or the thread's next request would have it.
    /// Called attached to the interpreter.
    pub fn request_off_thread(&self, id: u64) {
        if let Some(info) = self
            .active
            .lock()
            .expect("active requests poisoned")
            .get_mut(&id)
        {
            if info.timed_out
                && let Some(thread) = info.thread
            {
                // SAFETY: called on the request's own thread, attached; a
                // null exception withdraws a pending one.

                unsafe {
                    ffi::PyThreadState_SetAsyncExc(
                        thread as std::os::raw::c_long,
                        std::ptr::null_mut(),
                    );
                }
            }

            info.thread = None;
            info.native = None;
            info.on_thread = None;
        }
    }

    /// Tell the edge how far the requests in flight have got, for as long
    /// as the worker serves (section 5.5, issue 1451), on the schedule
    /// `progress` keeps for each. It runs on the link's runtime and never
    /// needs the interpreter, so a request that holds the GIL is told of
    /// like any other. One look over the requests serves them all: at most
    /// forty a second while one is held up before its application starts,
    /// at most five while none is and none is near its time, and none
    /// while the worker is idle.
    pub async fn tell_progress(self: Arc<Self>) {
        loop {
            match self.tell_progress_due(muru_proto::clock::monotonic_ns()) {
                Some(wait) => tokio::time::sleep(wait).await,
                None => {
                    self.teller_wake.notified().await;
                    tokio::time::sleep(progress::FIRST).await;
                }
            }
        }
    }

    /// Tell the edge of the requests due to be told of at `now`, by the
    /// monotonic clock, and return how long until the next look, or none
    /// when there is nothing to look for and the next request is to wake
    /// the task.
    fn tell_progress_due(&self, now: u64) -> Option<Duration> {
        let mut active = self.active.lock().expect("active requests poisoned");

        let mut next = None;

        for info in active.values_mut() {
            let Some(told) = &mut info.told else {
                continue;
            };

            next = next.or(Some(progress::FIRST));

            if info.abandoned {
                continue;
            }

            let age = info.timing.age(now);
            let place = Place {
                stage: info.timing.stage(),
                thread: info.on_thread.as_ref().map(|thread| thread.index),
            };
            let headed = info.timing.head_produced();

            if told.due(age, place, headed) == Some(Duration::ZERO)
                && let Some(outgoing) = &info.outgoing
                && info.timing.tell()
            {
                // The thread cannot leave the request, and so not take
                // another, while the lock is held.

                if let Some(thread) = &info.on_thread {
                    info.timing.cpu_read(|| thread.clock.read());
                }

                // Sent under the lock, so a request handed to the event
                // loop, which takes the lock before it says so to the
                // edge, is never said to be on its thread after that. A
                // full channel has a response on its way; the request is
                // tried again at a later look.

                let progress = info.timing.progress(place, now);

                if outgoing
                    .try_send(crate::wsgi::Outgoing::Progress(Box::new(progress)))
                    .is_ok()
                {
                    told.told(age, place);
                } else {
                    info.timing.told();
                }
            }

            if let Some(due) = told.due(age, place, headed)
                && !due.is_zero()
            {
                next = next.min(Some(due));
            }
        }

        if next.is_none() {
            self.teller_idle.store(true, Ordering::Relaxed);
        }

        next.map(|next| next.max(progress::SPACING))
    }

    /// The requests in flight as Python dicts, for inspection: the
    /// request id, method, path, elapsed milliseconds and the thread
    /// serving it.
    pub fn active_requests<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(py);
        let now = Instant::now();

        for info in self
            .active
            .lock()
            .expect("active requests poisoned")
            .values()
        {
            let item = PyDict::new(py);
            item.set_item("request_id", &info.request_id)?;
            item.set_item("method", &info.method)?;
            item.set_item("path", &info.path)?;
            item.set_item(
                "elapsed_ms",
                now.saturating_duration_since(info.started).as_millis() as u64,
            )?;
            item.set_item("thread", info.thread)?;
            item.set_item("sync_threads", info.sync.clone())?;
            list.append(item)?;
        }

        Ok(list)
    }

    /// The requests in flight, read without the interpreter.
    pub fn active_summary(&self) -> Vec<RequestSummary> {
        let now = Instant::now();
        self.active
            .lock()
            .expect("active requests poisoned")
            .values()
            .map(|info| RequestSummary {
                request_id: info.request_id.clone(),
                method: info.method.clone(),
                path: info.path.clone(),
                elapsed_ms: now.saturating_duration_since(info.started).as_millis() as u64,
                thread: info.thread,
                native: info.native,
                sync: info.sync.clone(),
                sync_native: info.sync_native.clone(),
                thread_index: info.on_thread.as_ref().map(|thread| thread.index),
                timed_out: info.timed_out,
                exempt: info.exempt,
                abandoned: info.abandoned,
                app_phase: info.thread.and_then(|_| info.timing.phase()),
                blocked_on: info.interrupt.waiting(),
            })
            .collect()
    }

    /// Count a request as finished. For a WSGI request this runs on its
    /// thread, attached, so a timeout exception injected but not yet
    /// raised is withdrawn here, before the thread serves anything else.
    pub fn request_finished(&self, id: u64) {
        self.in_flight.fetch_sub(1, Ordering::Relaxed);
        let mut active = self.active.lock().expect("active requests poisoned");
        let info = active.remove(&id);

        if let Some(info) = info
            && info.timed_out
            && info.channel.is_none()
            && let Some(thread) = info.thread
        {
            // SAFETY: PyThread_get_thread_ident reads the calling thread's
            // identifier; the calling thread is the one that served the
            // request and is attached to the interpreter, as the WSGI
            // bridge guarantees, and a null exception withdraws a pending
            // one.

            unsafe {
                if ffi::PyThread_get_thread_ident() as u64 == thread {
                    ffi::PyThreadState_SetAsyncExc(
                        thread as std::os::raw::c_long,
                        std::ptr::null_mut(),
                    );
                }
            }
        }
    }

    /// Requests started and not yet finished.
    pub fn in_flight(&self) -> u32 {
        self.in_flight.load(Ordering::Relaxed)
    }

    /// Requests started since the worker began.
    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    /// How long the longest-running request in flight has been running,
    /// in milliseconds, for the host's hard timeout; zero with none in
    /// flight. Streaming responses and WebSockets do not count.
    pub fn oldest_ms(&self) -> u64 {
        let now = Instant::now();
        self.active
            .lock()
            .expect("active requests poisoned")
            .values()
            .filter(|info| !info.exempt)
            .map(|info| now.saturating_duration_since(info.started).as_millis() as u64)
            .max()
            .unwrap_or(0)
    }

    /// The requests in flight past their deadline, at most `limit`, the
    /// oldest first (section 7.6). The code serving each goes on, so the
    /// host raises an event for it. The edge has answered it with a 504,
    /// unless its response had begun by then. Responses that are flushed
    /// piece by piece and WebSockets, which may last, are left out.
    pub fn past_deadline(&self, limit: usize) -> Vec<PastDeadline> {
        let now = Instant::now();
        let now_ns = muru_proto::clock::monotonic_ns();
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);

        let mut overdue: Vec<PastDeadline> = self
            .active
            .lock()
            .expect("active requests poisoned")
            .values()
            .filter(|info| {
                !info.exempt
                    && !info.websocket
                    && info.deadline_unix_ms != 0
                    && now_unix_ms >= info.deadline_unix_ms
            })
            .map(|info| {
                let past_ms = now_unix_ms - info.deadline_unix_ms;
                let deadline = now_ns.saturating_sub(past_ms.saturating_mul(1_000_000));

                PastDeadline {
                    request_id: info.request_id.clone(),
                    method: info.method.clone(),
                    path: info.path.clone(),
                    age_ms: now.saturating_duration_since(info.started).as_millis() as u64,
                    responding: info.timing.head_at().is_some_and(|head| head < deadline),
                }
            })
            .collect();

        overdue.sort_by_key(|request| std::cmp::Reverse(request.age_ms));
        overdue.truncate(limit);
        overdue
    }

    /// What each side of the worker holds now (section 11.7): the
    /// application threads, when requests run on them, and the event
    /// loop, when there is one. A request holds a thread from the moment
    /// a pool thread picks it up, whatever the timeouts make of it, so
    /// one held at `breakpoint()` or streaming its response counts; a
    /// request holds the loop while its channel serves it, except an
    /// accepted WebSocket, which may stay for hours. Synchronous code
    /// (section 6.6) is a side of its own: of the pools it runs on, the
    /// fullest one's threads running a call, and the oldest request
    /// whose code a thread of a pool runs.
    pub fn sides(&self) -> Sides {
        let default_is_asgi = self.asgi.as_ref().is_some_and(|asgi| asgi.runner.is_some());
        let has_threads = !default_is_asgi
            || self.handoff
            || self
                .mounts
                .values()
                .any(|mount| mount.runner.is_none() || mount.handoff);
        let reserved: usize = self
            .mounts
            .values()
            .filter(|mount| mount.pool.is_some())
            .map(|mount| mount.threads.map_or(0, |(reserved, _)| reserved))
            .sum();
        let now = Instant::now();
        let mut threads = has_threads.then(|| Side::of(self.threads + reserved));
        let mut event_loop = self.asgi.as_ref().map(|asgi| Side::of(asgi.concurrency));
        let sync_pools = self.sync_pools();
        let mut sync = fullest(&sync_pools).map(|(busy, of)| Side {
            busy,
            of,
            oldest_ms: 0,
        });

        for info in self
            .active
            .lock()
            .expect("active requests poisoned")
            .values()
        {
            let elapsed = now.saturating_duration_since(info.started).as_millis() as u64;

            if !info.sync.is_empty()
                && let Some(side) = sync.as_mut()
            {
                side.oldest_ms = side.oldest_ms.max(elapsed);
            }

            if info.thread.is_some() {
                if let Some(side) = threads.as_mut() {
                    side.hold(elapsed);
                }
            } else if info.channel.is_some()
                && !info.websocket
                && let Some(side) = event_loop.as_mut()
            {
                side.hold(elapsed);
            }
        }

        Sides {
            threads,
            event_loop,
            sync,
            sync_pools,
        }
    }

    /// Section 6.6: the pools synchronous code runs on, in the order of
    /// `SYNC_POOLS`, each as its threads running a call and the threads
    /// it has; none for a pool the worker does not have. The loop's own
    /// pool is there whenever the worker has a loop. Every busy thread
    /// counts, including one whose request was cancelled or has ended
    /// while its call runs on.
    fn sync_pools(&self) -> [Option<(usize, usize)>; SYNC_POOLS.len()] {
        let own = self.asgi.as_ref().map_or(0, |asgi| asgi.sync_threads);

        std::array::from_fn(|pool| {
            let threads = if pool == 0 {
                own
            } else {
                self.sync_threads[pool].load(Ordering::Relaxed) as usize
            };

            (threads > 0).then(|| {
                (
                    self.sync_busy[pool].load(Ordering::Relaxed) as usize,
                    threads,
                )
            })
        })
    }
}

/// The names of the pools synchronous code of an ASGI application runs
/// on (section 6.6), as the status and the metrics name them: the event
/// loop's own pool, which `asyncio.to_thread` uses; anyio's worker
/// threads, which Starlette and FastAPI use; and asgiref's one shared
/// thread for thread-sensitive calls.
pub const SYNC_POOLS: [&str; 3] = ["loop", "anyio", "asgiref"];

/// Of some pools, each as its busy threads and its threads, the fullest:
/// the one with the larger share of its threads busy, and the first of
/// those that are level. It is the one whose calls wait first.
fn fullest(pools: &[Option<(usize, usize)>]) -> Option<(usize, usize)> {
    let mut found: Option<(usize, usize)> = None;

    for (busy, of) in pools.iter().flatten().copied() {
        // busy / of against the fullest so far, without dividing.

        if found.is_none_or(|(most, threads)| busy * threads > most * of) {
            found = Some((busy, of));
        }
    }

    found
}

/// What one side of a worker holds (section 11.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Side {
    /// The requests on it now.
    pub busy: usize,
    /// How many it takes at once.
    pub of: usize,
    /// How long the longest of them has been there, in milliseconds;
    /// zero with none.
    pub oldest_ms: u64,
}

impl Side {
    fn of(of: usize) -> Self {
        Self {
            busy: 0,
            of,
            oldest_ms: 0,
        }
    }

    fn hold(&mut self, elapsed_ms: u64) {
        self.busy += 1;
        self.oldest_ms = self.oldest_ms.max(elapsed_ms);
    }

    /// The side as a JSON object.
    pub fn json(&self) -> String {
        format!(
            "{{\"busy\":{},\"of\":{},\"oldest_ms\":{}}}",
            self.busy, self.of, self.oldest_ms
        )
    }
}

/// Both sides of a worker, each absent when the worker has no such side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sides {
    /// The application threads.
    pub threads: Option<Side>,
    /// The event loop.
    pub event_loop: Option<Side>,
    /// Synchronous code run for the event loop: the fullest of the
    /// pools it runs on.
    pub sync: Option<Side>,
    /// Each of those pools, in the order of `SYNC_POOLS`, as its busy
    /// threads and its threads.
    pub sync_pools: [Option<(usize, usize)>; SYNC_POOLS.len()],
}

impl Sides {
    /// The sides as JSON object members,
    /// `"threads":{...},"loop":{...},"sync":{...}`, then the pools
    /// synchronous code runs on as `"sync_pools":{"loop":{...},...}`,
    /// without braces, for a report line or a control answer; empty with
    /// no side.
    pub fn json_members(&self) -> String {
        let mut members: Vec<String> = [
            ("threads", self.threads),
            ("loop", self.event_loop),
            ("sync", self.sync),
        ]
        .into_iter()
        .filter_map(|(name, side)| side.map(|side| format!("\"{name}\":{}", side.json())))
        .collect();

        let pools: Vec<String> = SYNC_POOLS
            .iter()
            .zip(self.sync_pools)
            .filter_map(|(name, pool)| {
                pool.map(|(busy, of)| format!("\"{name}\":{{\"busy\":{busy},\"of\":{of}}}"))
            })
            .collect();

        if !pools.is_empty() {
            members.push(format!("\"sync_pools\":{{{}}}", pools.join(",")));
        }

        members.join(",")
    }
}

/// A fixed pool of long-lived application threads.
pub struct Pool {
    queue: Arc<Queue<Job>>,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl Pool {
    /// Start `threads` application threads, named for the pool.
    pub fn start(name: &str, threads: usize) -> std::io::Result<Self> {
        // Made before its threads, so that the ones already started end with
        // it when the system refuses another.

        let pool = Self {
            queue: Arc::new(Queue::new()),
            handles: Mutex::new(Vec::with_capacity(threads)),
        };

        for index in 0..threads {
            let queue = Arc::clone(&pool.queue);
            let number = THREADS_STARTED.fetch_add(1, Ordering::Relaxed);
            let handle = std::thread::Builder::new()
                .name(format!("{name}-{index}"))
                .spawn(move || thread_main(queue, number))?;
            pool.handles
                .lock()
                .expect("pool handles poisoned")
                .push(handle);
        }

        Ok(pool)
    }

    /// Queue a job for the next idle thread. Returns false once the pool is
    /// shutting down.
    pub fn spawn(&self, job: Job) -> bool {
        // Each thread holds the queue for as long as it runs, so a pool
        // that is its only holder has none left to run the job.

        Arc::strong_count(&self.queue) > 1 && self.queue.put(job)
    }

    /// Stop accepting jobs; the queued ones finish and the threads end.
    pub fn close(&self) {
        self.queue.close();
    }

    /// Wait for the closed pool's threads to end, until `deadline`. Must be
    /// called with the interpreter detached, since the threads need it to
    /// finish their work.
    pub fn join(&self, deadline: Instant) {
        let handles = std::mem::take(&mut *self.handles.lock().expect("pool handles poisoned"));

        while !handles.iter().all(std::thread::JoinHandle::is_finished) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }

        for handle in handles {
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for Pool {
    /// Let the threads end once they have run what is queued.
    fn drop(&mut self) {
        self.close();
    }
}

/// One application thread: attach once, then run jobs until the pool
/// closes, inside `muru._pool.serve_jobs`, so the thread always has a
/// Python frame that a reader from outside can start from (section 11.7).
fn thread_main(queue: Arc<Queue<Job>>, number: u32) {
    let _app_thread = Enlisted::new(number);
    let name = std::thread::current().name().map(str::to_owned);

    if let Some(name) = &name {
        name_this_thread(name);
    }

    Python::attach(|py| {
        let started = Arc::new(AtomicBool::new(false));
        let inner = Arc::clone(&queue);
        let entered = Arc::clone(&started);
        let framed = py.import("muru._pool").and_then(|module| {
            let serve = pyo3::types::PyCFunction::new_closure(py, None, None, move |args, _| {
                entered.store(true, Ordering::SeqCst);
                serve_jobs(args.py(), &inner);
            })?;
            module.call_method1("serve_jobs", (serve, name))
        });

        // Without the module the thread serves all the same, only without
        // the frame; once it has served, an error is only the way out.

        if let Err(error) = framed
            && !started.load(Ordering::SeqCst)
        {
            tracing::warn!(%error, "application thread without its waiting frame");
            serve_jobs(py, &queue);
        }
    });
}

/// When an application thread took its job, and its wait for the GIL
/// then.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pickup {
    /// When the job arrived.
    pub ready: Instant,
    /// The same moment by the monotonic clock the edge reads too
    /// (section 5.3).
    pub ready_mono_ns: u64,
    /// How long the thread then waited for the GIL.
    pub waited: Duration,
}

thread_local! {
    /// When this application thread took its job and how long it then
    /// waited for the GIL, for the job's timing (section 5.3) and its
    /// record (section 11.7).
    static PICKUP: Cell<Option<Pickup>> = const { Cell::new(None) };
}

/// The application threads the worker has started, in all its pools:
/// each takes the count as its index, so the indexes run from 0 in the
/// order the threads were started and stay as they are for the life of
/// the worker, whose pools are of a fixed size.
static THREADS_STARTED: AtomicU32 = AtomicU32::new(0);

/// One of the worker's application threads.
pub struct AppThread {
    /// Its index among them.
    index: u32,
    /// Its CPU clock, read for the request it has (issue 1451).
    clock: ThreadClock,
    /// What requests have had of it (issues 1453 and 1454).
    usage: Mutex<Usage>,
}

impl AppThread {
    fn usage(&self) -> std::sync::MutexGuard<'_, Usage> {
        self.usage.lock().expect("thread usage poisoned")
    }
}

/// How long requests have held an application thread and the CPU time
/// they have used on it, in nanoseconds: those it is done with, and
/// where its clocks stood when it took the one it has.
#[derive(Debug, Default)]
struct Usage {
    held: u64,
    cpu: u64,
    /// The monotonic clock and the thread's CPU clock then.
    since: Option<(u64, Option<u64>)>,
}

impl Usage {
    /// The thread takes a request.
    fn begin(&mut self, now: u64, cpu: Option<u64>) {
        self.since = Some((now, cpu));
    }

    /// The thread is done with what it took, `close()` included.
    fn end(&mut self, now: u64, cpu: Option<u64>) {
        (self.held, self.cpu) = self.at(now, cpu);
        self.since = None;
    }

    /// Whether the CPU clock was read as the thread took what it has.
    fn reads_cpu(&self) -> bool {
        self.since.is_some_and(|(_, cpu)| cpu.is_some())
    }

    /// The totals with the clocks at these readings, the request the
    /// thread has included.
    fn at(&self, now: u64, cpu: Option<u64>) -> (u64, u64) {
        let Some((from, cpu_from)) = self.since else {
            return (self.held, self.cpu);
        };

        let used = cpu
            .zip(cpu_from)
            .map_or(0, |(now, from)| now.saturating_sub(from));

        (self.held + now.saturating_sub(from), self.cpu + used)
    }
}

/// Every application thread the worker has started. Its pools are of a
/// fixed size, so the list grows no further than that.
static APP_THREADS: Mutex<Vec<Arc<AppThread>>> = Mutex::new(Vec::new());

/// What the last report said of each total, which the next is never
/// below: a thread's own reading of its clock and another's of it may be
/// a little apart.
static REPORTED: Mutex<(u64, u64)> = Mutex::new((0, 0));

/// The time requests have held the worker's application threads and the
/// CPU time they have used on them, added up over the threads, as fields
/// to add to a status line. They grow while a request is on its thread
/// and need no interpreter.
pub fn thread_report_fields() -> String {
    let (held, cpu) = APP_THREADS
        .lock()
        .expect("application threads poisoned")
        .iter()
        .map(|thread| {
            // The clock is read under the lock, so the thread is not done
            // with its request between the two.

            let usage = thread.usage();
            usage.at(muru_proto::clock::monotonic_ns(), thread.clock.read())
        })
        .fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1));

    let mut reported = REPORTED.lock().expect("reported totals poisoned");
    *reported = (reported.0.max(held), reported.1.max(cpu));

    format!(
        ",\"threads_held_us\":{},\"request_cpu_us\":{}",
        reported.0 / 1_000,
        reported.1 / 1_000
    )
}

thread_local! {
    /// This application thread; none on any other thread.
    static THREAD: RefCell<Option<Arc<AppThread>>> = const { RefCell::new(None) };
}

/// Makes the calling thread an application thread until it is dropped,
/// which is before the thread ends, so nothing reads the CPU clock of one
/// that has.
struct Enlisted(Arc<AppThread>);

impl Enlisted {
    fn new(index: u32) -> Self {
        let app_thread = Arc::new(AppThread {
            index,
            clock: ThreadClock::of_this_thread(),
            usage: Mutex::default(),
        });
        APP_THREADS
            .lock()
            .expect("application threads poisoned")
            .push(Arc::clone(&app_thread));
        THREAD.set(Some(Arc::clone(&app_thread)));
        Self(app_thread)
    }
}

impl Drop for Enlisted {
    fn drop(&mut self) {
        self.0
            .usage()
            .end(muru_proto::clock::monotonic_ns(), cpu::this_thread());
        self.0.clock.ended();
    }
}

/// The calling thread, when it is one of the worker's application
/// threads.
fn this_app_thread() -> Option<Arc<AppThread>> {
    THREAD.with_borrow(Clone::clone)
}

/// The calling thread's index among the worker's application threads
/// (issue 1408); none when it is not one of them.
pub(crate) fn thread_index() -> Option<u32> {
    THREAD.with_borrow(|thread| thread.as_ref().map(|thread| thread.index))
}

/// When the calling application thread took its job, and its wait for
/// the GIL then, once.
pub(crate) fn take_pickup() -> Option<Pickup> {
    PICKUP.with(Cell::take)
}

thread_local! {
    /// What the job this application thread runs said that the thread had
    /// used of its CPU clock as it ended, which saves reading it again.
    static JOB_USED: Cell<Option<u64>> = const { Cell::new(None) };
}

/// The calling application thread has used `reading` of its CPU clock,
/// and its job runs nothing of the application from here on.
pub(crate) fn job_used(reading: Option<u64>) {
    JOB_USED.set(reading);
}

/// Run jobs until the pool closes.
fn serve_jobs(py: Python<'_>, queue: &Queue<Job>) {
    loop {
        // Wait for work with the interpreter detached. From the job
        // arriving to holding the GIL again is the thread's GIL wait
        // (section 7.3).

        let (next, ready, ready_mono_ns) = py.detach(|| {
            let next = queue.take();
            let ready = std::time::Instant::now();
            let ready_mono_ns = muru_proto::clock::monotonic_ns();

            if let Some(job) = &next {
                job.taken(ready_mono_ns);
            }

            (next, ready, ready_mono_ns)
        });
        let waited = ready.elapsed();
        crate::signals::GIL_WAIT.record(waited);
        PICKUP.with(|pickup| {
            pickup.set(Some(Pickup {
                ready,
                ready_mono_ns,
                waited,
            }));
        });

        match next {
            Some(job) => {
                run_in_context(py, job);

                if let Some(thread) = this_app_thread() {
                    let mut usage = thread.usage();

                    let used = JOB_USED
                        .take()
                        .or_else(|| usage.reads_cpu().then(cpu::this_thread).flatten());

                    usage.end(muru_proto::clock::monotonic_ns(), used);
                }
            }
            None => break,
        }
    }
}

/// Run a job inside a fresh copy of the thread's context variables.
fn run_in_context(py: Python<'_>, job: Job) {
    // SAFETY: the thread is attached to the interpreter for the whole
    // function. PyContext_CopyCurrent returns a new reference or null with an
    // exception set; a successful PyContext_Enter is always paired with
    // PyContext_Exit on the same thread before the reference is released.

    unsafe {
        let context = ffi::PyContext_CopyCurrent();

        if context.is_null() {
            report_error(py, "copying the context");
            (job.run)(py);
            return;
        }

        if ffi::PyContext_Enter(context) != 0 {
            report_error(py, "entering the context");
            ffi::Py_DECREF(context);
            (job.run)(py);
            return;
        }

        (job.run)(py);

        if ffi::PyContext_Exit(context) != 0 {
            report_error(py, "leaving the context");
        }

        ffi::Py_DECREF(context);
    }
}

fn report_error(py: Python<'_>, step: &str) {
    if let Some(error) = PyErr::take(py) {
        tracing::error!(%error, "contextvars failure while {step}");
    }
}
