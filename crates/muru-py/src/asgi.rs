//! The ASGI bridge: HTTP requests run as tasks on the worker's event loop
//! (design specification section 6.6).
//!
//! The loop is Python's own. `muru._asgi` starts it on a thread after the
//! fork and hands `serve` the loop and a runner that schedules one task per
//! request, which a thread of its own calls for (`starts.rs`), since that
//! takes the GIL. The link task delivers request events through a
//! [`Channel`], the object behind the application's `receive` and `send`:
//! `receive()` returns a future that the loop completes from Rust once the
//! link has the next message and has woken it (`wakes.rs`), and `send()`
//! validates a message and queues it for the coalescing writer, returning a
//! future only when the writer is behind and the application must wait.

use std::collections::VecDeque;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;
use muru_proto::worker::v1 as pb;
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::pool::Shared;
use crate::starts::Ready;
use crate::wakes::{Wake, Wakes};
use crate::wsgi::{self, Outgoing};

/// What `serve` needs from `muru._asgi` to run an ASGI application.
pub struct Asgi {
    /// The worker's asyncio event loop, running on its own thread.
    pub event_loop: Py<PyAny>,
    /// Called on the loop with (scope, channel) to start a request's task
    /// on the default mount, when that mount is ASGI.
    pub runner: Option<Arc<Py<PyAny>>>,
    /// What the link has for the loop to do.
    pub wakes: Py<Wakes>,
    /// How many requests the loop holds at once: the async slots in HELLO.
    pub concurrency: usize,
    /// The threads of the loop's pool for synchronous code (section
    /// 6.6), which `sync_to_async` and `asyncio.to_thread` run on; 0
    /// when the worker was not told.
    pub sync_threads: usize,
    /// The thread that starts requests on the loop.
    pub starts: crate::starts::Starts,
}

/// The queue of wakes for an event loop, which watches it from now on.
pub fn watch_wakes(py: Python<'_>, event_loop: &Py<PyAny>) -> PyResult<Py<Wakes>> {
    let wakes = Bound::new(py, Wakes::new()?)?;
    let event_loop = event_loop.bind(py);

    // The loop runs the wakes in the context the descriptor is added in,
    // and a request's task starts with a copy of that. So it is an empty
    // one, not this thread's, which the application's import may have set
    // variables in.

    let context = py
        .import(intern!(py, "contextvars"))?
        .call_method0(intern!(py, "Context"))?;
    let options = PyDict::new(py);
    options.set_item(intern!(py, "context"), context)?;
    event_loop.call_method(
        intern!(py, "call_soon_threadsafe"),
        (
            event_loop.getattr(intern!(py, "add_reader"))?,
            wakes.get().descriptor(),
            &wakes,
        ),
        Some(&options),
    )?;
    Ok(wakes.unbind())
}

/// A message on its way to the application's `receive()`.
enum Message {
    /// A chunk of the request body, the last when `more` is false.
    Body { data: Bytes, more: bool },
    /// The WebSocket handshake has arrived (section 5.6).
    Connect,
    /// One WebSocket message from the client, or one gRPC message.
    Received { data: Bytes, text: bool },
    /// A gRPC call's request stream has ended (section 6.13).
    End,
    /// The client went away, or the response is complete. On a WebSocket
    /// the close code and reason say how it ended.
    Disconnect { code: u16, reason: String },
}

/// Messages waiting for the application, and the application waiting for
/// a message.
struct Inbox {
    queue: VecDeque<Message>,
    /// The last future `receive()` gave out that had no message yet. The
    /// application may have given up on it since.
    waiter: Option<Py<PyAny>>,
    /// When the loop was told that there is something for the waiter,
    /// until it looks.
    woken: Option<u64>,
    /// No more body will arrive: every later `receive()` gets a disconnect.
    closed: bool,
    /// How a WebSocket ended, for the disconnect message.
    close: (u16, String),
    /// The request was handed to WSGI (section 6.14): the body goes to
    /// `forward` from now on, which wsgi.input reads, until its end drops
    /// it.
    handed_off: bool,
    forward: Option<mpsc::Sender<Bytes>>,
    /// The last of the body has been delivered, to the queue or the
    /// application, so a handoff passes nothing more on.
    body_ended: bool,
}

/// What the application has sent so far.
#[derive(Default)]
struct SendState {
    head_sent: bool,
    body_ended: bool,
    /// The WebSocket is accepted: a 101 went out.
    accepted: bool,
    /// The application has closed the WebSocket.
    closed: bool,
}

/// The reason a WebSocket closed because its worker is stopping carries.
const DRAIN_REASON: &str = "the server is going away";

/// Body chunks held for the application before the link stops reading.
const INBOX_CAPACITY: usize = 8;

/// What a request has received and its application has not taken yet.
struct Receiver {
    inbox: Mutex<Inbox>,
    /// One permit per queued message; taking it gives the permit back.
    permits: tokio::sync::Semaphore,
    /// The request is a WebSocket upgrade (section 5.6).
    websocket: bool,
    /// The request is a gRPC call (section 6.13).
    grpc: bool,
    /// Where the request's time goes (section 5.3).
    timing: Option<Arc<crate::timing::Timing>>,
}

impl Receiver {
    fn inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().expect("inbox poisoned")
    }

    /// The next message for the application, if it need not wait for one.
    fn next(&self, inbox: &mut Inbox) -> Option<Message> {
        if let Some(message) = inbox.queue.pop_front() {
            self.permits.add_permits(1);
            return Some(message);
        }

        inbox.closed.then(|| {
            let (code, reason) = inbox.close.clone();
            Message::Disconnect { code, reason }
        })
    }

    /// Complete a future with a message.
    fn give(&self, future: &Bound<'_, PyAny>, message: &Message) -> PyResult<()> {
        let value = message_dict(future.py(), message, self.websocket, self.grpc)?;
        future.call_method1(intern!(future.py(), "set_result"), (value,))?;
        Ok(())
    }
}

impl Wake for Receiver {
    /// Give the future that waits in `receive()` what has arrived.
    ///
    /// The message stays in the inbox until here, so that the application's
    /// next `receive()` has it when this one was cancelled (issue 1489).
    fn run(&self, py: Python<'_>) {
        let (waiter, woken) = {
            let mut inbox = self.inbox();
            (inbox.waiter.take(), inbox.woken.take())
        };

        let Some(waiter) = waiter else {
            return;
        };

        if let (Some(timing), Some(woken)) = (&self.timing, woken) {
            timing.loop_waited(woken);
        }

        let waiter = waiter.bind(py);

        if is_done(waiter) {
            return;
        }

        // A handoff to WSGI may have taken what there was.

        let message = {
            let mut inbox = self.inbox();
            let message = self.next(&mut inbox);

            if message.is_none() {
                inbox.waiter = Some(waiter.clone().unbind());
            }

            message
        };

        if let Some(message) = message
            && let Err(error) = self.give(waiter, &message)
        {
            tracing::debug!(%error, "completing an ASGI receive() failed");
        }
    }
}

/// The output that waited for the writer has gone: `send()` may return.
struct Sent {
    future: Py<PyAny>,
    timing: Option<Arc<crate::timing::Timing>>,
    /// When the loop was told.
    woken: u64,
}

impl Wake for Sent {
    fn run(&self, py: Python<'_>) {
        if let Some(timing) = &self.timing {
            timing.loop_waited(self.woken);
        }

        let future = self.future.bind(py);

        if !is_done(future)
            && let Err(error) = future.call_method1(intern!(py, "set_result"), (py.None(),))
        {
            tracing::debug!(%error, "completing an ASGI send() failed");
        }
    }
}

/// Whether a future has a result already or was cancelled.
fn is_done(future: &Bound<'_, PyAny>) -> bool {
    future
        .call_method0(intern!(future.py(), "done"))
        .and_then(|done| done.is_truthy())
        .unwrap_or(true)
}

/// The link side of one ASGI request: `receive` and `send` for the application.
#[pyclass(frozen, module = "muru._native")]
pub struct Channel {
    receiver: Arc<Receiver>,
    state: Mutex<SendState>,
    tx: mpsc::Sender<Outgoing>,
    runtime: tokio::runtime::Handle,
    event_loop: Py<PyAny>,
    wakes: Py<Wakes>,
    /// Signaled once the response is over, so the link stops holding chunks.
    complete: tokio::sync::Notify,
    completed: AtomicBool,
    /// The client is waiting for 100 Continue until the application reads.
    announce: AtomicBool,
    /// Mirrors `SendState.accepted`, for the link's read side.
    accepted: AtomicBool,
    /// The worker's shared state and the request's id in it, so a
    /// streaming response or an accepted WebSocket can be exempted from
    /// the timeouts (section 7.6).
    shared: Arc<Shared>,
    request: u64,
    /// The application's task, once the runner has started it, which the
    /// soft timeout cancels.
    task: Mutex<Option<Py<PyAny>>>,
    /// The soft timeout has cancelled the task.
    timed_out: AtomicBool,
    /// Set when the client goes away, for the WSGI callable a request
    /// is handed to (section 6.14).
    cancelled: Arc<AtomicBool>,
    /// What the worker sees of the request for its record, when the edge
    /// asked for one (section 11.7).
    trace: Option<Arc<crate::record::Trace>>,
    /// Where the request's time goes before its head (section 5.3).
    timing: Option<Arc<crate::timing::Timing>>,
    /// The request is scheduled on the event loop and its task has not
    /// started, so the worker counts it as waiting (section 7.3).
    waiting: AtomicBool,
}

impl Drop for Channel {
    /// A request whose task never ran no longer waits for the loop.
    fn drop(&mut self) {
        self.off_the_loop();
    }
}

impl Channel {
    /// The request no longer waits for the event loop to start its task,
    /// if it did.
    fn off_the_loop(&self) {
        if self.waiting.swap(false, Ordering::Relaxed) {
            crate::signals::LOOP_WAITING.started();
        }
    }

    /// The request is about to be scheduled on the event loop: the
    /// worker counts it as waiting for the loop until its task starts
    /// (section 7.3).
    pub(crate) fn on_the_loop(&self) {
        if !self.waiting.swap(true, Ordering::Relaxed) {
            crate::signals::LOOP_WAITING.scheduled();
        }
    }

    /// The channel of one request, whose output goes to `tx` and whose
    /// waits run on `runtime`, the link's.
    pub(crate) fn new(
        py: Python<'_>,
        asgi: &Asgi,
        tx: mpsc::Sender<Outgoing>,
        head: &pb::RequestHead,
        shared: Arc<Shared>,
        request: u64,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        let (trace, timing) = shared.request_marks(request);

        Self {
            receiver: Arc::new(Receiver {
                inbox: Mutex::new(Inbox {
                    queue: VecDeque::new(),
                    waiter: None,
                    woken: None,
                    closed: false,
                    close: (1005, String::new()),
                    handed_off: false,
                    forward: None,
                    body_ended: false,
                }),
                permits: tokio::sync::Semaphore::new(INBOX_CAPACITY),
                websocket: head.scope == pb::Scope::Websocket as i32,
                grpc: head.scope == pb::Scope::Grpc as i32,
                timing: timing.clone(),
            }),
            state: Mutex::new(SendState::default()),
            tx,
            runtime,
            event_loop: asgi.event_loop.clone_ref(py),
            wakes: asgi.wakes.clone_ref(py),
            complete: tokio::sync::Notify::new(),
            completed: AtomicBool::new(false),
            announce: AtomicBool::new(head.expect_continue),
            accepted: AtomicBool::new(false),
            shared,
            request,
            task: Mutex::new(None),
            timed_out: AtomicBool::new(false),
            cancelled: Arc::new(AtomicBool::new(false)),
            trace,
            timing,
            waiting: AtomicBool::new(false),
        }
    }

    /// The request's output stream.
    pub(crate) fn sender(&self) -> mpsc::Sender<Outgoing> {
        self.tx.clone()
    }

    /// The link's runtime, which the request's waits run on.
    pub(crate) fn runtime(&self) -> tokio::runtime::Handle {
        self.runtime.clone()
    }

    /// Whether the request was handed to WSGI.
    pub(crate) fn handed_to_wsgi(&self) -> bool {
        self.receiver.inbox().handed_off
    }

    /// Whether anything of the response has been sent.
    pub(crate) fn response_started(&self) -> bool {
        self.state.lock().expect("send state poisoned").head_sent
    }

    /// Hand the request body to WSGI (section 6.14): what the application
    /// has not received goes to the returned channel, which wsgi.input
    /// reads, followed by the rest as it arrives. Returns the channel and
    /// the flag set when the client goes away.
    pub(crate) fn hand_to_wsgi(&self) -> (mpsc::Receiver<Bytes>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel(INBOX_CAPACITY + 1);
        let mut inbox = self.receiver.inbox();
        let mut drained = 0;
        let mut ended = inbox.closed || inbox.body_ended;

        while let Some(message) = inbox.queue.pop_front() {
            drained += 1;

            if let Message::Body { data, more } = message {
                if !data.is_empty() {
                    let _ = tx.try_send(data);
                }

                ended |= !more;
            }
        }

        inbox.handed_off = true;
        inbox.forward = (!ended).then_some(tx);

        if inbox.closed {
            self.cancelled.store(true, Ordering::Relaxed);
        }

        drop(inbox);
        self.receiver.permits.add_permits(drained);
        (rx, Arc::clone(&self.cancelled))
    }

    /// The channel the body goes to after a handoff, while it is open.
    fn forward_sender(&self) -> Option<mpsc::Sender<Bytes>> {
        self.receiver.inbox().forward.clone()
    }

    /// Pass a body chunk to the WSGI callable the request was handed to.
    async fn forward(&self, tx: mpsc::Sender<Bytes>, data: Bytes, more: bool) -> bool {
        if !data.is_empty() {
            let _ = tx.send(data).await;
        }

        if !more {
            self.receiver.inbox().forward = None;
        }

        true
    }

    /// Fail the request because the WSGI code that handed it off raised
    /// afterwards (section 6.14).
    pub(crate) fn fail_handoff(&self, py: Python<'_>, detail: String) {
        self.fail(py, detail);
    }

    /// Whether the application has accepted the WebSocket.
    pub fn accepted(&self) -> bool {
        self.accepted.load(Ordering::Relaxed)
    }

    /// Section 7.6: the request has run past the soft timeout. Cancel the
    /// application's task on the loop; the runner then fails the response
    /// as a timeout.
    pub fn cancel(&self, py: Python<'_>) {
        self.timed_out.store(true, Ordering::SeqCst);
        let task = self.task.lock().expect("task poisoned").take();

        let Some(task) = task else {
            return;
        };

        let cancelled = task.bind(py).getattr("cancel").and_then(|cancel| {
            self.event_loop
                .bind(py)
                .call_method1("call_soon_threadsafe", (cancel,))
        });

        if let Err(error) = cancelled {
            tracing::debug!(%error, "cancelling an ASGI task failed");
        }
    }

    /// Hand the WebSocket's connect event to the application.
    pub async fn deliver_connect(&self) {
        self.deliver_message_inner(Message::Connect).await;
    }

    /// Hand one WebSocket message from the client to the application.
    pub async fn deliver_message(&self, data: Bytes, text: bool) {
        self.deliver_message_inner(Message::Received { data, text })
            .await;
    }

    /// The gRPC call's request stream has ended.
    pub async fn deliver_end(&self) {
        self.deliver_message_inner(Message::End).await;
    }

    async fn deliver_message_inner(&self, message: Message) {
        let Ok(permit) = self.receiver.permits.acquire().await else {
            return;
        };
        permit.forget();
        self.push(message);
    }

    /// Hand a body chunk to the application, waiting for room in the inbox.
    ///
    /// Returns false once the response is complete, when nothing more is
    /// delivered and the caller only drains the link.
    pub async fn deliver(&self, data: Bytes, more: bool) -> bool {
        if let Some(tx) = self.forward_sender() {
            return self.forward(tx, data, more).await;
        }

        // Once the response is complete nothing more is delivered, and the
        // caller goes on reading the link only to drain it: a later chunk
        // must not wait for room, since complete() wakes a waiter once.

        if self.completed.load(Ordering::Relaxed) {
            return false;
        }

        // Wait for room, unless the response ends first.

        let permit = tokio::select! {
            permit = self.receiver.permits.acquire() => permit,
            _ = self.complete.notified() => return false,
        };

        if self.completed.load(Ordering::Relaxed) {
            return false;
        }

        let Ok(permit) = permit else {
            return false;
        };

        // The permit is returned by receive() when the chunk leaves the
        // queue. A handoff to WSGI meanwhile takes the chunk instead.

        permit.forget();

        if let Some(Message::Body { data, more }) = self.push(Message::Body { data, more }) {
            self.receiver.permits.add_permits(1);

            if let Some(tx) = self.forward_sender() {
                return self.forward(tx, data, more).await;
            }
        }

        true
    }

    /// The client has gone, or the response is complete: the next
    /// `receive()` and every one after it gets `http.disconnect`.
    pub fn disconnect(&self) {
        self.disconnect_with(1005, "");
    }

    /// The worker is stopping: close an accepted WebSocket with 1001, as
    /// the application would have, marked as a drain for the edge, and
    /// give the application `websocket.disconnect` with the same code. A
    /// socket the application has already closed is left alone.
    pub fn close_for_drain(&self) {
        {
            let mut state = self.state.lock().expect("send state poisoned");

            if state.closed || state.body_ended || !state.accepted {
                return;
            }

            state.closed = true;
        }

        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let _ = tx
                .send(Outgoing::Close {
                    code: 1001,
                    reason: DRAIN_REASON.to_owned(),
                    draining: true,
                })
                .await;
        });
        self.disconnect_with(1001, DRAIN_REASON);
    }

    /// The WebSocket has ended with a close code: the next `receive()` and
    /// every one after it gets `websocket.disconnect`.
    pub fn disconnect_with(&self, code: u16, reason: &str) {
        let mut inbox = self.receiver.inbox();

        if inbox.closed {
            return;
        }

        if inbox.handed_off {
            self.cancelled.store(true, Ordering::Relaxed);
            inbox.forward = None;
        }

        inbox.closed = true;
        inbox.close = (code, reason.to_owned());
        self.arrived(inbox);
    }

    /// Something for the application is in the inbox: have the loop give it
    /// to a `receive()` that waits, unless it has been told to already.
    fn arrived(&self, mut inbox: MutexGuard<'_, Inbox>) {
        if inbox.waiter.is_some() && inbox.woken.is_none() {
            inbox.woken = Some(muru_proto::clock::monotonic_ns());
            drop(inbox);
            self.wakes.get().push(Arc::clone(&self.receiver) as _);
        }
    }

    /// The response is over: release the link from holding body chunks.
    pub fn complete(&self) {
        self.completed.store(true, Ordering::Relaxed);
        self.complete.notify_waiters();
        self.complete.notify_one();
    }

    /// Queue a message for the application, and tell the loop when a
    /// `receive()` waits for it.
    /// Gives the message back when the request has been handed to WSGI.
    fn push(&self, message: Message) -> Option<Message> {
        let mut inbox = self.receiver.inbox();

        if inbox.handed_off {
            return Some(message);
        }

        if let Message::Body { more: false, .. } = message {
            inbox.body_ended = true;
        }

        inbox.queue.push_back(message);
        self.arrived(inbox);
        None
    }

    /// Queue output for the writer.
    ///
    /// Returns a future to await when the writer is behind, or None when
    /// the items went straight through, or when the request is already over
    /// and the output is dropped.
    fn enqueue(&self, py: Python<'_>, items: Vec<Outgoing>) -> PyResult<Option<Py<PyAny>>> {
        // Section 5.3: the application's time before its head ends as it
        // sends the head, and not when the link's task takes it.

        if let Some(timing) = &self.timing
            && items
                .iter()
                .any(|item| matches!(item, Outgoing::Head { .. }))
        {
            timing.head();
        }

        let mut items = items.into_iter();

        while let Some(item) = items.next() {
            let item = match self.tx.try_send(item) {
                Ok(()) => continue,
                Err(TrySendError::Closed(_)) => return Ok(None),
                Err(TrySendError::Full(item)) => item,
            };

            // The writer is behind. The rest of the items go out from a
            // task once there is room, and the application waits on a
            // future that the task completes when they have.

            let future = self.event_loop.bind(py).call_method0("create_future")?;
            let waiter = future.clone().unbind();
            let tx = self.tx.clone();
            let wakes = self.wakes.clone_ref(py);
            let timing = self.timing.clone();
            let rest: Vec<Outgoing> = std::iter::once(item).chain(items).collect();
            self.runtime.spawn(async move {
                for item in rest {
                    if tx.send(item).await.is_err() {
                        break;
                    }
                }

                wakes.get().push(Arc::new(Sent {
                    future: waiter,
                    timing,
                    woken: muru_proto::clock::monotonic_ns(),
                }));
            });
            return Ok(Some(future.unbind()));
        }

        Ok(None)
    }

    /// End the response with an error: the edge reports it if no output had
    /// reached it yet, and truncates the response otherwise.
    fn abort(&self, py: Python<'_>, error: &str, reason: &str, detail: String) {
        let items = vec![
            Outgoing::Abort {
                error: error.to_owned(),
                reason: reason.to_owned(),
                detail,
            },
            Outgoing::Finished,
        ];
        let _ = self.enqueue(py, items);
    }
}

impl Channel {
    /// Handle the grpc.* messages of a gRPC call (section 6.13): the
    /// initial metadata, each response message, and the trailers that
    /// end the call. A message or the trailers sent first bring an empty
    /// head with them.
    fn send_grpc(
        &self,
        py: Python<'_>,
        kind: &str,
        message: &Bound<'_, PyDict>,
        state: &mut SendState,
    ) -> PyResult<Option<Py<PyAny>>> {
        if state.body_ended {
            return Err(PyRuntimeError::new_err(format!(
                "{kind} sent after grpc.finish"
            )));
        }

        let head = |headers| Outgoing::Head {
            status: 200,
            reason: String::new(),
            headers,
            flush: pb::FlushPolicy::Immediate,
        };
        let mut items = Vec::with_capacity(3);

        match kind {
            "grpc.start" => {
                if state.head_sent {
                    return Err(PyRuntimeError::new_err(
                        "grpc.start sent after the response started",
                    ));
                }

                let headers = match message.get_item("headers")? {
                    Some(headers) => validate_headers(&headers)?,
                    None => Vec::new(),
                };

                items.push(head(headers));
                state.head_sent = true;
            }
            "grpc.message" => {
                let data = message
                    .get_item("message")?
                    .ok_or_else(|| PyTypeError::new_err("grpc.message has no message"))?;
                let Ok(data) = data.cast::<PyBytes>() else {
                    return Err(PyTypeError::new_err("grpc.message message must be bytes"));
                };

                if !state.head_sent {
                    items.push(head(Vec::new()));
                    state.head_sent = true;
                }

                items.push(Outgoing::Message {
                    data: wsgi::bytes_from_py(data),
                    text: false,
                });
            }
            "grpc.finish" => {
                let trailers = match message.get_item("trailers")? {
                    Some(trailers) => validate_headers(&trailers)?,
                    None => Vec::new(),
                };

                if !state.head_sent {
                    items.push(head(Vec::new()));
                    state.head_sent = true;
                }

                items.push(Outgoing::Trailers(trailers));
                items.push(Outgoing::Finished);
                state.body_ended = true;
            }
            other => {
                return Err(PyRuntimeError::new_err(format!(
                    "unexpected ASGI message type {other:?} on a gRPC call"
                )));
            }
        }

        self.enqueue(py, items)
    }

    /// Handle the websocket.* messages. Returns None for a message that is
    /// not one of them, which the http handling then takes.
    fn send_websocket(
        &self,
        py: Python<'_>,
        kind: &str,
        message: &Bound<'_, PyDict>,
        state: &mut SendState,
    ) -> PyResult<Option<Option<Py<PyAny>>>> {
        match kind {
            "websocket.accept" => {
                if state.accepted || state.closed || state.head_sent {
                    return Err(PyRuntimeError::new_err(
                        "websocket.accept sent after the WebSocket was accepted or closed",
                    ));
                }

                // The subprotocol and any headers the application chose go
                // out with the 101.

                let mut headers = match message.get_item("headers")? {
                    Some(headers) if !headers.is_none() => validate_headers(&headers)?,
                    _ => Vec::new(),
                };

                if let Some(subprotocol) = message.get_item("subprotocol")?
                    && !subprotocol.is_none()
                {
                    let subprotocol = subprotocol.extract::<String>().map_err(|_| {
                        PyTypeError::new_err("websocket.accept subprotocol must be a str")
                    })?;
                    headers.push((b"sec-websocket-protocol".to_vec(), subprotocol.into_bytes()));
                }

                state.accepted = true;
                state.head_sent = true;
                self.accepted.store(true, Ordering::Relaxed);

                // Section 7.6: a WebSocket runs as long as it needs to.

                self.shared.request_websocket(self.request);
                let head = Outgoing::Head {
                    status: 101,
                    reason: String::new(),
                    headers,
                    flush: pb::FlushPolicy::Immediate,
                };
                Ok(Some(self.enqueue(py, vec![head])?))
            }
            "websocket.send" => {
                if !state.accepted {
                    return Err(PyRuntimeError::new_err(
                        "websocket.send sent before websocket.accept",
                    ));
                }

                if state.closed {
                    return Err(PyRuntimeError::new_err(
                        "websocket.send sent after the WebSocket was closed",
                    ));
                }

                // Exactly one of bytes and text carries the message.

                let bytes = message.get_item("bytes")?.filter(|value| !value.is_none());
                let text = message.get_item("text")?.filter(|value| !value.is_none());

                let outgoing = match (bytes, text) {
                    (Some(bytes), None) => {
                        let Ok(bytes) = bytes.cast::<PyBytes>() else {
                            return Err(PyTypeError::new_err("websocket.send bytes must be bytes"));
                        };
                        Outgoing::Message {
                            data: wsgi::bytes_from_py(bytes),
                            text: false,
                        }
                    }
                    (None, Some(text)) => {
                        let text = text.extract::<String>().map_err(|_| {
                            PyTypeError::new_err("websocket.send text must be a str")
                        })?;
                        Outgoing::Message {
                            data: Bytes::from(text),
                            text: true,
                        }
                    }
                    _ => {
                        return Err(PyValueError::new_err(
                            "websocket.send needs exactly one of bytes and text",
                        ));
                    }
                };

                Ok(Some(self.enqueue(py, vec![outgoing])?))
            }
            "websocket.close" => {
                if state.closed || state.body_ended {
                    return Err(PyRuntimeError::new_err(
                        "websocket.close sent after the WebSocket was closed",
                    ));
                }

                let code = match message.get_item("code")? {
                    Some(code) if !code.is_none() => code
                        .extract::<u16>()
                        .map_err(|_| PyTypeError::new_err("websocket.close code must be an int"))?,
                    _ => 1000,
                };

                let reason = match message.get_item("reason")? {
                    Some(reason) if !reason.is_none() => {
                        reason.extract::<String>().map_err(|_| {
                            PyTypeError::new_err("websocket.close reason must be a str")
                        })?
                    }
                    _ => String::new(),
                };

                state.closed = true;

                // Closing before accepting declines the handshake with 403.

                if !state.accepted {
                    state.head_sent = true;
                    state.body_ended = true;
                    return Ok(Some(self.enqueue(
                        py,
                        vec![
                            Outgoing::Head {
                                status: 403,
                                reason: String::new(),
                                headers: vec![(b"content-length".to_vec(), b"0".to_vec())],
                                flush: pb::FlushPolicy::Unspecified,
                            },
                            Outgoing::Finished,
                        ],
                    )?));
                }

                Ok(Some(self.enqueue(
                    py,
                    vec![Outgoing::Close {
                        code,
                        reason,
                        draining: false,
                    }],
                )?))
            }
            "websocket.http.response.start" | "websocket.http.response.body" => {
                if state.accepted {
                    return Err(PyRuntimeError::new_err(format!(
                        "{kind} sent after the WebSocket was accepted"
                    )));
                }

                // The websocket.http.response extension: an ordinary
                // response declines the handshake.

                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// Answer the upgrade with an empty response of this status.
    fn decline(&self, py: Python<'_>, status: u32) {
        let mut state = self.state.lock().expect("send state poisoned");
        state.head_sent = true;
        state.body_ended = true;
        state.closed = true;
        drop(state);

        let _ = self.enqueue(
            py,
            vec![
                Outgoing::Head {
                    status,
                    reason: String::new(),
                    headers: vec![(b"content-length".to_vec(), b"0".to_vec())],
                    flush: pb::FlushPolicy::Unspecified,
                },
                Outgoing::Finished,
            ],
        );
    }
}

#[pymethods]
impl Channel {
    /// Return a future for the next event: `http.request` with a body
    /// chunk, then `http.disconnect` once the client has gone or the
    /// response is complete.
    fn receive(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if self.handed_to_wsgi() {
            return Err(PyRuntimeError::new_err(
                "receive() called after the request was handed to WSGI",
            ));
        }

        // The application is reading: the client may send the body it is
        // holding back (section 5.5).

        if self.announce.swap(false, Ordering::Relaxed) {
            let _ = self.tx.try_send(Outgoing::Continue);
        }

        // Complete the future now when a message is already there, else
        // leave it for when the link has one.

        let future = self
            .event_loop
            .bind(py)
            .call_method0(intern!(py, "create_future"))?;
        let mut inbox = self.receiver.inbox();

        if let Some(message) = self.receiver.next(&mut inbox) {
            drop(inbox);
            self.receiver.give(&future, &message)?;
        } else {
            inbox.waiter = Some(future.clone().unbind());
        }

        Ok(future.unbind())
    }

    /// The request's task runs on the event loop for the first time
    /// (section 5.3): its wait for the loop is over. Returns false for a
    /// request the edge gave up meanwhile, which is ended here and not
    /// started, since nobody wants its response (section 5.5).
    fn running(&self, py: Python<'_>) -> bool {
        self.off_the_loop();

        if let Some(timing) = &self.timing {
            timing.running();
        }

        if !self.receiver.inbox().closed {
            return true;
        }

        self.state.lock().expect("send state poisoned").body_ended = true;
        let _ = self.enqueue(py, vec![crate::link::given_up(), Outgoing::Finished]);
        false
    }

    /// Take one response message. Returns None when it was queued, or a
    /// future to await when the writer is behind.
    fn send(&self, py: Python<'_>, message: &Bound<'_, PyDict>) -> PyResult<Option<Py<PyAny>>> {
        if self.handed_to_wsgi() {
            return Err(PyRuntimeError::new_err(
                "send() called after the request was handed to WSGI",
            ));
        }

        let kind = message
            .get_item("type")?
            .ok_or_else(|| PyTypeError::new_err("ASGI message has no type"))?
            .extract::<String>()
            .map_err(|_| PyTypeError::new_err("ASGI message type must be a str"))?;

        let mut state = self.state.lock().expect("send state poisoned");

        if self.receiver.grpc {
            return self.send_grpc(py, &kind, message, &mut state);
        }

        if self.receiver.websocket
            && let Some(result) = self.send_websocket(py, &kind, message, &mut state)?
        {
            return Ok(result);
        }
        let kind = kind.strip_prefix("websocket.").unwrap_or(&kind).to_owned();

        match kind.as_str() {
            "http.response.start" => {
                if state.head_sent {
                    return Err(PyRuntimeError::new_err(
                        "http.response.start sent after the response started",
                    ));
                }

                let status = message
                    .get_item("status")?
                    .ok_or_else(|| PyTypeError::new_err("http.response.start has no status"))?
                    .extract::<i64>()
                    .map_err(|_| {
                        PyTypeError::new_err("http.response.start status must be an int")
                    })?;

                if !(100..600).contains(&status) {
                    return Err(PyValueError::new_err(format!(
                        "invalid HTTP status {status}"
                    )));
                }

                let headers = match message.get_item("headers")? {
                    Some(headers) => validate_headers(&headers)?,
                    None => Vec::new(),
                };

                state.head_sent = true;
                drop(state);
                let flush = wsgi::flush_policy(&headers);

                // Section 7.6: a response that streams runs as long as it
                // needs to.

                if flush == pb::FlushPolicy::Immediate {
                    self.shared.request_exempt(self.request);
                }

                self.enqueue(
                    py,
                    vec![Outgoing::Head {
                        status: status as u32,
                        reason: String::new(),
                        headers,
                        flush,
                    }],
                )
            }
            "http.response.body" => {
                if !state.head_sent {
                    return Err(PyRuntimeError::new_err(
                        "http.response.body sent before http.response.start",
                    ));
                }

                if state.body_ended {
                    return Err(PyRuntimeError::new_err(
                        "http.response.body sent after the response was completed",
                    ));
                }

                let more = match message.get_item("more_body")? {
                    Some(more) => more.is_truthy()?,
                    None => false,
                };

                let mut items = Vec::with_capacity(2);

                if let Some(body) = message.get_item("body")? {
                    let Ok(body) = body.cast::<PyBytes>() else {
                        return Err(PyTypeError::new_err(
                            "http.response.body body must be bytes",
                        ));
                    };

                    if !body.as_bytes().is_empty() {
                        items.push(Outgoing::Body(wsgi::bytes_from_py(body)));
                    }
                }

                // The last chunk ends the response, whatever the application
                // does afterwards.

                if !more {
                    state.body_ended = true;
                    items.push(Outgoing::Finished);
                }

                drop(state);
                self.enqueue(py, items)
            }
            "http.response.pathsend" | "http.response.zerocopysend" => {
                if self.receiver.websocket {
                    return Err(PyRuntimeError::new_err(format!(
                        "{kind} is not advertised in scope['extensions'] and cannot be sent"
                    )));
                }

                if !state.head_sent {
                    return Err(PyRuntimeError::new_err(format!(
                        "{kind} sent before http.response.start"
                    )));
                }

                if state.body_ended {
                    return Err(PyRuntimeError::new_err(format!(
                        "{kind} sent after the response was completed"
                    )));
                }

                let (fd, offset, length, more) = if kind == "http.response.pathsend" {
                    let (fd, length) = open_path(py, message)?;
                    (fd, 0, length, false)
                } else {
                    zerocopy_range(py, message)?
                };
                let mut items = vec![Outgoing::File {
                    fd,
                    offset,
                    length,
                    more,
                }];

                if !more {
                    state.body_ended = true;
                    items.push(Outgoing::Finished);
                }

                drop(state);
                self.enqueue(py, items)
            }
            "http.response.trailers" => Err(PyRuntimeError::new_err(format!(
                "{kind} is not advertised in scope['extensions'] and cannot be sent"
            ))),
            other => Err(PyRuntimeError::new_err(format!(
                "unexpected ASGI message type {other:?} on an http connection"
            ))),
        }
    }

    /// Record that the application returned. A response that never
    /// started, or never finished, is an error the edge reports; a
    /// WebSocket left open is closed, and one never accepted is declined.
    fn finish(&self, py: Python<'_>) {
        // Section 6.14: a request handed to WSGI is finished there.

        if self.handed_to_wsgi() {
            return;
        }

        let state = self.state.lock().expect("send state poisoned");
        let (head_sent, body_ended) = (state.head_sent, state.body_ended);
        let (accepted, closed) = (state.accepted, state.closed);
        drop(state);

        if body_ended || closed {
            return;
        }

        if accepted {
            let _ = self.enqueue(
                py,
                vec![Outgoing::Close {
                    code: 1000,
                    reason: String::new(),
                    draining: false,
                }],
            );
            return;
        }

        if self.receiver.websocket && !head_sent {
            self.decline(py, 403);
            return;
        }

        let error = if head_sent {
            "the application returned before completing the response"
        } else {
            "the application returned without sending a response"
        };
        self.abort(py, error, "app_error", String::new());
    }

    /// Fail the response because the application raised, or because the
    /// soft timeout cancelled it. `detail` is the formatted traceback,
    /// shown by the edge in development mode when no output had reached
    /// it.
    fn fail(&self, py: Python<'_>, detail: String) {
        if self.handed_to_wsgi() {
            return;
        }

        let state = self.state.lock().expect("send state poisoned");
        let (body_ended, accepted, closed) = (state.body_ended, state.accepted, state.closed);
        drop(state);

        if body_ended || closed {
            return;
        }

        // An accepted WebSocket ends with 1011; anything else is a 500,
        // or a 504 for a timeout.

        if accepted {
            let _ = self.enqueue(
                py,
                vec![Outgoing::Close {
                    code: 1011,
                    reason: "internal error".to_owned(),
                    draining: false,
                }],
            );
            return;
        }

        if self.timed_out()
            && let Some(timeout) = self.shared.soft_timeout.as_ref()
        {
            let message = format!(
                "the request ran past the soft timeout of {}",
                wsgi::describe_seconds(timeout.after)
            );
            self.abort(py, &message, "soft_timeout", detail);
            return;
        }

        self.abort(
            py,
            "the application raised an exception",
            "app_error",
            detail,
        );
    }

    /// Note the task the runner started for this request, so the soft
    /// timeout can cancel it.
    fn started(&self, task: Py<PyAny>) {
        *self.task.lock().expect("task poisoned") = Some(task);
    }

    /// Whether the soft timeout has cancelled the request's task.
    fn timed_out(&self) -> bool {
        self.timed_out.load(Ordering::SeqCst)
    }
}

/// Build the dictionary the application receives for a message.
/// `http.response.pathsend`: the file at `path`, opened as the
/// application's user, and its size.
fn open_path(py: Python<'_>, message: &Bound<'_, PyDict>) -> PyResult<(std::os::fd::OwnedFd, u64)> {
    let path = message
        .get_item("path")?
        .ok_or_else(|| PyTypeError::new_err("http.response.pathsend has no path"))?;
    let path = py
        .import(pyo3::intern!(py, "os"))?
        .call_method1(pyo3::intern!(py, "fsdecode"), (path,))?
        .extract::<String>()
        .map_err(|_| PyTypeError::new_err("http.response.pathsend path must be a path"))?;
    let file = std::fs::File::open(&path).map_err(|error| {
        pyo3::exceptions::PyOSError::new_err(format!("http.response.pathsend: {path}: {error}"))
    })?;
    let metadata = file.metadata().map_err(|error| {
        pyo3::exceptions::PyOSError::new_err(format!("http.response.pathsend: {path}: {error}"))
    })?;

    if !metadata.is_file() {
        return Err(pyo3::exceptions::PyOSError::new_err(format!(
            "http.response.pathsend: {path} is not a regular file"
        )));
    }

    Ok((file.into(), metadata.len()))
}

/// `http.response.zerocopysend`: a duplicate of the file's descriptor with
/// the range to send and whether body chunks follow.
fn zerocopy_range(
    py: Python<'_>,
    message: &Bound<'_, PyDict>,
) -> PyResult<(std::os::fd::OwnedFd, u64, u64, bool)> {
    use std::os::fd::BorrowedFd;

    let file = message
        .get_item("file")?
        .ok_or_else(|| PyTypeError::new_err("http.response.zerocopysend has no file"))?;
    let raw = file
        .call_method0(pyo3::intern!(py, "fileno"))?
        .extract::<i32>()
        .map_err(|_| PyTypeError::new_err("http.response.zerocopysend file has no descriptor"))?;

    if raw < 0 {
        return Err(PyValueError::new_err(
            "http.response.zerocopysend file has no descriptor",
        ));
    }

    // SAFETY: the descriptor is the application's open file, alive for the
    // call since the message holding the file object is.

    let copy = std::fs::File::from(unsafe { BorrowedFd::borrow_raw(raw) }.try_clone_to_owned()?);
    let metadata = copy.metadata()?;

    if !metadata.is_file() {
        return Err(PyValueError::new_err(
            "http.response.zerocopysend file is not a regular file",
        ));
    }

    let optional = |name: &str| -> PyResult<Option<u64>> {
        match message.get_item(name)? {
            Some(value) if !value.is_none() => value.extract::<u64>().map(Some).map_err(|_| {
                PyTypeError::new_err(format!(
                    "http.response.zerocopysend {name} must be a non-negative int"
                ))
            }),
            _ => Ok(None),
        }
    };

    // The range: from the given offset, else the file's position, for
    // the given count, else the rest of the file.

    let offset = match optional("offset")? {
        Some(offset) => offset,
        None => file
            .call_method0(pyo3::intern!(py, "tell"))
            .and_then(|value| value.extract::<u64>())
            .unwrap_or(0),
    };

    let rest = metadata.len().saturating_sub(offset);
    let count = optional("count")?.map_or(rest, |count| count.min(rest));

    let more = match message.get_item("more_body")? {
        Some(more) => more.is_truthy()?,
        None => false,
    };

    Ok((copy.into(), offset, count, more))
}

fn message_dict<'py>(
    py: Python<'py>,
    message: &Message,
    websocket: bool,
    grpc: bool,
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);

    // Section 6.13: a gRPC call receives whole messages, the end of the
    // request stream, and grpc.disconnect when the call is over.

    if grpc {
        match message {
            Message::Received { data, .. } => {
                dict.set_item("type", "grpc.message")?;
                dict.set_item("message", PyBytes::new(py, data))?;
            }
            Message::End => dict.set_item("type", "grpc.end")?,
            _ => dict.set_item("type", "grpc.disconnect")?,
        }

        return Ok(dict);
    }

    match message {
        Message::Body { data, more } => {
            dict.set_item("type", "http.request")?;
            dict.set_item("body", PyBytes::new(py, data))?;
            dict.set_item("more_body", *more)?;
        }
        Message::Connect => {
            dict.set_item("type", "websocket.connect")?;
        }
        Message::Received { data, text } => {
            dict.set_item("type", "websocket.receive")?;

            if *text {
                dict.set_item("text", String::from_utf8_lossy(data).as_ref())?;
                dict.set_item("bytes", py.None())?;
            } else {
                dict.set_item("bytes", PyBytes::new(py, data))?;
                dict.set_item("text", py.None())?;
            }
        }
        Message::Disconnect { code, reason } if websocket => {
            dict.set_item("type", "websocket.disconnect")?;
            dict.set_item("code", *code)?;
            dict.set_item("reason", reason)?;
        }
        Message::Disconnect { .. } | Message::End => {
            dict.set_item("type", "http.disconnect")?;
        }
    }

    Ok(dict)
}

/// Check the headers of http.response.start: an iterable of (bytes, bytes)
/// pairs with token names and values free of CR and LF.
fn validate_headers(headers: &Bound<'_, PyAny>) -> PyResult<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = Vec::new();

    for item in headers.try_iter()? {
        // Each header is a two-item iterable of bytes.

        let item = item?;
        let mut parts = item.try_iter()?;
        let (Some(name), Some(value), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(PyValueError::new_err(
                "each header must be a (name, value) pair",
            ));
        };
        let (name, value) = (name?, value?);
        let (Ok(name), Ok(value)) = (name.cast::<PyBytes>(), value.cast::<PyBytes>()) else {
            return Err(PyTypeError::new_err(
                "header names and values must be bytes",
            ));
        };
        let name = name.as_bytes().to_vec();
        let value = value.as_bytes().to_vec();

        // The same rules as start_response applies to WSGI headers.

        if name.is_empty() {
            return Err(PyValueError::new_err("header name is empty"));
        }

        if name.iter().any(|&byte| byte <= b' ' || byte == 0x7f) {
            return Err(PyValueError::new_err(format!(
                "header name contains a space or control character: {:?}",
                String::from_utf8_lossy(&name)
            )));
        }

        if value.contains(&b'\r') || value.contains(&b'\n') {
            return Err(PyValueError::new_err(format!(
                "header value contains a carriage return or line feed: {:?}",
                String::from_utf8_lossy(&value)
            )));
        }

        if name.eq_ignore_ascii_case(b"content-length") {
            let text = std::str::from_utf8(&value).unwrap_or("");

            if text.trim().parse::<u64>().is_err() {
                return Err(PyValueError::new_err(format!(
                    "invalid Content-Length header value {text:?}"
                )));
            }
        }

        out.push((name, value));
    }

    Ok(out)
}

/// Build the http, websocket or grpc scope (Appendix D.2) from the request head.
pub(crate) fn build_scope<'py>(
    py: Python<'py>,
    head: &pb::RequestHead,
    uploads: &[RawFd],
) -> PyResult<Bound<'py, PyDict>> {
    let websocket = head.scope == pb::Scope::Websocket as i32;
    let grpc = head.scope == pb::Scope::Grpc as i32;
    let scope = PyDict::new(py);

    let kind = if websocket {
        "websocket"
    } else if grpc {
        "grpc"
    } else {
        "http"
    };
    scope.set_item("type", kind)?;
    let asgi = PyDict::new(py);
    asgi.set_item("version", "3.0")?;
    asgi.set_item("spec_version", "2.4")?;
    scope.set_item("asgi", asgi)?;

    // The request line, as ASGI wants it: the path decoded, the raw path
    // and query as bytes, the mount prefix as root_path.

    let version = match head.http_version.as_str() {
        "HTTP/2.0" | "HTTP/2" => "2",
        "HTTP/3.0" | "HTTP/3" => "3",
        "HTTP/1.0" => "1.0",
        _ => "1.1",
    };

    scope.set_item("http_version", version)?;

    let scheme = if head.scheme.is_empty() {
        "http"
    } else {
        head.scheme.as_str()
    };

    if websocket {
        scope.set_item("scheme", if scheme == "https" { "wss" } else { "ws" })?;
    } else {
        scope.set_item("method", &head.method)?;
        scope.set_item("scheme", scheme)?;
    }
    let path = wsgi::percent_decode(&head.raw_path);
    scope.set_item("path", String::from_utf8_lossy(&path).as_ref())?;
    scope.set_item("raw_path", PyBytes::new(py, &head.raw_path))?;
    scope.set_item("query_string", PyBytes::new(py, &head.query))?;

    // The root path is decoded as the path is, so the path begins with
    // it; the edge sends it percent-encoded.

    let root_path = wsgi::percent_decode(head.script_name.as_bytes());
    scope.set_item("root_path", String::from_utf8_lossy(&root_path).as_ref())?;

    // Headers as (name, value) byte pairs, names already lower case. A body
    // the edge holds whole, an upload's form, has a length the head
    // carries; one streamed without a length has none (section 4.6).

    let headers = PyList::empty(py);
    let mut has_length = false;
    let mut subprotocols: Vec<String> = Vec::new();

    for header in &head.headers {
        has_length |= header.name.eq_ignore_ascii_case(b"content-length");

        if header.name.eq_ignore_ascii_case(b"sec-websocket-protocol") {
            let offered = String::from_utf8_lossy(&header.value);
            subprotocols.extend(offered.split(',').map(|name| name.trim().to_owned()));
        }

        headers.append(PyTuple::new(
            py,
            [
                PyBytes::new(py, &header.name),
                PyBytes::new(py, &header.value),
            ],
        )?)?;
    }

    if let Some(length) = head.content_length
        && !has_length
    {
        headers.append(PyTuple::new(
            py,
            [
                PyBytes::new(py, b"content-length"),
                PyBytes::new(py, length.to_string().as_bytes()),
            ],
        )?)?;
    }
    scope.set_item("headers", headers)?;

    if websocket {
        scope.set_item("subprotocols", subprotocols)?;
    }

    // The peers, and the state the runner fills from the lifespan.

    scope.set_item(
        "client",
        head.client
            .as_ref()
            .map(|peer| (peer.address.as_str(), peer.port)),
    )?;
    scope.set_item(
        "server",
        head.server.as_ref().map(|peer| {
            let name = if head.server_name.is_empty() {
                peer.address.as_str()
            } else {
                head.server_name.as_str()
            };
            (name, peer.port)
        }),
    )?;
    scope.set_item("state", PyDict::new(py))?;

    // Muru's own values live under extensions, with the names of the
    // matching environ keys.

    let muru = PyDict::new(py);
    muru.set_item("request_id", &head.request_id)?;

    if head.max_body_size != 0 {
        muru.set_item("max_body_size", head.max_body_size)?;
    }

    // Section 4.6: a body the edge decoded, with the coding it had and
    // the length the client declared for it as sent, when it did.

    if !head.request_encoding.is_empty() {
        muru.set_item("request_encoding", &head.request_encoding)?;

        if let Some(length) = head.received_length {
            muru.set_item("encoded_length", length)?;
        }
    }

    // Section 7.6: when the edge gives up on the request, in seconds
    // since the epoch, which a gRPC call's time_remaining() reads too
    // (section 6.13).

    if head.deadline_unix_ms != 0 {
        muru.set_item("request_deadline", head.deadline_unix_ms as f64 / 1000.0)?;
    }

    // Section 4.11: the files the edge stored, read through
    // muru.uploads.files(), and the precheck that comes before them.

    if !head.uploads.is_empty() {
        muru.set_item(
            "uploads",
            crate::uploads::describe(py, &head.uploads, uploads)?,
        )?;
    }

    if head.precheck {
        muru.set_item("upload_precheck", true)?;
    }

    // Sections 4.14 and 4.15: the client's class, and the route's site
    // mode when it has one.

    if !head.client_class.is_empty() {
        muru.set_item("client_class", &head.client_class)?;
    }

    if !head.mode.is_empty() {
        muru.set_item("site_mode", &head.mode)?;
    }

    // Sections 4.10, 4.12 and 4.16 (issue 1237): a request the edge made
    // for itself says which kind it is and what the client asked for.

    if let Some(internal) = &head.internal {
        muru.set_item("subrequest", &internal.subrequest)?;
        muru.set_item("original_method", &internal.original_method)?;

        // The path is decoded as the scope's own path is.

        let original = wsgi::percent_decode(internal.original_path.as_bytes());
        muru.set_item("original_path", String::from_utf8_lossy(&original).as_ref())?;
        muru.set_item("original_query", &internal.original_query)?;
        muru.set_item("original_host", &internal.original_host)?;

        if internal.original_status != 0 {
            muru.set_item("original_status", internal.original_status)?;
        }

        if !internal.error_reason.is_empty() {
            muru.set_item("error_reason", &internal.error_reason)?;
        }
    }

    // Section 4.23: a client's request a rewrite rule sent here says
    // whose rule did and what the client asked for.

    if let Some(rewritten) = &head.rewritten {
        muru.set_item("rewritten_by", &rewritten.by)?;
        muru.set_item("original_method", &rewritten.original_method)?;

        let original = wsgi::percent_decode(rewritten.original_path.as_bytes());
        muru.set_item("original_path", String::from_utf8_lossy(&original).as_ref())?;
        muru.set_item("original_query", &rewritten.original_query)?;
        muru.set_item("original_host", &rewritten.original_host)?;
    }

    if let Some(proxy) = &head.proxy {
        muru.set_item("proxy_addr", &proxy.address)?;
    }

    if let Some(tls) = &head.tls {
        let details = PyDict::new(py);
        details.set_item("version", &tls.version)?;
        details.set_item("cipher", &tls.cipher)?;
        details.set_item("server_name", &tls.server_name)?;
        details.set_item("alpn", &tls.alpn)?;
        details.set_item("ja4", &tls.ja4)?;
        muru.set_item("tls", details)?;
    }

    let extensions = PyDict::new(py);
    extensions.set_item("muru", muru)?;

    if websocket {
        // Declining the handshake with a full response (section 5.6).

        extensions.set_item("websocket.http.response", PyDict::new(py))?;
    } else {
        // Section 6.6: the file extensions, served as FILE frames.

        extensions.set_item("http.response.pathsend", PyDict::new(py))?;
        extensions.set_item("http.response.zerocopysend", PyDict::new(py))?;
    }

    scope.set_item("extensions", extensions)?;

    Ok(scope)
}

/// What a request's scope offers for handing it to WSGI (section 6.14).
pub struct Offer {
    /// The request's mount has `handoff = "wsgi"`.
    pub enabled: bool,
    /// The mount's own threads for handoffs, else the shared pool's.
    pub pool: Option<Arc<crate::pool::Pool>>,
    /// The soft timeout's way into the bridge waits of the WSGI side.
    pub interrupt: Arc<crate::pool::Interrupt>,
}

/// Put the `asgi_to_wsgi` object among the scope's Muru extensions.
#[allow(clippy::too_many_arguments)] // one call site; each argument is a distinct part of the request
fn add_handoff(
    py: Python<'_>,
    scope: &Bound<'_, PyDict>,
    shared: &Arc<Shared>,
    head: &Arc<pb::RequestHead>,
    uploads: &[RawFd],
    channel: &Bound<'_, Channel>,
    request: u64,
    offer: Offer,
) -> PyResult<()> {
    let state = scope
        .get_item("state")?
        .ok_or_else(|| PyRuntimeError::new_err("the scope has no state"))?
        .cast_into::<PyDict>()?;
    let bridge = crate::handoff::AsgiToWsgi::new(
        offer.enabled,
        Arc::clone(head),
        uploads,
        state.unbind(),
        channel.clone().unbind(),
        Arc::clone(shared),
        request,
        offer.interrupt,
        offer.pool,
    );
    let muru = scope
        .get_item("extensions")?
        .and_then(|extensions| extensions.get_item("muru").ok())
        .ok_or_else(|| PyRuntimeError::new_err("the scope has no Muru extensions"))?;
    muru.set_item("asgi_to_wsgi", Bound::new(py, bridge)?)
}

/// What starting a request on the event loop needs.
pub(crate) struct Request {
    pub shared: Arc<Shared>,
    /// Called on the loop with the scope and the channel.
    pub runner: Arc<Py<PyAny>>,
    pub head: Arc<pb::RequestHead>,
    /// The descriptors of the uploads, which the request's task on the link
    /// keeps open.
    pub uploads: Vec<RawFd>,
    /// Where the request's output goes.
    pub tx: mpsc::Sender<Outgoing>,
    /// The request's id in the shared state.
    pub id: u64,
    pub offer: Offer,
    /// Its record, when the edge asked for one, whose log records are kept
    /// from the start on.
    pub trace: Option<Arc<crate::record::Trace>>,
    /// Where its time goes.
    pub timing: Arc<crate::timing::Timing>,
    /// The link's runtime, which its waits run on.
    pub runtime: tokio::runtime::Handle,
}

/// Where the channel of a request goes once it is started, or why it could
/// not be.
pub(crate) type Reply = tokio::sync::oneshot::Sender<Result<Py<Channel>, String>>;

/// A request to start, and who asks.
pub(crate) struct Start {
    pub request: Request,
    pub reply: Reply,
}

impl Request {
    /// Build the request's scope and channel, for the loop to start its task
    /// with. The calling thread was there to do it from `ready`, and then
    /// waited `waited` for the GIL.
    pub(crate) fn start(
        self,
        py: Python<'_>,
        ready: Ready,
        waited: std::time::Duration,
    ) -> Result<Started, String> {
        let shared = self.shared;

        let Some(asgi) = &shared.asgi else {
            return Err("the worker has no event loop".to_owned());
        };

        crate::signals::GIL_WAIT.record(waited);

        if let Some(trace) = &self.trace {
            crate::record::start_logs(py, &self.head.request_id, trace);
        }

        let channel = Channel::new(
            py,
            asgi,
            self.tx,
            &self.head,
            Arc::clone(&shared),
            self.id,
            self.runtime,
        );

        // Section 5.3: this thread had the request, then waited for the GIL.

        if let Some(trace) = &channel.trace {
            trace.gil(ready.at, waited);
        }

        self.timing.picked_up(ready.mono_ns, waited);

        let channel = Bound::new(py, channel).map_err(|error| error.to_string())?;
        shared.request_channel(self.id, channel.clone().unbind());
        let scope =
            build_scope(py, &self.head, &self.uploads).map_err(|error| error.to_string())?;

        // Section 6.14: every http scope can hand its request to WSGI, and
        // says so with an error when the mount does not enable it.

        if self.head.scope == pb::Scope::Http as i32 {
            add_handoff(
                py,
                &scope,
                &shared,
                &self.head,
                &self.uploads,
                &channel,
                self.id,
                self.offer,
            )
            .map_err(|error| error.to_string())?;
        }

        // The scope is built; from here the request waits for the event
        // loop to run its task.

        self.timing.scheduled();
        channel.get().on_the_loop();

        Ok(Started {
            runner: self.runner,
            scope: scope.unbind(),
            channel: channel.unbind(),
        })
    }
}

/// A request whose task the event loop is to start.
pub(crate) struct Started {
    runner: Arc<Py<PyAny>>,
    scope: Py<PyDict>,
    channel: Py<Channel>,
}

impl Started {
    pub(crate) fn channel(&self, py: Python<'_>) -> Py<Channel> {
        self.channel.clone_ref(py)
    }
}

impl Wake for Started {
    fn run(&self, py: Python<'_>) {
        if let Err(error) = self.runner.call1(py, (&self.scope, &self.channel)) {
            wsgi::report(py, &error, "starting the request on the event loop failed");
            self.channel.get().fail(py, wsgi::describe(py, &error));
        }
    }
}
