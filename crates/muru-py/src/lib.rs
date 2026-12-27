//! The `muru._native` extension module.
//!
//! The worker side of the edge-to-worker link, started by a worker after
//! fork, a fixed pool of application threads, the WSGI bridge and the ASGI
//! bridge (design specification sections 5 and 6). The module is declared
//! free-threading compatible (section 6.11): every object shared between
//! threads is guarded by a lock or is immutable.

mod asgi;
mod cpu;
mod gc;
mod handoff;
mod link;
mod memory;
mod pool;
mod progress;
mod queue;
mod record;
mod sendfile;
mod signals;
mod startup_signals;
mod timing;
mod uploads;
mod wsgi;

use std::collections::HashMap;
use std::sync::Arc;

use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;

/// Return the version of the extension, for `muru.__version__` checks.
#[pyfunction]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// A mount as `serve` takes it: the path prefix, the application, its
/// runner, its own threads as (reserved, max) when it has any, for an
/// ASGI mount its limits as (concurrency, connections), 0 for one it
/// does not set, and whether its requests may be handed to the other
/// interface (section 6.14).
type MountArgument = (
    String,
    Py<PyAny>,
    Option<Py<PyAny>>,
    Option<(usize, usize)>,
    Option<(usize, usize)>,
    bool,
);

/// One mount's path hint settings as the host passes them: its name, its
/// roots, a second header and the roots that must be owned by a user,
/// by path with the uid (sections 4.9 and 6.6).
type MountHints = (String, Vec<String>, Option<String>, HashMap<String, u32>);

/// Serve the worker link on a Unix socket until SIGTERM or SIGINT.
///
/// Called by a worker process after fork. `app` is the application and
/// `threads` the number of application threads: a fixed pool created here
/// and kept for the life of the worker, each thread attached to the
/// interpreter once. The calling thread blocks, with the interpreter
/// detached, until the server stops.
///
/// For an ASGI application `event_loop` is the worker's asyncio loop,
/// already running on its own thread, `runner` the callable scheduled on
/// it with (scope, channel) for each request, and `concurrency` how many
/// requests the loop takes at once (section 6.6).
///
/// `on_drain` is called when the stop signal arrives, before the
/// application threads finish their requests, `on_exit` once they have,
/// with the seconds left before the host kills the worker, and
/// `on_reopen_logs` whenever SIGUSR1 arrives (section 6.3). `lifeline` is
/// a descriptor whose end of file also stops the server: the read end of a
/// pipe the host holds the write end of, so a worker never outlives it.
/// `mounts` are the named mounts (section 6.7) as (name, application,
/// runner, threads) tuples, the runner None for a WSGI mount and the
/// threads, when the mount has its own, as (reserved, max): a WSGI
/// mount runs on a pool of the reserved threads, borrowing the shared
/// pool's beyond them, and a gRPC mount's are declared for the edge;
/// `event_loop` is needed when any mount is ASGI, `runner` when the
/// default one is.
/// `report` is a descriptor the worker writes a status line to every
/// second, for the host's timeouts and recycling (sections 7.6 and 7.7),
/// with its memory measured every `memory_interval_ms`; `on_reclaim`
/// runs on SIGUSR2, when the host asks for memory to be given back.
/// `control` is the worker's end of its control connection to the host
/// (section 11.7) and `on_control` answers each request line on it,
/// called with the line, the requests in flight and the runtime's thread
/// names by identifier. `soft_timeout_ms` is the soft timeout (section
/// 7.6), after which a request is interrupted by raising `timeout_error`
/// (the `muru.RequestTimeout` class) in its thread, or by cancelling its
/// task; both are needed for the timeout to be on. `grpc_methods` are
/// the gRPC methods the gRPC mounts registered (section 6.13), as (path,
/// mount, client streaming, server streaming) tuples; a gRPC mount's
/// runner is the dispatcher of its calls. `loop_stall_timeout_ms` and
/// `gil_stall_timeout_ms` are the stall timeouts (section 7.6): the host
/// is told when the event loop has not run, or no thread has managed to
/// attach to the interpreter, for that long. `handoff` says the default
/// mount's requests may be handed to the other interface (section 6.14).
/// `worker` is the worker's index within its group, which HELLO gives
/// the edge to name it by. `sendfile` is each mount's path hint settings
/// (section 4.9) as (mount, roots, second header, owned roots) tuples,
/// the default mount's named `""`, the owned roots those Muru provides
/// that must be owned by a user (issue 849); a mount without roots
/// refuses every path hint.
///
/// The arguments are the Python signature, keyword by keyword.
#[allow(clippy::too_many_arguments)]
#[pyfunction]
#[pyo3(signature = (socket_path, app, threads=4, multiprocess=true, event_loop=None, runner=None, concurrency=0, on_drain=None, on_exit=None, on_reopen_logs=None, lifeline=None, mounts=Vec::new(), report=None, on_reclaim=None, memory_interval_ms=5000, control=None, on_control=None, soft_timeout_ms=None, timeout_error=None, grpc_methods=Vec::new(), loop_stall_timeout_ms=None, websocket_drain_ms=0, drain_ms=5000, exit_grace_ms=2000, gil_stall_timeout_ms=None, handoff=false, sync_threads=0, worker=0, sendfile=Vec::new()))]
fn serve(
    py: Python<'_>,
    socket_path: String,
    app: Py<PyAny>,
    threads: usize,
    multiprocess: bool,
    event_loop: Option<Py<PyAny>>,
    runner: Option<Py<PyAny>>,
    concurrency: usize,
    on_drain: Option<Py<PyAny>>,
    on_exit: Option<Py<PyAny>>,
    on_reopen_logs: Option<Py<PyAny>>,
    lifeline: Option<i32>,
    mounts: Vec<MountArgument>,
    report: Option<i32>,
    on_reclaim: Option<Py<PyAny>>,
    memory_interval_ms: u64,
    control: Option<i32>,
    on_control: Option<Py<PyAny>>,
    soft_timeout_ms: Option<u64>,
    timeout_error: Option<Py<PyAny>>,
    grpc_methods: Vec<(String, String, bool, bool)>,
    loop_stall_timeout_ms: Option<u64>,
    websocket_drain_ms: u64,
    drain_ms: u64,
    exit_grace_ms: u64,
    gil_stall_timeout_ms: Option<u64>,
    handoff: bool,
    sync_threads: usize,
    worker: u32,
    sendfile: Vec<MountHints>,
) -> PyResult<()> {
    let errors = py.import("sys")?.getattr("stderr")?.unbind();

    let soft_timeout = match (soft_timeout_ms.filter(|&ms| ms > 0), timeout_error) {
        (Some(ms), Some(error)) => Some(pool::SoftTimeout {
            after: std::time::Duration::from_millis(ms),
            error,
        }),
        (Some(_), None) => {
            return Err(PyTypeError::new_err(
                "a soft_timeout_ms needs the timeout_error to raise",
            ));
        }
        (None, _) => None,
    };

    // A runner needs the loop; the loop alone serves ASGI mounts beside a
    // WSGI default.

    let asgi = match (event_loop, runner) {
        (Some(event_loop), runner) => Some(asgi::Asgi {
            event_loop,
            runner: runner.map(Arc::new),
            resolver: wrap_pyfunction!(asgi::resolve_future, py)?
                .unbind()
                .into_any(),
            concurrency: concurrency.max(1),
            sync_threads,
        }),
        (None, Some(_)) => {
            return Err(PyTypeError::new_err("a runner needs an event_loop"));
        }
        (None, None) => None,
    };

    let mut named = HashMap::new();

    for (name, app, runner, threads, limits, handoff) in mounts {
        if runner.is_some() && asgi.is_none() {
            return Err(PyTypeError::new_err(format!(
                "mount {name:?} is ASGI, so an event_loop is needed"
            )));
        }

        if threads.is_some_and(|(reserved, max)| max == 0 || max < reserved) {
            return Err(PyTypeError::new_err(format!(
                "mount {name:?} has threads that cannot run"
            )));
        }

        // A WSGI mount's reserved threads, or the threads an ASGI mount's
        // handoffs to WSGI run on (section 6.14), are a pool of its own.

        let pool = match threads {
            Some((reserved, _)) if reserved > 0 && (runner.is_none() || handoff) => Some(Arc::new(
                pool::Pool::start(&format!("muru-app-{name}"), reserved)
                    .map_err(|error| PyRuntimeError::new_err(error.to_string()))?,
            )),
            _ => None,
        };

        named.insert(
            name,
            pool::Mount {
                app: Arc::new(app),
                runner: runner.map(Arc::new),
                threads,
                limits: limits
                    .filter(|&(concurrency, connections)| concurrency > 0 || connections > 0),
                pool,
                handoff,
            },
        );
    }

    let mut shared = pool::Shared::new(
        app,
        named,
        errors,
        threads,
        multiprocess,
        asgi,
        soft_timeout,
    )
    .map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
    shared.handoff = handoff;
    shared.worker = worker;
    shared.sendfile = sendfile
        .into_iter()
        .map(|(mount, roots, header, owned)| {
            (
                mount,
                Arc::new(sendfile::Hints::new(&roots, header.as_deref(), &owned)),
            )
        })
        .collect();
    shared.loop_stall = loop_stall_timeout_ms
        .filter(|&ms| ms > 0 && shared.asgi.is_some())
        .map(std::time::Duration::from_millis);
    shared.gil_stall = gil_stall_timeout_ms
        .filter(|&ms| ms > 0)
        .map(std::time::Duration::from_millis);
    shared.grpc_methods = grpc_methods
        .into_iter()
        .map(|(path, mount, client_streaming, server_streaming)| {
            muru_proto::worker::v1::GrpcMethod {
                path,
                mount,
                client_streaming,
                server_streaming,
            }
        })
        .collect();
    let shared = Arc::new(shared);
    *SERVING.lock().expect("serving poisoned") = Arc::downgrade(&shared);
    let lifecycle = link::Lifecycle {
        on_drain,
        on_exit,
        on_reopen_logs,
        lifeline,
        report,
        on_reclaim,
        memory_interval: std::time::Duration::from_millis(memory_interval_ms.max(1000)),
        control,
        on_control,
        websocket_drain: std::time::Duration::from_millis(websocket_drain_ms),
        drain: std::time::Duration::from_millis(drain_ms),
        exit_grace: std::time::Duration::from_millis(exit_grace_ms),
    };

    // Issue 1128: the report thread's first status line is what makes the
    // worker ready to the host, so nothing it reports may wait on Python.

    signals::settle_gil_enabled(py);
    signals::settle_switch_interval(py);

    py.detach(move || link::serve(&socket_path, shared, lifecycle))
        .map_err(|error| PyRuntimeError::new_err(error.to_string()))
}

/// The worker being served, for the functions the runtime library calls
/// from its threads.
pub(crate) static SERVING: std::sync::Mutex<std::sync::Weak<pool::Shared>> =
    std::sync::Mutex::new(std::sync::Weak::new());

/// Section 7.6: the event loop's heartbeat, which the loop stall
/// watchdog waits for.
/// Note SIGTERM, SIGINT, SIGUSR1 and SIGUSR2 from now on, on top of the
/// handlers in place, so the server acts on any that arrive before it
/// serves (issue 673). Called in a worker right after its Python handlers
/// are installed; neither is replaced afterwards.
#[pyfunction]
fn claim_signals() -> PyResult<()> {
    startup_signals::claim()
        .map_err(|error| pyo3::exceptions::PyOSError::new_err(error.to_string()))
}

/// Make this process safe to fork while its other threads run: called
/// by the host before it forks its first worker (issue 1021).
///
/// On macOS a forked child runs libSystem's fork handlers, and
/// libnotify's aborts the child with SIGKILL ("os_once_t is corrupt")
/// when another thread of the parent was setting libnotify up at the
/// moment of the fork, as the first account lookup does (issue 1005).
/// Setting it up here first, once, waits out such a thread and leaves
/// nothing for a later fork to catch half done, as `host::before_fork`
/// of the controller does for the commands it starts. libnotify is part
/// of libSystem, which every process links. Elsewhere this does nothing.
#[pyfunction]
fn before_fork() {
    #[cfg(target_os = "macos")]
    {
        static SET_UP: std::sync::Once = std::sync::Once::new();

        unsafe extern "C" {
            fn notify_is_valid_token(token: libc::c_int) -> bool;
        }

        // SAFETY: notify_is_valid_token takes a token number and touches
        // only libnotify's own state, which it sets up on first use.

        SET_UP.call_once(|| unsafe {
            notify_is_valid_token(0);
        });
    }
}

#[pyfunction]
fn loop_beat() {
    link::loop_beat();
}

/// Take the request the calling thread serves out of the soft and hard
/// timeouts, for as long as a debugger holds it (section 11.7). Returns
/// whether the thread was serving a request.
#[pyfunction]
fn suspend_timeouts() -> bool {
    // SAFETY: PyThread_get_thread_ident reads the calling thread's
    // identifier and needs no interpreter state.

    let thread = unsafe { pyo3::ffi::PyThread_get_thread_ident() } as u64;

    SERVING
        .lock()
        .expect("serving poisoned")
        .upgrade()
        .is_some_and(|shared| shared.exempt_thread(thread))
}

/// Tell the edge that a debugger holds the request the calling thread
/// serves at a breakpoint, so the edge stops the request deadline's
/// clock until `release_request` (section 5.5). Returns the request's
/// id, or none when the thread serves no request of its own.
#[pyfunction]
fn hold_request() -> Option<String> {
    // SAFETY: PyThread_get_thread_ident reads the calling thread's
    // identifier and needs no interpreter state.

    let thread = unsafe { pyo3::ffi::PyThread_get_thread_ident() } as u64;

    SERVING
        .lock()
        .expect("serving poisoned")
        .upgrade()
        .and_then(|shared| shared.hold_thread(thread))
}

/// Tell the edge that the debugger has let go of the request
/// `hold_request` named, whose deadline's clock runs again.
#[pyfunction]
fn release_request(request_id: &str) {
    if let Some(shared) = SERVING.lock().expect("serving poisoned").upgrade() {
        shared.release_request(request_id);
    }
}

/// Note that the calling thread, one of a pool for synchronous code
/// (section 6.6), has started a call, for the request with the edge's id
/// `request_id` when the call was made in one. `pool` is the pool's
/// place in `pool::SYNC_POOLS`.
#[pyfunction]
#[pyo3(signature = (request_id=None, pool=0))]
fn sync_entered(request_id: Option<&str>, pool: usize) {
    if let Some(shared) = SERVING.lock().expect("serving poisoned").upgrade() {
        shared.sync_entered(request_id, pool);
    }
}

/// Note that the calling thread has finished the call `sync_entered`
/// was told of.
#[pyfunction]
#[pyo3(signature = (request_id=None, pool=0))]
fn sync_left(request_id: Option<&str>, pool: usize) {
    if let Some(shared) = SERVING.lock().expect("serving poisoned").upgrade() {
        shared.sync_left(request_id, pool);
    }
}

/// Record the calling thread's name with the runtime, which is how a
/// reader from outside names a thread Python created (section 11.7).
#[pyfunction]
fn name_thread(name: &str) {
    pool::name_this_thread(name);
}

/// Say how many threads a pool for synchronous code has (section 6.6),
/// and how many are running a call when the runtime samples the pool
/// instead of being told of each call. Returns whether a worker is
/// serving here to take it.
#[pyfunction]
#[pyo3(signature = (pool, threads, busy=None))]
fn sync_pool(pool: usize, threads: u32, busy: Option<u32>) -> bool {
    let Some(shared) = SERVING.lock().expect("serving poisoned").upgrade() else {
        return false;
    };

    shared.sync_pool(pool, threads, busy);
    true
}

/// The requests in flight, as the control thread is given them: for
/// `muructl debug profile --requests` and `--path` (section 11.7), which
/// look again at every sample.
#[pyfunction]
fn requests(py: Python<'_>) -> PyResult<Bound<'_, pyo3::types::PyList>> {
    let serving = SERVING.lock().expect("serving poisoned").upgrade();

    match serving {
        Some(shared) => shared.active_requests(py),
        None => Ok(pyo3::types::PyList::empty(py)),
    }
}

/// The worker's memory as section 7.7 measures it: resident,
/// proportional and unique sizes in bytes, or none where the platform
/// gives no figures (section 11.7's `muructl debug memory`).
#[pyfunction]
fn memory_usage(py: Python<'_>) -> PyResult<Option<Bound<'_, pyo3::types::PyDict>>> {
    let Some(memory) = memory::measure() else {
        return Ok(None);
    };

    let sizes = pyo3::types::PyDict::new(py);
    sizes.set_item("rss", memory.rss)?;
    sizes.set_item("pss", memory.pss)?;
    sizes.set_item("uss", memory.uss)?;
    Ok(Some(sizes))
}

/// Set the process title the operating system shows (section 2.1): the
/// command line `ps` shows, and on Linux the short name `top` shows. The
/// host calls it at start and each worker after its fork.
#[pyfunction]
fn set_title(title: &str, short: &str) {
    muru_common::title::set(title, short);
}

/// Module initialization for `muru._native`.
#[pymodule(gil_used = false)]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add_function(wrap_pyfunction!(serve, m)?)?;
    m.add_function(wrap_pyfunction!(claim_signals, m)?)?;
    m.add_function(wrap_pyfunction!(before_fork, m)?)?;
    m.add_function(wrap_pyfunction!(memory_usage, m)?)?;
    m.add_function(wrap_pyfunction!(set_title, m)?)?;
    m.add_function(wrap_pyfunction!(suspend_timeouts, m)?)?;
    m.add_function(wrap_pyfunction!(hold_request, m)?)?;
    m.add_function(wrap_pyfunction!(release_request, m)?)?;
    m.add_function(wrap_pyfunction!(requests, m)?)?;
    m.add_function(wrap_pyfunction!(loop_beat, m)?)?;
    m.add_function(wrap_pyfunction!(sync_entered, m)?)?;
    m.add_function(wrap_pyfunction!(sync_left, m)?)?;
    m.add_function(wrap_pyfunction!(sync_pool, m)?)?;
    m.add_function(wrap_pyfunction!(name_thread, m)?)?;
    m.add_function(wrap_pyfunction!(gc::gc_callback, m)?)?;
    m.add_function(wrap_pyfunction!(gc::gc_stats, m)?)?;
    m.add_function(wrap_pyfunction!(record::module_loaded, m)?)?;
    m.add_function(wrap_pyfunction!(record::worker_loaded, m)?)?;
    m.add_class::<record::ImportTally>()?;
    m.add_class::<wsgi::Input>()?;
    m.add_class::<wsgi::StartResponse>()?;
    m.add_class::<wsgi::FileWrapper>()?;
    m.add_class::<asgi::Channel>()?;
    m.add_class::<handoff::WsgiToAsgi>()?;
    m.add_class::<handoff::HandedOff>()?;
    m.add_class::<handoff::AsgiToWsgi>()?;
    m.add_function(wrap_pyfunction!(asgi::resolve_future, m)?)?;
    Ok(())
}
