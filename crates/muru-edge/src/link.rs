//! The edge side of the worker link: a pool of persistent connections per
//! worker, each carrying one request at a time (design specification
//! section 5).
//!
//! A worker's pool is bounded by its slot count, so the number of requests
//! in flight at a worker never exceeds what it can run. A request takes a
//! connection, writes a REQUEST frame and then BODY frames, reads RESPONSE
//! and BODY frames back, and returns the connection to the pool once both
//! directions have ended. When the response ends before the request body
//! has been sent, or the client goes away, the edge sends ABORT instead of
//! the rest of the body, so the connection is reusable at once. A connection
//! that fails is dropped and replaced on the next use.
//!
//! Bodies with a declared length stream through; a body without one is
//! read in full before a connection is taken, so the application sees
//! CONTENT_LENGTH (section 4.6). A client waiting on Expect: 100-continue
//! is told to send a streamed body only once the worker's CONTINUE frame
//! says the application is reading it.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Seek as _};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, StreamBody};
use hyper::body::{Body, Frame};
use muru_proto::buffers;
use muru_proto::frame::{self, flag, kind};
use muru_proto::reader::LinkReader;
use muru_proto::socket::{self, LinkWriter};
use muru_proto::worker::v1 as pb;
use prost::Message;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};

use crate::access::{AccessLog, Record};
use crate::body::{Cut, Encoded, Undeclared};
use crate::errors::{self, Negotiation, Problem};
use crate::metrics::GroupTallies;
use crate::routing::{RedirectFlags, Sendfile};
use crate::{BoxError, Limits, ResponseBody, close_after, request_head};

/// After the response has ended, this much of an unread request body is
/// read and discarded so the client connection can be kept alive; beyond
/// it, or after the delay, the connection is closed instead (section 4.6).
const DISCARD_LIMIT: usize = 1024 * 1024;
const DISCARD_DELAY: Duration = Duration::from_secs(2);

/// How long the end of a response waits for the request body to be read
/// or given up: the discard's delay, and a second for a body pump still
/// writing to the worker when the response ended.
const SETTLE_WAIT: Duration = Duration::from_secs(3);

/// How much of a request body passed on as it arrives the edge keeps,
/// once written to a worker, until the response head arrives (section
/// 4.8, ADR 0095): a request a stopping worker answers STOPPING is sent
/// again with it while all that was written is kept. A body only flows
/// to a worker that holds a slot for it, so what is kept is bounded by
/// the workers' capacity, and the limit is the discard's.
pub(crate) const REPLAY_LIMIT: usize = DISCARD_LIMIT;

/// How long a request answered STOPPING waits for its body pump to stop
/// and leave what it has not read.
const RECALL_WAIT: Duration = Duration::from_secs(1);

/// How long a worker has to answer HELLO on a new connection. A worker
/// that is stopped or frozen accepts the connection but never answers, and
/// without a bound a snapshot naming it would never be applied (section
/// 5.1).
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest request body accepted by default (max_body_size in section 4.6, with
/// the same default as mod_wsgi-express). A declared length beyond it is
/// refused before anything is read; an undeclared one as soon as it is
/// exceeded.
pub const DEFAULT_MAX_BODY_SIZE: u64 = 10 * 1024 * 1024;

pub(crate) type Reader = LinkReader;
pub(crate) type Writer = LinkWriter;

/// One idle connection to a worker.
pub(crate) struct Conn {
    pub(crate) reader: Reader,
    pub(crate) writer: Writer,
    /// The process ID the worker gave in its HELLO here (issue 1452):
    /// one that starts again may listen where the one before it did, so
    /// it is the connection that says which process has a request. None
    /// for a worker of an earlier version.
    pub(crate) pid: Option<u32>,
}

/// How long a connection stays idle in a worker's pool before it is
/// closed (section 5.1, issue 1369). The pool hands out the connection
/// used last, so one that has waited this long is one the last minute's
/// requests never needed at once: a minute spans the gaps of ordinary
/// traffic, so steady load opens nothing again, and is soon enough that
/// a burst's descriptors and buffers, here and in the worker, are not
/// held for as long as the worker lives.
const IDLE_CLOSE_AFTER: Duration = Duration::from_secs(60);

/// How many of the connections idle in a worker's pool are kept however
/// long they wait, beside those in use when the pool is looked through,
/// so the first requests after a quiet time, and a little more load
/// than there was, open none: a page and the few requests a browser
/// makes beside it. Each costs a descriptor and a read buffer at both
/// ends.
const IDLE_KEPT: usize = 4;

/// How often a worker's pool is looked through for connections to
/// close. One look for each worker, not a timer for each connection: a
/// connection is closed between `IDLE_CLOSE_AFTER` and this much later.
const IDLE_SWEEP_EVERY: Duration = Duration::from_secs(10);

/// A connection idle in a worker's pool, and since when.
struct Idle {
    conn: Conn,
    since: Instant,
}

/// The idle connections kept to one worker, as a stack: the one put
/// back last is at the back and is taken first, so the ones the load
/// does not need sink to the front, oldest first, where the sweep finds
/// them. The order is also the order of `since`.
#[derive(Default)]
struct IdlePool {
    idle: Mutex<VecDeque<Idle>>,
}

impl IdlePool {
    /// The connection put back most recently.
    fn take(&self) -> Option<Conn> {
        let mut idle = self.idle.lock().expect("pool poisoned");
        idle.pop_back().map(|idle| idle.conn)
    }

    /// Keep a connection for the next request.
    fn put(&self, conn: Conn) {
        self.put_at(conn, Instant::now());
    }

    /// [`IdlePool::put`] at a given time.
    fn put_at(&self, conn: Conn, since: Instant) {
        let mut idle = self.idle.lock().expect("pool poisoned");
        idle.push_back(Idle { conn, since });
    }

    /// Close every connection, as for a worker that is stopping or
    /// gone. They are taken under the lock and closed outside it.
    fn clear(&self) {
        let closing = std::mem::take(&mut *self.idle.lock().expect("pool poisoned"));
        drop(closing);
    }

    /// Close the connections that have been idle for `IDLE_CLOSE_AFTER`
    /// at `now`, all but the `IDLE_KEPT` put back last, and say how many
    /// were closed. A request takes a connection under the same lock, so
    /// it has either taken one before this sees it or finds it gone and
    /// takes another or opens one: none is closed in a request's hands.
    /// The closing itself, a system call for each, is done after the
    /// lock is let go.
    fn close_aged(&self, now: Instant) -> usize {
        let closing: Vec<Idle> = {
            let mut idle = self.idle.lock().expect("pool poisoned");
            let spare = idle.len().saturating_sub(IDLE_KEPT);
            let aged = idle
                .iter()
                .take(spare)
                .take_while(|idle| now.saturating_duration_since(idle.since) >= IDLE_CLOSE_AFTER)
                .count();
            let closing = idle.drain(..aged).collect();

            // A burst's worth of room is not kept for the few left.

            if idle.capacity() > 64 && idle.len() * 4 < idle.capacity() {
                idle.shrink_to_fit();
            }

            closing
        };

        closing.len()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.idle.lock().expect("pool poisoned").len()
    }
}

struct WorkerSlots {
    path: PathBuf,
    /// Its index within its group, from HELLO: what the access log, the
    /// requests in flight and the metrics name it by, rather than its
    /// place in the pool, which shifts while a worker is out of routing.
    number: usize,
    /// What the worker called itself in HELLO (wsgi or asgi), informational.
    worker_type: String,
    /// Whether its default mount accepts websocket scopes (section 5.6).
    websockets: bool,
    /// It sends its part of a request's record when asked (section 11.7).
    records: bool,
    /// The named mounts that accept websocket scopes (section 6.14).
    websocket_mounts: Vec<String>,
    /// Its default mount runs on the event loop.
    default_async: bool,
    /// Section 5.1: the count of its shared thread pool, which a request
    /// to anything that runs on a thread is held against; none when
    /// nothing it serves does.
    threads: Option<Side>,
    /// The count of its event loop, which a request to anything that
    /// runs on the loop is held against; none for a worker with no loop.
    event_loop: Option<Side>,
    /// Section 6.7: its named mounts, by name, each with the side it runs
    /// on and the slots of its own when it has them.
    mounts: HashMap<String, MountSlots>,
    /// The gRPC methods its mounts registered, from HELLO (section 6.13).
    grpc: Vec<pb::GrpcMethod>,
    idle: IdlePool,
    /// What its event loop holds, which a worker is chosen by.
    load: Arc<LoopLoad>,
}

/// What a worker's event loop holds, as the choice of a worker reads it
/// (section 4.5, issue 1362). A place of the loop's concurrency is taken
/// alike by a request that computes and by an event stream or a
/// WebSocket that stays open and idle, so the places taken do not say
/// how much work the loop has. The two are counted apart here: a
/// request goes to the worker with the fewest ordinary requests on its
/// loop, and the connections that stay open decide only between workers
/// level on those, so they spread as well.
#[derive(Default)]
struct LoopLoad {
    /// Requests on the loop that are not known to stay open: every
    /// request until its response says otherwise, a long poll among
    /// them, which looks like any slow request until it ends.
    requests: AtomicUsize,
    /// Connections on the loop that stay open: an accepted WebSocket,
    /// and a response with a `text/event-stream` head.
    streams: AtomicUsize,
}

impl LoopLoad {
    fn count(&self, held: Held) -> Option<&AtomicUsize> {
        match held {
            Held::Elsewhere => None,
            Held::Request => Some(&self.requests),
            Held::Stream => Some(&self.streams),
        }
    }
}

/// How a request counts in its worker's [`LoopLoad`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    /// On a thread, so not on the loop at all.
    Elsewhere,
    /// On the loop, as an ordinary request.
    Request,
    /// On the loop, as a connection that stays open.
    Stream,
}

/// How good a worker is for a request, the lesser the better (section
/// 4.5). A worker with no place free for the request is never preferred
/// to one that has one. Then, for a request to a mount whose views may
/// hand it to the event loop, a worker whose loop has room before one
/// whose loop is full (issue 1376). Then, for a request that runs on
/// the event loop, the fewest ordinary requests on the loop and the
/// fewest connections that stay open; and last the most places free,
/// which is all that tells the workers apart for a request that runs on
/// a thread.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Rank {
    full: bool,
    loop_full: bool,
    requests: usize,
    streams: usize,
    free: std::cmp::Reverse<usize>,
}

/// One side of a worker (section 5.1): how many requests it takes at
/// once, and the count of the places free.
struct Side {
    slots: usize,
    semaphore: Arc<Semaphore>,
    /// Requests handed across to the side while it was full (section
    /// 6.14), which are there over its bound until a place frees.
    over: Arc<AtomicUsize>,
}

impl Side {
    fn new(slots: usize) -> Option<Self> {
        (slots > 0).then(|| Self {
            slots,
            semaphore: Arc::new(Semaphore::new(slots)),
            over: Arc::default(),
        })
    }

    /// Requests the side holds: those with a place, and those handed
    /// across to it while it was full, which have none yet. So the
    /// count is the true one, and passes the side's slots while requests
    /// are over its bound (issue 1376).
    fn busy(&self) -> usize {
        self.slots
            .saturating_sub(self.semaphore.available_permits())
            + self.over.load(Ordering::Relaxed)
    }

    /// Where a request handed to the side is counted.
    fn target(&self) -> Target {
        Target {
            semaphore: Arc::clone(&self.semaphore),
            over: Arc::clone(&self.over),
        }
    }
}

/// The count a request handed across moves to (section 6.14): the
/// side's places, and its count of the requests over them.
struct Target {
    semaphore: Arc<Semaphore>,
    over: Arc<AtomicUsize>,
}

/// A request handed to a side that was full, on its way to a place
/// there.
enum Moving {
    /// Waiting for a place, and counted as over the side's bound.
    Waiting,
    /// It has its place, kept for as long as the request is there.
    Placed { _place: OwnedSemaphorePermit },
    /// The request ended, or moved again, before a place freed.
    Left,
}

/// A named mount on one worker (section 6.7): the side it runs on and,
/// when it has them, slots of its own. For a WSGI mount those are its
/// reserved threads and, for one that borrows, its allowance of the
/// shared pool's; for an ASGI mount, its concurrency, and the open
/// WebSockets it may hold apart from them. A mount without slots of its
/// own is held against its side's count.
struct MountSlots {
    reserved: usize,
    /// The most requests it may have at once, when it has slots of its
    /// own.
    most: usize,
    own: Option<Arc<Semaphore>>,
    allowance: Option<Arc<Semaphore>>,
    connections: Option<Arc<Semaphore>>,
    /// The threads of its own that an ASGI mount's handoffs to WSGI run
    /// on (section 6.14).
    handoff: Option<Side>,
    /// The mount runs its requests on the event loop.
    on_loop: bool,
}

impl WorkerSlots {
    fn new(path: PathBuf, hello: pb::Hello, conn: Conn) -> Self {
        let (threads, event_loop, default_async) = sides(&hello);
        let mounts = hello
            .mount_pools
            .iter()
            .map(|pool| {
                let reserved = usize::try_from(pool.reserved).unwrap_or(usize::MAX);
                let max = usize::try_from(pool.max).unwrap_or(usize::MAX);
                let connections = usize::try_from(pool.connections).unwrap_or(usize::MAX);
                let handoff = usize::try_from(pool.handoff_threads).unwrap_or(usize::MAX);
                let slots = MountSlots {
                    reserved,
                    most: max,
                    own: (max > 0).then(|| Arc::new(Semaphore::new(reserved))),
                    allowance: (max > reserved).then(|| Arc::new(Semaphore::new(max - reserved))),
                    connections: (connections > 0).then(|| Arc::new(Semaphore::new(connections))),
                    handoff: Side::new(handoff),
                    on_loop: pool.on_loop,
                };
                (pool.mount.clone(), slots)
            })
            .collect();

        let slots = Self {
            path,
            number: usize::try_from(hello.worker).unwrap_or(usize::MAX),
            default_async,
            threads,
            event_loop,
            worker_type: hello.worker_type,
            websockets: hello.websockets,
            records: hello.records,
            websocket_mounts: hello.websocket_mounts,
            mounts,
            grpc: hello.grpc_methods,
            idle: IdlePool::default(),
            load: Arc::default(),
        };
        slots.idle.put(conn);
        slots
    }

    /// Whether a request to the mount runs on the event loop (sections
    /// 5.1 and 11.7): what the worker declared for a named mount, and
    /// the default mount's side for the default mount, or for a mount
    /// the worker did not name.
    fn on_loop(&self, mount: &str) -> bool {
        self.mounts
            .get(mount)
            .map_or(self.default_async, |slots| slots.on_loop)
    }

    /// One of the worker's two sides, when it has it.
    fn side(&self, on_loop: bool) -> Option<&Side> {
        if on_loop {
            self.event_loop.as_ref()
        } else {
            self.threads.as_ref()
        }
    }

    /// Section 5.1: the count a request to the mount is held against
    /// when the mount has no slots of its own, or borrows: that of the
    /// side the mount runs on. A worker that declared nothing for that
    /// side holds the request against the side it has.
    fn count(&self, mount: &str) -> &Arc<Semaphore> {
        let on_loop = self.on_loop(mount);

        &self
            .side(on_loop)
            .or_else(|| self.side(!on_loop))
            .expect("a worker has a side")
            .semaphore
    }

    /// The count a request to the mount moves to when it is handed to the
    /// event loop or to the threads (section 6.14): the mount's own
    /// handoff threads, else the worker's side; none when the worker
    /// declared nothing there.
    fn handed_to(&self, to_loop: bool, mount: &str) -> Option<Target> {
        if !to_loop
            && let Some(handoff) = self
                .mounts
                .get(mount)
                .and_then(|slots| slots.handoff.as_ref())
        {
            return Some(handoff.target());
        }

        self.side(to_loop).map(Side::target)
    }

    /// Whether a request to the mount takes a WebSocket upgrade as a
    /// websocket scope (section 6.14).
    fn accepts_websockets(&self, mount: &str) -> bool {
        if mount.is_empty() {
            self.websockets
        } else {
            self.websocket_mounts.iter().any(|name| name == mount)
        }
    }

    /// The slots of one side: the side's own count, the reserved slots
    /// of the mounts that run on it and, for the threads, the pools that
    /// ASGI mounts hand requests to.
    fn slots(&self, on_loop: bool) -> usize {
        self.side(on_loop).map_or(0, |side| side.slots)
            + self
                .mounts
                .values()
                .map(|mount| mount.slots(on_loop))
                .sum::<usize>()
    }

    /// Requests it holds on one side, against the side's own count and
    /// against the slots of the mounts that run on it.
    fn busy(&self, on_loop: bool) -> usize {
        self.side(on_loop).map_or(0, Side::busy)
            + self
                .mounts
                .values()
                .map(|mount| mount.busy(on_loop))
                .sum::<usize>()
    }

    /// Requests it holds, on both sides.
    fn in_flight(&self) -> usize {
        self.busy(false) + self.busy(true)
    }

    /// Slots free for a request to the mount: its own and what it may
    /// borrow, or those of the side it runs on for a mount without slots
    /// of its own. A WebSocket upgrade to a mount that bounds its open
    /// sockets has none free while the mount holds as many as it may.
    fn free(&self, mount: &str, upgrade: bool) -> usize {
        let shared = self.count(mount).available_permits();

        let Some(slots) = self.mounts.get(mount) else {
            return shared;
        };

        if upgrade
            && slots
                .connections
                .as_ref()
                .is_some_and(|connections| connections.available_permits() == 0)
        {
            return 0;
        }

        let Some(own) = slots.own.as_ref() else {
            return shared;
        };

        own.available_permits()
            + slots
                .allowance
                .as_ref()
                .map_or(0, |allowance| allowance.available_permits().min(shared))
    }

    /// Whether a request to the mount is held against the event loop:
    /// the mount runs there and the worker declared a loop.
    fn held_on_loop(&self, mount: &str) -> bool {
        self.on_loop(mount) && self.event_loop.is_some()
    }

    /// Whether a request to the mount may be handed from a thread to the
    /// event loop (section 6.14): the mount runs on threads and has
    /// `handoff = "asgi"`, which is what lets a mount on threads take
    /// websocket scopes, so HELLO says it by naming the mount among
    /// those that do.
    fn hands_to_loop(&self, mount: &str) -> bool {
        !self.on_loop(mount) && self.event_loop.is_some() && self.accepts_websockets(mount)
    }

    /// Whether the event loop's own places are all taken, by requests
    /// sent to it or handed to it.
    fn loop_is_full(&self) -> bool {
        self.event_loop
            .as_ref()
            .is_some_and(|side| side.semaphore.available_permits() == 0)
    }

    /// How good the worker is for a request to the mount (section 4.5).
    fn rank(&self, mount: &str, upgrade: bool) -> Rank {
        let free = self.free(mount, upgrade);

        let (requests, streams) = if self.held_on_loop(mount) {
            (
                self.load.requests.load(Ordering::Relaxed),
                self.load.streams.load(Ordering::Relaxed),
            )
        } else {
            (0, 0)
        };

        Rank {
            full: free == 0,
            loop_full: self.hands_to_loop(mount) && self.loop_is_full(),
            requests,
            streams,
            free: std::cmp::Reverse(free),
        }
    }

    /// A request's hold on the worker, counted in what its loop holds
    /// when the request's mount runs there.
    fn slot(
        &self,
        mount: &str,
        permit: OwnedSemaphorePermit,
        allowance: Option<OwnedSemaphorePermit>,
        connection: Option<OwnedSemaphorePermit>,
    ) -> Slot {
        let held = if self.held_on_loop(mount) {
            Held::Request
        } else {
            Held::Elsewhere
        };

        Slot::new(permit, allowance, connection, Arc::clone(&self.load), held)
    }

    /// Take a slot for a request to the mount, waiting for one: one of
    /// its own first, else a shared one within its allowance, else one
    /// of the side it runs on for a mount without slots of its own. A WebSocket
    /// upgrade to a mount that bounds its open sockets first takes a
    /// place among them, which it keeps once accepted. Says whether the
    /// slot was borrowed.
    async fn take(&self, mount: &str, upgrade: bool) -> io::Result<(Slot, bool)> {
        let closed = |_| io::Error::other("pool closed");
        let slots = self.mounts.get(mount);

        let connection = match slots.and_then(|slots| slots.connections.as_ref()) {
            Some(connections) if upgrade => Some(
                Arc::clone(connections)
                    .acquire_owned()
                    .await
                    .map_err(closed)?,
            ),
            _ => None,
        };

        let shared = self.count(mount);

        let Some(own) = slots.and_then(|slots| slots.own.as_ref()) else {
            let permit = Arc::clone(shared).acquire_owned().await.map_err(closed)?;
            return Ok((self.slot(mount, permit, None, connection), false));
        };

        if let Ok(permit) = Arc::clone(own).try_acquire_owned() {
            return Ok((self.slot(mount, permit, None, connection), false));
        }

        let Some(allowance) = self.mounts[mount].allowance.as_ref() else {
            let permit = Arc::clone(own).acquire_owned().await.map_err(closed)?;
            return Ok((self.slot(mount, permit, None, connection), false));
        };

        let borrowed = async {
            let allowed = Arc::clone(allowance).acquire_owned().await?;
            let permit = Arc::clone(shared).acquire_owned().await?;
            Ok::<_, tokio::sync::AcquireError>((permit, allowed))
        };

        tokio::select! {
            biased;
            permit = Arc::clone(own).acquire_owned() => {
                Ok((self.slot(mount, permit.map_err(closed)?, None, connection), false))
            }
            slot = borrowed => {
                let (permit, allowed) = slot.map_err(closed)?;
                Ok((self.slot(mount, permit, Some(allowed), connection), true))
            }
        }
    }
}

impl MountSlots {
    /// What the mount adds to a side's slots: its reserved slots on the
    /// side it runs on, and on the threads, those its handoffs to WSGI
    /// run on.
    fn slots(&self, on_loop: bool) -> usize {
        let reserved = if self.on_loop == on_loop {
            self.reserved
        } else {
            0
        };

        let handoff = self
            .handoff
            .as_ref()
            .filter(|_| !on_loop)
            .map_or(0, |handoff| handoff.slots);

        reserved + handoff
    }

    /// Requests holding the slots `slots` counts.
    fn busy(&self, on_loop: bool) -> usize {
        let own = self
            .own
            .as_ref()
            .filter(|_| self.on_loop == on_loop)
            .map_or(0, |own| {
                self.reserved.saturating_sub(own.available_permits())
            });

        let handoff = self
            .handoff
            .as_ref()
            .filter(|_| !on_loop)
            .map_or(0, Side::busy);

        own + handoff
    }
}

/// A request's hold on a worker (section 6.7): a slot of the shared pool
/// or of its mount's own, for a borrowed shared slot the place in the
/// mount's allowance it takes, and for a WebSocket upgrade to a mount
/// that bounds its open sockets, its place among them. Dropped, all are
/// given back.
pub(crate) struct Slot {
    permit: Option<OwnedSemaphorePermit>,
    allowance: Option<OwnedSemaphorePermit>,
    connection: Option<OwnedSemaphorePermit>,
    /// A request handed to a side that was full waits for its place
    /// there, ahead of requests not yet dispatched (section 6.14).
    moving: Option<tokio::task::JoinHandle<()>>,
    moved: Option<(Arc<std::sync::Mutex<Moving>>, Arc<AtomicUsize>)>,
    /// What the worker's event loop holds, and how this request counts
    /// in it (section 4.5).
    load: Arc<LoopLoad>,
    held: Held,
}

impl Slot {
    fn new(
        permit: OwnedSemaphorePermit,
        allowance: Option<OwnedSemaphorePermit>,
        connection: Option<OwnedSemaphorePermit>,
        load: Arc<LoopLoad>,
        held: Held,
    ) -> Self {
        let mut slot = Self {
            permit: Some(permit),
            allowance,
            connection,
            moving: None,
            moved: None,
            load,
            held: Held::Elsewhere,
        };
        slot.hold(held);
        slot
    }

    /// Count the request in what the worker's loop holds as `held`, and
    /// no longer as it was counted.
    fn hold(&mut self, held: Held) {
        if let Some(count) = self.load.count(self.held) {
            count.fetch_sub(1, Ordering::Relaxed);
        }

        if let Some(count) = self.load.count(held) {
            count.fetch_add(1, Ordering::Relaxed);
        }

        self.held = held;
    }

    /// The request is a connection that stays open (issue 1362): its
    /// WebSocket was accepted, or its response is an event stream. On
    /// the loop it no longer counts as an ordinary request. On a thread
    /// it holds the thread as any request does, and nothing changes.
    fn long_lived(&mut self) {
        if self.held == Held::Request {
            self.hold(Held::Stream);
        }
    }

    /// The WebSocket was accepted: a socket counted among the mount's
    /// open connections gives its request slot back for the life of the
    /// socket; one on a mount without that bound keeps the slot. Either
    /// is a connection that stays open from here.
    fn accepted(&mut self) {
        self.long_lived();

        if self.connection.is_some() {
            self.permit = None;
            self.allowance = None;
            self.stop_moving();
        }
    }

    /// Section 6.14: the request was handed across, so it counts against
    /// `target` now. A request already running is never held back: when
    /// `target` is full the request takes its place anyway, the side
    /// counts it as over its bound, and the place is taken as soon as
    /// one frees, before any request not yet dispatched gets it.
    fn detach(&mut self, target: &Target, to_loop: bool) {
        if self
            .permit
            .as_ref()
            .is_some_and(|permit| Arc::ptr_eq(permit.semaphore(), &target.semaphore))
        {
            return;
        }

        self.hold(if to_loop {
            Held::Request
        } else {
            Held::Elsewhere
        });

        self.permit = None;
        self.allowance = None;
        self.stop_moving();

        match Arc::clone(&target.semaphore).try_acquire_owned() {
            Ok(permit) => self.permit = Some(permit),
            Err(_) => {
                let moved = Arc::new(std::sync::Mutex::new(Moving::Waiting));
                let into = Arc::clone(&moved);
                let semaphore = Arc::clone(&target.semaphore);
                let over = Arc::clone(&target.over);
                over.fetch_add(1, Ordering::Relaxed);

                self.moving = Some(tokio::spawn(async move {
                    let Ok(permit) = semaphore.acquire_owned().await else {
                        return;
                    };

                    // The place and the count over the bound change
                    // together under the lock, with the request's end.

                    let mut moved = into.lock().expect("slot poisoned");

                    if matches!(*moved, Moving::Waiting) {
                        *moved = Moving::Placed { _place: permit };
                        over.fetch_sub(1, Ordering::Relaxed);
                    }
                }));
                self.moved = Some((moved, Arc::clone(&target.over)));
            }
        }
    }

    /// The request no longer waits for a place on the side it was
    /// handed to: one it was given goes back, and one it had yet to get
    /// is no longer counted as over the side's bound.
    fn stop_moving(&mut self) {
        if let Some(moving) = self.moving.take() {
            moving.abort();
        }

        if let Some((moved, over)) = self.moved.take() {
            let mut moved = moved.lock().expect("slot poisoned");

            if matches!(*moved, Moving::Waiting) {
                over.fetch_sub(1, Ordering::Relaxed);
            }

            *moved = Moving::Left;
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.stop_moving();
        self.hold(Held::Elsewhere);
    }
}

/// What a worker's pool looks like right now (section 5.1): a request is
/// held against the side that runs it, so each side has its own slots
/// and its own count of the busy ones.
#[derive(Debug, Clone)]
pub struct WorkerStatus {
    /// The worker's index within its group, as it said in HELLO.
    pub index: usize,
    /// Its link socket.
    pub path: PathBuf,
    /// The side its default mount runs on, as it said in HELLO: wsgi or
    /// asgi.
    pub worker_type: String,
    /// Requests it can hold at once, on its threads and its event loop
    /// together.
    pub slots: usize,
    /// Requests it holds now, on both sides.
    pub in_flight: usize,
    /// Requests it runs at once on threads: the shared pool's, the
    /// reserved threads of its mounts and the threads ASGI mounts hand
    /// requests to; 0 when nothing it serves runs on a thread.
    pub threads: usize,
    /// Requests it holds on those threads now.
    pub threads_busy: usize,
    /// Requests its event loop holds at once: its concurrency and the
    /// concurrency of the mounts with their own; 0 without a loop.
    pub loop_slots: usize,
    /// Requests it holds on its event loop now.
    pub loop_busy: usize,
    /// Of those, the connections that stay open: accepted WebSockets
    /// and event streams (section 4.5).
    pub loop_open: usize,
    /// The threads of its shared pool; 0 when nothing runs on them.
    pub shared_threads: usize,
    /// Its event loop's own concurrency; 0 without a loop.
    pub concurrency: usize,
}

impl WorkerStatus {
    /// The slots and the busy slots of each side the worker has, by the
    /// side's name: `threads`, then `loop`.
    pub fn sides(&self) -> impl Iterator<Item = (&'static str, usize, usize)> {
        [
            (SIDE_THREADS, self.threads, self.threads_busy),
            (SIDE_LOOP, self.loop_slots, self.loop_busy),
        ]
        .into_iter()
        .filter(|(_, slots, _)| *slots > 0)
    }
}

/// The name of a worker's thread side, as the metrics label it.
pub const SIDE_THREADS: &str = "threads";

/// The name of a worker's event loop side, as the metrics label it.
pub const SIDE_LOOP: &str = "loop";

/// The name of a worker's event loop side or its thread side.
fn side_name(on_loop: bool) -> &'static str {
    if on_loop { SIDE_LOOP } else { SIDE_THREADS }
}

/// Of the slots and busy slots of each side, the busier side's: the one
/// with the larger share of its slots busy, and the first of two that
/// are level. A group is as busy as its busier side, which is the one
/// that runs out first (section 7.4).
pub fn busier(sides: impl IntoIterator<Item = (usize, usize)>) -> (usize, usize) {
    let mut busiest = (0, 0);

    for (slots, busy) in sides {
        // busy / slots against the busiest so far, without dividing.

        if slots > 0 && (busiest.0 == 0 || busy * busiest.0 > busiest.1 * slots) {
            busiest = (slots, busy);
        }
    }

    busiest
}

/// A worker a pool was to connect to and could not: its socket was
/// missing, refused the connection, or did not answer HELLO in time
/// (section 5.1). The pool is built from the workers that answered.
#[derive(Debug, Clone)]
pub struct Unreachable {
    /// The worker's link socket.
    pub path: PathBuf,
    /// Why it could not be connected to.
    pub reason: String,
}

/// The workers of the routing being replaced, by socket. A pool built
/// for the next routing keeps a worker found here, with its connections
/// and its slots as they stand, rather than connecting to it again
/// (section 5.1): an apply reconnects only to the workers new to it, and
/// a worker that is slow to answer cannot be put out of a routing that
/// did not change it.
#[derive(Default)]
pub struct Kept {
    workers: HashMap<PathBuf, Arc<WorkerSlots>>,
}

impl Kept {
    /// Add every worker of a pool.
    pub fn add(&mut self, pool: &LinkPool) {
        for worker in &pool.workers {
            self.workers.insert(worker.path.clone(), Arc::clone(worker));
        }
    }

    /// How many workers are kept.
    pub fn len(&self) -> usize {
        self.workers.len()
    }

    /// Whether no worker is kept.
    pub fn is_empty(&self) -> bool {
        self.workers.is_empty()
    }
}

/// Connection pools for a set of workers.
pub struct LinkPool {
    /// Shared with the pool that had a worker before, so requests in
    /// flight on the old routing and new ones count against the same
    /// slots and give their connections back to the same place.
    workers: Vec<Arc<WorkerSlots>>,
    next: AtomicUsize,
    /// The workers that could not be connected to, left out of the pool.
    unreachable: Vec<Unreachable>,
    /// Requests waiting for a slot, for the metrics.
    waiting: AtomicUsize,
    /// The gRPC methods the workers' mounts registered, from HELLO
    /// (section 6.13).
    grpc: Vec<pb::GrpcMethod>,
    /// Section 7.4: for a pool with no workers, the group a request waits
    /// to be woken, when it can be.
    wake: Option<crate::wake::Key>,
    /// Whether the pool is a release's group's, rather than the one an
    /// edge has before any release, so a request refused for want of a
    /// worker is logged with the right reason.
    connected: bool,
    /// Where the connections it opens to its workers are counted
    /// (section 11.1), for a pool that is a named group's.
    connects: Option<Arc<crate::metrics::ConnectTally>>,
    /// Where the waits for a slot of them are, likewise.
    queue: Option<Arc<crate::metrics::QueueTally>>,
    /// How many requests may wait for a slot (issue 1509).
    rooms: crate::queue::Rooms,
}

/// One request's place in the queue for a slot, given back when it gets
/// one or gives up.
struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A connection taken from the pool for one request.
pub(crate) struct Lease {
    pub(crate) conn: Conn,
    pub(crate) permit: Slot,
    /// The worker's place in the pool, which the connection goes back to.
    pub(crate) worker: usize,
    /// The worker's index within its group, which the request is
    /// recorded against.
    pub(crate) number: usize,
    /// Section 6.7: the slot is a shared one the request's mount borrows,
    /// which the request head tells the worker.
    pub(crate) borrowed: bool,
    /// The request runs on the worker's event loop rather than its
    /// threads (section 11.7).
    pub(crate) on_loop: bool,
    /// Whether the worker accepts websocket scopes.
    websockets: bool,
    /// Whether the worker sends its part of a request's record when asked
    /// (section 11.7).
    records: bool,
    /// The pool the connection came from, when it is not the one asked:
    /// a woken group's (section 7.4).
    pub(crate) woken: Option<Arc<LinkPool>>,
    /// How long the request spent opening connections to get this one,
    /// those that failed before it included; none for a connection that
    /// was idle in the pool.
    pub(crate) connect: Option<Duration>,
}

/// Why a pool has no slot for a request.
#[derive(Debug)]
pub(crate) enum Unserved {
    /// It has no worker to give it to.
    NoWorker(io::Error),
    /// As many requests as may wait for a worker do already (issue 1509).
    QueueFull,
    /// The workers are too far behind: they would not have reached it in
    /// the time it may wait, or did not in the shorter time they leave it.
    QueueTooSlow,
}

impl From<io::Error> for Unserved {
    fn from(error: io::Error) -> Self {
        Self::NoWorker(error)
    }
}

impl Unserved {
    /// What a request that found no slot is answered: the reason, and the
    /// sentence that says it.
    pub(crate) fn reason(&self) -> (&'static str, &'static str) {
        match self {
            Self::NoWorker(_) => (
                "no_workers",
                "No worker is available to handle the request.",
            ),
            Self::QueueFull => (
                "queue_full",
                "Too many requests are waiting for a worker already.",
            ),
            Self::QueueTooSlow => (
                "queue_too_slow",
                "The workers are too far behind to reach the request in time.",
            ),
        }
    }

    fn problem(&self) -> Problem {
        let (reason, message) = self.reason();
        let mut problem = Problem::new(StatusCode::SERVICE_UNAVAILABLE, reason, message);
        problem.retry_after = Some(1);
        problem
    }
}

impl LinkPool {
    /// Connect once to every worker socket and size its pool from what its
    /// HELLO declares (section 5.1): the edge acts on the capabilities, not
    /// on the kind of worker. The first connection stays in the pool. A
    /// worker in `kept`, from the routing being replaced, is taken as it
    /// is instead, connections and all. A worker that cannot be connected
    /// to, or does not answer HELLO in time, is left out and listed as
    /// unreachable rather than failing the pool: one stopped worker must
    /// not keep a snapshot from being applied for everything else.
    pub async fn connect(sockets: &[PathBuf], kept: &Kept) -> anyhow::Result<Self> {
        Self::connect_counted(sockets, kept, GroupTallies::default()).await
    }

    /// As `connect`, for the pool of a group: the connections it opens,
    /// these first ones and those its requests open later, and the waits
    /// for a slot are counted in `tallies` (section 11.1).
    pub async fn connect_counted(
        sockets: &[PathBuf],
        kept: &Kept,
        tallies: GroupTallies,
    ) -> anyhow::Result<Self> {
        let GroupTallies {
            connects,
            queue,
            rooms,
        } = tallies;
        let mut workers: Vec<Arc<WorkerSlots>> = Vec::with_capacity(sockets.len());
        let mut unreachable = Vec::new();

        for path in sockets {
            if let Some(worker) = kept.workers.get(path) {
                workers.push(Arc::clone(worker));
                continue;
            }

            let (conn, hello) = match connect(path, connects.as_deref()).await {
                Ok(connected) => connected,
                Err(error) => {
                    unreachable.push(Unreachable {
                        path: path.clone(),
                        reason: error.to_string(),
                    });
                    continue;
                }
            };

            let worker = Arc::new(WorkerSlots::new(path.clone(), hello, conn));
            tokio::spawn(sweep_idle(Arc::downgrade(&worker)));
            workers.push(worker);
        }

        // A side the workers have is in the metrics before any request
        // waits for it.

        if let Some(queue) = &queue {
            for worker in &workers {
                for on_loop in [false, true] {
                    if worker.slots(on_loop) > 0 {
                        queue.has(side_name(on_loop));
                    }
                }
            }
        }

        // Every worker of a release registers the same methods.

        let grpc = workers
            .iter()
            .map(|worker| worker.grpc.clone())
            .find(|methods| !methods.is_empty())
            .unwrap_or_default();

        Ok(Self {
            workers,
            next: AtomicUsize::new(0),
            unreachable,
            waiting: AtomicUsize::new(0),
            grpc,
            wake: None,
            connected: true,
            connects,
            queue,
            rooms,
        })
    }

    /// The workers the snapshot named that this pool could not connect to.
    pub fn unreachable(&self) -> &[Unreachable] {
        &self.unreachable
    }

    /// Whether the workers serve gRPC methods (section 6.13).
    pub(crate) fn serves_grpc(&self) -> bool {
        !self.grpc.is_empty()
    }

    /// The registered gRPC method at `path`, or the whole service it
    /// belongs to when only that was registered.
    pub(crate) fn grpc_method(&self, path: &str) -> Option<&pb::GrpcMethod> {
        self.grpc
            .iter()
            .find(|method| method.path == path)
            .or_else(|| {
                self.grpc.iter().find(|method| {
                    method.path.ends_with('/') && path.starts_with(method.path.as_str())
                })
            })
    }

    /// Whether a gRPC service of this name is registered.
    pub(crate) fn grpc_service(&self, name: &str) -> bool {
        self.grpc.iter().any(|method| {
            method
                .path
                .strip_prefix('/')
                .and_then(|path| path.split_once('/'))
                .is_some_and(|(service, _)| service == name)
        })
    }

    /// The state of every worker's pool, for the dashboard.
    pub fn workers(&self) -> Vec<WorkerStatus> {
        self.workers
            .iter()
            .map(|worker| WorkerStatus {
                index: worker.number,
                path: worker.path.clone(),
                worker_type: worker.worker_type.clone(),
                slots: worker.slots(false) + worker.slots(true),
                in_flight: worker.in_flight(),
                threads: worker.slots(false),
                threads_busy: worker.busy(false),
                loop_slots: worker.slots(true),
                loop_busy: worker.busy(true),
                loop_open: worker.load.streams.load(Ordering::Relaxed),
                shared_threads: worker.side(false).map_or(0, |side| side.slots),
                concurrency: worker.side(true).map_or(0, |side| side.slots),
            })
            .collect()
    }

    /// A pool with no workers at all, for an edge that is up before any
    /// release is: every request is answered 503 until a pool replaces it.
    pub fn empty() -> Self {
        Self {
            workers: Vec::new(),
            next: AtomicUsize::new(0),
            unreachable: Vec::new(),
            waiting: AtomicUsize::new(0),
            grpc: Vec::new(),
            wake: None,
            connected: false,
            connects: None,
            queue: None,
            rooms: crate::queue::Rooms::default(),
        }
    }

    /// Section 7.4: a pool with no workers for a group scaled to zero: a
    /// request waits for the group to be woken, until its queue timeout.
    pub fn waking(key: crate::wake::Key) -> Self {
        let (app, release, group) = &key;

        Self {
            queue: Some(crate::metrics::QUEUES.tally(app, release, group)),
            rooms: crate::queue::Rooms::of(app, release, group),
            wake: Some(key),
            ..Self::empty()
        }
    }

    /// The group a request waits for, for a pool that wakes one.
    pub fn wakes(&self) -> Option<&crate::wake::Key> {
        self.wake.as_ref()
    }

    /// Requests waiting for a slot right now.
    pub fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Relaxed)
    }

    /// Whether the pool has any workers.
    pub fn is_empty(&self) -> bool {
        self.workers.is_empty()
    }

    /// Requests in flight across every worker.
    pub fn in_flight(&self) -> usize {
        self.workers.iter().map(|worker| worker.in_flight()).sum()
    }

    /// Take a connection from the worker with the most free slots for the
    /// mount, waiting for the first to free one if every worker is busy.
    #[cfg(test)]
    pub(crate) async fn acquire(&self, mount: &str) -> Result<Lease, Unserved> {
        self.acquire_avoiding(mount, None, false, Duration::from_secs(5), &mut false)
            .await
    }

    /// As `acquire`, but not from `avoid` while there is another worker:
    /// the one that closed its connection before reading the request
    /// (section 4.8); `upgrade` says the request is a WebSocket
    /// handshake, which a mount may bound (section 6.7). `opening` is set
    /// while the request has a slot and waits on a connection it is
    /// opening, so a caller that gives up the wait can tell a worker
    /// that did not answer from workers that stayed busy (issue 1328).
    /// A request that would wait is refused when as many wait already as
    /// may, or when it would not be reached within `timeout`, which is its
    /// queue timeout; while the workers are behind it may wait for less
    /// than that, and only then is the wait ended here and not by the
    /// caller (issue 1509).
    pub(crate) async fn acquire_avoiding(
        &self,
        mount: &str,
        avoid: Option<usize>,
        upgrade: bool,
        timeout: Duration,
        opening: &mut bool,
    ) -> Result<Lease, Unserved> {
        self.acquire_placed(mount, avoid, upgrade, timeout, opening, None)
            .await
    }

    /// As `acquire_avoiding`, for a request that may have waited already,
    /// for its group to be woken, and has its `places` in the queue.
    async fn acquire_placed(
        &self,
        mount: &str,
        avoid: Option<usize>,
        upgrade: bool,
        timeout: Duration,
        opening: &mut bool,
        mut places: Option<crate::queue::Places>,
    ) -> Result<Lease, Unserved> {
        if self.workers.is_empty() {
            let Some(key) = &self.wake else {
                return Err(io::Error::other(if !self.connected {
                    "no release is serving"
                } else if self.unreachable.is_empty() {
                    "the group has no worker in routing"
                } else {
                    "none of the group's workers could be connected to"
                })
                .into());
            };

            // The group is wanted all the same when the request is
            // refused.

            let places = match self.enter(false) {
                Ok(places) => places,
                Err(refused) => {
                    crate::wake::wakes().tell(key);
                    return Err(refused);
                }
            };

            // The request counts as waiting here, where the metrics see
            // it, until the woken group's pool takes it.

            self.waiting.fetch_add(1, Ordering::Relaxed);
            let waiting = Waiting(&self.waiting);
            let queued = self
                .queue
                .as_ref()
                .map(|queue| queue.wait(queue.only_side()));
            let pool = crate::wake::wakes().wait(key).await?;
            drop(queued);
            drop(waiting);
            let mut lease =
                Box::pin(pool.acquire_placed(mount, None, upgrade, timeout, opening, Some(places)))
                    .await?;
            lease.woken.get_or_insert(pool);
            return Ok(lease);
        }

        let mut tried: Vec<usize> = avoid
            .filter(|_| self.workers.len() > 1)
            .into_iter()
            .collect();
        let mut connecting: Option<Duration> = None;

        loop {
            let start = self.next.fetch_add(1, Ordering::Relaxed) % self.workers.len();
            let mut best: Option<(usize, Rank)> = None;

            for offset in 0..self.workers.len() {
                let index = (start + offset) % self.workers.len();

                if tried.contains(&index) {
                    continue;
                }

                let rank = self.workers[index].rank(mount, upgrade);

                if best.is_none_or(|(_, least)| rank < least) {
                    best = Some((index, rank));
                }
            }

            let (chosen, _) = best.expect("a pool with workers has one to choose");
            self.waiting.fetch_add(1, Ordering::Relaxed);
            let waiting = Waiting(&self.waiting);

            // Issue 1089: a request that has to wait waits for the first
            // slot to free on any worker it may go to, not on the one it
            // chose, which may be held by a slow request while the others
            // free theirs. The chosen worker is asked first, so a request
            // that finds a slot free takes it there and waits on no other.

            let others: Vec<usize> = (0..self.workers.len())
                .filter(|index| *index != chosen && !tried.contains(index))
                .collect();

            // The last branch is polled once the others have found no slot
            // free, so the time is counted for a request that waits, and
            // one that does not costs nothing. It ends only for a request
            // that may not wait, or no longer; one sent again has waited
            // before, and may, as has one whose group had to start.

            let mut queued = None;
            let mut turn = None;
            let side = side_name(self.workers[chosen].on_loop(mount));
            let admitted = avoid.is_some() || connecting.is_some();

            let (best, permit, borrowed) = tokio::select! {
                biased;
                taken = self.workers[chosen].take(mount, upgrade) => {
                    let (permit, borrowed) = taken?;
                    (chosen, permit, borrowed)
                }
                taken = self.first_slot(mount, upgrade, &others), if !others.is_empty() => taken?,
                refused = async {
                    let mut shortened = None;

                    if let Some((line, slots)) = self.line(chosen, mount, upgrade) {
                        let admitted = admitted || places.is_some();

                        match self.rooms.join(line, slots, timeout, admitted) {
                            Some((joined, wait)) => {
                                turn = Some(joined);
                                shortened = wait;
                            }
                            None => return self.too_slow(),
                        }
                    }

                    if places.is_none() {
                        match self.enter(admitted) {
                            Ok(entered) => places = Some(entered),
                            Err(refused) => return refused,
                        }
                    }

                    queued = self.queue.as_ref().map(|queue| queue.wait(side));

                    match shortened {
                        Some(wait) => tokio::time::sleep(wait).await,
                        None => std::future::pending().await,
                    }

                    self.too_slow()
                } => return Err(refused),
            };

            if let Some(turn) = turn {
                self.rooms.served(turn);
            }

            drop(queued);
            places = None;
            drop(waiting);
            let worker = &self.workers[best];

            // A request sent again (issue 986) takes a new connection:
            // one kept idle may lead to the worker that would not take
            // it, a connection that worker has yet to close having come
            // back from another request since.

            let idle = match avoid {
                Some(_) => None,
                None => worker.idle.take(),
            };

            // Section 4.8: a worker that cannot be connected to has seen
            // nothing of the request, so another is tried while one is left;
            // the error is the last worker's.

            let conn = match idle {
                Some(conn) => conn,
                None => {
                    let began = Instant::now();
                    *opening = true;
                    let connected = connect(&worker.path, self.connects.as_deref()).await;
                    *opening = false;
                    connecting = Some(connecting.unwrap_or_default() + began.elapsed());

                    match connected {
                        Ok((conn, _)) => conn,
                        Err(error) if tried.len() + 1 < self.workers.len() => {
                            tracing::debug!(%error, worker = best, "connecting to the worker failed; trying another");
                            drop(permit);
                            tried.push(best);
                            continue;
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            };

            return Ok(Lease {
                conn,
                permit,
                worker: best,
                number: worker.number,
                borrowed,
                on_loop: worker.on_loop(mount),
                websockets: worker.accepts_websockets(mount),
                records: worker.records,
                woken: None,
                connect: connecting,
            });
        }
    }

    /// Take a request's places in the queue, or refuse it.
    fn enter(&self, admitted: bool) -> Result<crate::queue::Places, Unserved> {
        self.rooms.enter(admitted).map_err(|limit| {
            if let Some(queue) = &self.queue {
                queue.refuse(limit);
            }

            Unserved::QueueFull
        })
    }

    /// The line a request to the mount waits in, and how many slots it is
    /// for: those of the mount when it has its own, else those of the side
    /// it runs on. None for a WebSocket that waits for one of a bounded
    /// number to close, which says nothing of how the workers fare.
    fn line<'a>(
        &self,
        worker: usize,
        mount: &'a str,
        upgrade: bool,
    ) -> Option<((&'a str, &'static str), usize)> {
        let worker = &self.workers[worker];
        let on_loop = worker.on_loop(mount);
        let own = worker.mounts.get(mount);

        if upgrade && own.is_some_and(|slots| slots.connections.is_some()) {
            return None;
        }

        if own.is_some_and(|slots| slots.own.is_some()) {
            let most = |worker: &Arc<WorkerSlots>| {
                let slots = worker.mounts.get(mount);
                slots.map_or(0, |slots| slots.most)
            };
            let slots = self.workers.iter().map(most).sum();
            return Some(((mount, side_name(on_loop)), slots));
        }

        let slots = |worker: &Arc<WorkerSlots>| {
            let side = worker.side(on_loop).or_else(|| worker.side(!on_loop));
            side.map_or(0, |side| side.slots)
        };
        let slots = self.workers.iter().map(slots).sum();
        Some((("", side_name(on_loop)), slots))
    }

    /// Refuse a request that the workers are too far behind for.
    fn too_slow(&self) -> Unserved {
        if let Some(queue) = &self.queue {
            queue.refuse(crate::queue::Limit::Wait);
        }

        Unserved::QueueTooSlow
    }

    /// How long a request may wait for a slot now, while the workers are
    /// behind, when that is less than its queue timeout.
    pub fn shortened(&self) -> Option<Duration> {
        self.rooms.shortened()
    }

    /// A slot from whichever of the workers frees one first (issue 1089),
    /// with the worker it came from. The request waits in each worker's
    /// queue, which hands a freed slot to its oldest request, and leaves
    /// the others' queues once it has one, giving back anything they had
    /// handed it meanwhile.
    async fn first_slot(
        &self,
        mount: &str,
        upgrade: bool,
        workers: &[usize],
    ) -> io::Result<(usize, Slot, bool)> {
        let mut takes: futures::stream::FuturesUnordered<_> = workers
            .iter()
            .map(|&index| async move { (index, self.workers[index].take(mount, upgrade).await) })
            .collect();

        let mut failed = None;

        while let Some((index, taken)) = futures::StreamExt::next(&mut takes).await {
            match taken {
                Ok((permit, borrowed)) => return Ok((index, permit, borrowed)),
                Err(error) => failed = Some(error),
            }
        }

        Err(failed.unwrap_or_else(|| io::Error::other("pool closed")))
    }

    /// Close the idle connections kept to a worker: one of them has
    /// shown the worker to be stopping or gone, and the rest lead to the
    /// same process (issue 986).
    pub(crate) fn forget_idle(&self, worker: usize) {
        self.workers[worker].idle.clear();
    }

    fn put_back(&self, worker: usize, conn: Conn) {
        self.workers[worker].idle.put(conn);
    }
}

/// Close the connections that stay idle in a worker's pool (section 5.1,
/// issue 1369), for as long as some pool has the worker: a routing that
/// keeps the worker keeps its connections and this with them, and when
/// the last pool lets it go the connections close with it and this ends.
async fn sweep_idle(worker: std::sync::Weak<WorkerSlots>) {
    loop {
        tokio::time::sleep(IDLE_SWEEP_EVERY).await;

        let Some(worker) = worker.upgrade() else {
            return;
        };

        let closed = worker.idle.close_aged(Instant::now());

        if closed > 0 {
            tracing::debug!(
                worker = worker.number,
                closed,
                "closed idle connections to a worker"
            );
        }
    }
}

/// A worker's two sides, from its HELLO (section 5.1): the count of its
/// shared threads, the count of its event loop, and whether its default
/// mount runs on the loop. A side the worker declared nothing for is
/// none, except the default mount's, which takes one request at a time
/// at the least. A worker that declared no threads has its default mount
/// on the loop whatever it called itself.
fn sides(hello: &pb::Hello) -> (Option<Side>, Option<Side>, bool) {
    let threads = usize::try_from(hello.slots).unwrap_or(usize::MAX);
    let event_loop = usize::try_from(hello.async_slots).unwrap_or(usize::MAX);
    let default_async = hello.worker_type == "asgi" || (threads == 0 && event_loop > 0);

    if default_async {
        (Side::new(threads), Side::new(event_loop.max(1)), true)
    } else {
        (Side::new(threads.max(1)), Side::new(event_loop), false)
    }
}

/// Open a connection to the worker at `path` and trade HELLOs with it,
/// within `HELLO_TIMEOUT`, counting how it went and how long it took in
/// `connects` (section 11.1). A connect given up before it ends, as by
/// a request whose queue timeout ran out first, is counted as a timeout
/// (issue 1328).
async fn connect(
    path: &PathBuf,
    connects: Option<&crate::metrics::ConnectTally>,
) -> io::Result<(Conn, pb::Hello)> {
    connect_within(path, connects, HELLO_TIMEOUT).await
}

async fn connect_within(
    path: &PathBuf,
    connects: Option<&crate::metrics::ConnectTally>,
    within: Duration,
) -> io::Result<(Conn, pb::Hello)> {
    use crate::metrics::ConnectOutcome;

    let mut counted = Counted {
        connects,
        began: Instant::now(),
        outcome: None,
    };

    let mut reached = false;
    let answered = tokio::time::timeout(within, handshake(path, &mut reached)).await;

    // A socket that could not be connected to is refused; one that was
    // and then failed, as by closing or by answering something that is
    // not a HELLO, is an error.

    let (connected, outcome) = match answered {
        Ok(Ok(connected)) => (Ok(connected), ConnectOutcome::Ok),
        Ok(Err(error)) if reached => (Err(error), ConnectOutcome::Error),
        Ok(Err(error)) => (Err(error), ConnectOutcome::Refused),
        Err(_) => (
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "the worker did not answer HELLO within {} s",
                    within.as_secs()
                ),
            )),
            ConnectOutcome::Timeout,
        ),
    };

    counted.outcome = Some(outcome);
    connected
}

/// Counts one connect when it is dropped: by how it went, or as a
/// timeout where it was given up while the worker had still to answer.
struct Counted<'a> {
    connects: Option<&'a crate::metrics::ConnectTally>,
    began: Instant,
    outcome: Option<crate::metrics::ConnectOutcome>,
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        if let Some(connects) = self.connects {
            let outcome = self
                .outcome
                .unwrap_or(crate::metrics::ConnectOutcome::Timeout);
            connects.count(outcome, self.began.elapsed());
        }
    }
}

/// `reached` is set once the socket is connected to.
async fn handshake(path: &PathBuf, reached: &mut bool) -> io::Result<(Conn, pb::Hello)> {
    let stream = UnixStream::connect(path).await?;
    *reached = true;

    if let Err(error) = buffers::set_send_buffer(&stream) {
        tracing::warn!(%error, "the worker link kept the system's send buffer");
    }

    let (reader, mut writer) = socket::split(stream)?;
    let mut reader = LinkReader::new(reader);
    let hello = pb::Hello {
        protocol_version: pb::PROTOCOL_VERSION.to_owned(),
        holds: true,
        totals: true,
        progress: true,
        ..Default::default()
    };
    frame::write(&mut writer, kind::HELLO, 0, hello.encode_to_vec().into()).await?;

    let hello = match frame::read(&mut reader).await? {
        Some(reply) if reply.kind == kind::HELLO => pb::Hello::decode(reply.payload)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the worker did not answer HELLO",
            ));
        }
    };

    let pid = Some(hello.pid).filter(|pid| *pid != 0);

    Ok((
        Conn {
            reader,
            writer,
            pid,
        },
        hello,
    ))
}

/// Whether a response head is an event stream's: a `Content-Type` of
/// `text/event-stream`, whatever its parameters.
fn is_event_stream(head: &pb::ResponseHead) -> bool {
    head.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case(b"content-type")
            && header
                .value
                .split(|byte| *byte == b';')
                .next()
                .is_some_and(|kind| kind.trim_ascii().eq_ignore_ascii_case(b"text/event-stream"))
    })
}

/// How long the edge waits after a response for the worker's part of
/// its record (section 11.7). The worker sends it once the application
/// has finished, which with a declared Content-Length can come after the
/// last byte, while close() runs.
const RECORD_WAIT: Duration = Duration::from_secs(10);

/// Read the RECORD frame that follows a response and hand it to the
/// request's record. The reader comes back when the frame did, to go back
/// to the pool; anything else leaves the connection to be closed.
async fn read_record(mut reader: Reader, noted: &crate::development::Request) -> Option<Reader> {
    let read = tokio::time::timeout(RECORD_WAIT, frame::read(&mut reader)).await;

    let record = match read {
        Ok(Ok(Some(next))) if next.kind == kind::RECORD => {
            pb::WorkerRecord::decode(next.payload).ok()
        }
        _ => None,
    };

    match record {
        Some(record) => {
            noted.worker_part(record);
            Some(reader)
        }
        None => {
            noted.worker_missing();
            None
        }
    }
}

/// Collects the two halves of a leased connection as each direction
/// finishes, and returns the connection to the pool when both are back
/// intact. A half reported as broken closes the connection instead.
pub(crate) struct Return {
    pool: Arc<LinkPool>,
    worker: usize,
    pid: Option<u32>,
    state: Mutex<ReturnState>,
    /// Signaled when the request direction should stop: the response has
    /// ended, or failed.
    pub(crate) abort: Notify,
    /// Signaled when the worker has sent CONTINUE: the application is
    /// reading the body, so a waiting client may be told to send it.
    proceed: Notify,
    proceeded: AtomicBool,
    /// Set when the client stopped sending its body for too long.
    client_stalled: AtomicBool,
    /// Set when a body sent without a length passed max_body_size.
    client_too_large: AtomicBool,
    /// Set when the body could not be read: a broken chunked encoding,
    /// or a client that went away mid-body.
    client_failed: AtomicBool,
    /// The request's stored uploads (section 4.11), dropped with it.
    uploads: Mutex<Option<crate::uploads::Received>>,
    /// Where the worker's part of the request's record goes, when the
    /// request head asked for it (section 11.7): the RECORD frame that
    /// follows the response is read before the connection goes back.
    record: Mutex<Option<Arc<crate::development::Request>>>,
    /// How the request body ended: None while the body pump is sending
    /// it on, then whether it was read to its end.
    settled: watch::Sender<Option<bool>>,
}

struct ReturnState {
    reader: Option<Reader>,
    writer: Option<Writer>,
    broken: bool,
    reported: u8,
    permit: Option<Slot>,
    /// The client has gone, so the worker is to be sent ABORT.
    abandoned: bool,
    /// The worker has been sent ABORT.
    aborted: bool,
}

impl Return {
    pub(crate) fn new(
        pool: Arc<LinkPool>,
        worker: usize,
        pid: Option<u32>,
        permit: Slot,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool,
            worker,
            pid,
            state: Mutex::new(ReturnState {
                reader: None,
                writer: None,
                broken: false,
                reported: 0,
                permit: Some(permit),
                abandoned: false,
                aborted: false,
            }),
            abort: Notify::new(),
            proceed: Notify::new(),
            proceeded: AtomicBool::new(false),
            client_stalled: AtomicBool::new(false),
            client_too_large: AtomicBool::new(false),
            client_failed: AtomicBool::new(false),
            uploads: Mutex::new(None),
            record: Mutex::new(None),
            settled: watch::Sender::new(Some(true)),
        })
    }

    /// The worker will send its part of the request's record after the
    /// response, for `noted`.
    fn expect_record(&self, noted: Arc<crate::development::Request>) {
        noted.expect_worker();
        *self.record.lock().expect("record poisoned") = Some(noted);
    }

    /// Keep the request's stored uploads until the request ends.
    fn hold(&self, uploads: crate::uploads::Received) {
        *self.uploads.lock().expect("uploads poisoned") = Some(uploads);
    }

    /// Tell the body pump, if it is still running, to send ABORT and stop.
    pub(crate) fn abort_request(&self) {
        self.abort.notify_one();
    }

    /// Note that the body pump is sending the request body on, so the end
    /// of the response waits for it.
    fn body_pending(&self) {
        self.settled.send_replace(None);
    }

    /// Note how the request body ended: read to its end, or left unread.
    fn body_settled(&self, read: bool) {
        self.settled.send_replace(Some(read));
    }

    /// Wait for the request body to be read to its end or given up, and
    /// say whether it was read, so the client connection can be kept
    /// (section 4.6). The end of the response waits for this: once a
    /// response has ended, hyper does not end the request body it is still
    /// reading until the next request arrives, and some clients wait for
    /// the connection meanwhile, so neither side moves.
    async fn request_settled(&self) -> bool {
        let mut settled = self.settled.subscribe();
        let waited = tokio::time::timeout(SETTLE_WAIT, settled.wait_for(Option::is_some)).await;

        matches!(waited, Ok(Ok(read)) if *read == Some(true))
    }

    /// The same wait, to be made later: by the final response of a
    /// request whose application redirected internally, so that the
    /// sub-request is not held up while the rest of the client's body is
    /// discarded (issue 1240). The time allowed runs from now.
    fn settling(&self) -> Settling {
        Settling {
            settled: self.settled.subscribe(),
            until: tokio::time::Instant::now() + SETTLE_WAIT,
        }
    }

    /// Tell the body pump, if it is waiting, that the application is reading.
    fn continue_request(&self) {
        self.proceeded.store(true, Ordering::Relaxed);
        self.proceed.notify_one();
    }

    pub(crate) fn give_reader(self: &Arc<Self>, reader: Option<Reader>) {
        let expected = self.record.lock().expect("record poisoned").take();

        // Section 11.7: the RECORD frame comes before the connection is
        // idle, so it is read first; the connection is closed when it does
        // not come.

        match (reader, expected) {
            (Some(reader), Some(noted)) => {
                let back = Arc::clone(self);

                tokio::spawn(async move {
                    let reader = read_record(reader, &noted).await;
                    back.reader_back(reader);
                });
            }
            (reader, expected) => {
                if let Some(noted) = expected {
                    noted.worker_missing();
                }

                self.reader_back(reader);
            }
        }
    }

    fn reader_back(&self, reader: Option<Reader>) {
        let mut state = self.state.lock().expect("return state poisoned");
        state.reader = reader;
        self.report(&mut state);
    }

    /// Section 6.14: the worker handed the request to its event loop, or
    /// to its threads, so the request counts there.
    fn detach(&self, to_loop: bool, mount: &str) {
        let Some(target) = self.pool.workers[self.worker].handed_to(to_loop, mount) else {
            return;
        };

        let mut state = self.state.lock().expect("return state poisoned");

        if let Some(slot) = state.permit.as_mut() {
            slot.detach(&target, to_loop);
        }
    }

    /// The response is one that stays open, an event stream, so the
    /// request no longer counts as an ordinary one when a worker is
    /// chosen (section 4.5).
    fn long_lived(&self) {
        let mut state = self.state.lock().expect("return state poisoned");

        if let Some(slot) = state.permit.as_mut() {
            slot.long_lived();
        }
    }

    /// Section 6.7: the worker accepted the WebSocket, so its hold on the
    /// worker becomes a place among the mount's open sockets where the
    /// mount bounds them.
    pub(crate) fn websocket_accepted(&self) {
        let mut state = self.state.lock().expect("return state poisoned");

        if let Some(slot) = state.permit.as_mut() {
            slot.accepted();
        }
    }

    /// Take the writer back for a WebSocket relay, which holds both halves
    /// until the socket ends. The earlier report is undone.
    pub(crate) fn take_writer(&self) -> Option<Writer> {
        let mut state = self.state.lock().expect("return state poisoned");
        let writer = state.writer.take();

        if writer.is_some() {
            state.reported = state.reported.saturating_sub(1);
        }

        writer
    }

    pub(crate) fn give_writer(self: &Arc<Self>, writer: Option<Writer>) {
        let mut state = self.state.lock().expect("return state poisoned");

        // The client left as the request's body ended, so whoever sent
        // that had no time to send the ABORT.

        let writer = match writer {
            Some(writer) if state.abandoned && !state.aborted => {
                state.aborted = true;
                drop(state);
                self.send_abort(writer);
                return;
            }
            writer => writer,
        };

        state.writer = writer;
        self.report(&mut state);
    }

    /// Take back the writer of a request direction that ended with ABORT.
    pub(crate) fn give_aborted(self: &Arc<Self>, writer: Option<Writer>) {
        self.state.lock().expect("return state poisoned").aborted = true;
        self.give_writer(writer);
    }

    /// The client has gone: tell the worker with ABORT, whether its body is
    /// still being sent on or has ended (section 5.5). The response is left
    /// for the caller to read to its end.
    pub(crate) fn abandon(self: &Arc<Self>) {
        let writer = {
            let mut state = self.state.lock().expect("return state poisoned");
            state.abandoned = true;

            if state.aborted || state.writer.is_none() {
                None
            } else {
                state.aborted = true;
                state.reported = state.reported.saturating_sub(1);
                state.writer.take()
            }
        };

        match writer {
            Some(writer) => self.send_abort(writer),
            None => self.abort_request(),
        }
    }

    /// Send ABORT, then report the writer, which keeps the connection out
    /// of the pool until the frame is written.
    fn send_abort(self: &Arc<Self>, mut writer: Writer) {
        let back = Arc::clone(self);

        tokio::spawn(async move {
            let payload = pb::Abort::default().encode_to_vec();
            let written = frame::write(&mut writer, kind::ABORT, 0, payload.into()).await;
            back.give_writer(written.is_ok().then_some(writer));
        });
    }

    fn report(&self, state: &mut ReturnState) {
        state.reported += 1;

        if state.reader.is_none() && state.writer.is_none() {
            state.broken = true;
        }

        if state.reported < 2 {
            return;
        }

        let (reader, writer) = (state.reader.take(), state.writer.take());

        if let (Some(reader), Some(writer), false) = (reader, writer, state.broken) {
            self.pool.put_back(
                self.worker,
                Conn {
                    reader,
                    writer,
                    pid: self.pid,
                },
            );
        }

        // Release the slot after the connection is back in the pool, so the
        // next request finds it there.

        state.permit.take();
    }
}

/// The read half of a request's connection while the edge waits for the
/// worker's response head.
///
/// Dropped with the wait still on, which is what hyper does with a request
/// whose client goes away, it has the worker told, and reads what the
/// worker still sends in the background. The request keeps its place in
/// the worker meanwhile, since the worker is as busy with it as before
/// (section 5.5, issue 1510). A request past its deadline ends likewise.
pub(crate) struct Awaited {
    /// None once the wait is over.
    reader: Option<Reader>,
    reading: frame::Reading,
    back: Arc<Return>,
    /// The request's mount, which a handoff counts it against.
    mount: String,
    idle_timeout: Duration,
}

impl Awaited {
    pub(crate) fn new(
        reader: Reader,
        back: Arc<Return>,
        mount: String,
        idle_timeout: Duration,
    ) -> Self {
        Self {
            reader: Some(reader),
            reading: frame::Reading::default(),
            back,
            mount,
            idle_timeout,
        }
    }

    /// The next frame from the worker.
    pub(crate) async fn frame(&mut self) -> io::Result<Option<frame::Frame>> {
        match self.reader.as_mut() {
            Some(reader) => self.reading.frame(reader).await,
            None => Ok(None),
        }
    }

    /// The wait is over: take the read half.
    pub(crate) fn take(&mut self) -> Option<Reader> {
        self.reader.take()
    }

    /// The wait is over and the connection is no good: close it.
    pub(crate) fn give_up(&mut self) {
        self.reader = None;
        self.back.give_reader(None);
    }
}

impl Drop for Awaited {
    fn drop(&mut self) {
        let Some(reader) = self.reader.take() else {
            return;
        };

        // Without a runtime the edge is stopping, and there is nothing to
        // read or write with.

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }

        self.back.abandon();

        tokio::spawn(finish_abandoned(
            reader,
            std::mem::take(&mut self.reading),
            Arc::clone(&self.back),
            std::mem::take(&mut self.mount),
            self.idle_timeout,
        ));
    }
}

/// Read what a worker sends of a request the edge has given up before its
/// response head, so that its place in the worker is free once the worker
/// has finished with it and not before. There is no limit on the wait for
/// the head: a request that never ends keeps its thread for as long, and
/// the hard timeout, which replaces the worker, closes the connection.
async fn finish_abandoned(
    mut reader: Reader,
    mut reading: frame::Reading,
    back: Arc<Return>,
    mount: String,
    idle_timeout: Duration,
) {
    loop {
        match reading.frame(&mut reader).await {
            Ok(Some(next))
                if matches!(
                    next.kind,
                    kind::CONTINUE | kind::HOLD | kind::TOTALS | kind::PROGRESS
                ) => {}
            Ok(Some(next)) if next.kind == kind::DETACH => {
                let detach = pb::Detach::decode(next.payload).unwrap_or_default();
                back.detach(detach.target == pb::detach::Target::Loop as i32, &mount);
            }
            Ok(Some(next)) if next.kind == kind::RESPONSE && !next.is_end() => {
                drain_response(reader, reading, &back, idle_timeout).await;
                return;
            }
            Ok(Some(next)) if next.kind == kind::RESPONSE || next.kind == kind::END => {
                back.give_reader(Some(reader));
                back.abort_request();
                return;
            }
            ended => {
                // The other connections kept to a worker that is stopping
                // are as good as closed.

                if matches!(&ended, Ok(Some(next)) if next.kind == kind::STOPPING) {
                    back.pool.forget_idle(back.worker);
                }

                back.give_reader(None);
                back.abort_request();
                return;
            }
        }
    }
}

/// What the edge knows about a request before it is handled.
pub struct Context<'a> {
    /// The request identifier (section 4.19).
    pub request_id: &'a str,
    /// The client's address: the peer, or what a trusted proxy forwarded.
    pub peer: SocketAddr,
    /// The peer that connected, when it was a trusted proxy (section 4.7).
    pub proxy: Option<crate::proxy::Peer>,
    /// The listener's address.
    pub local: SocketAddr,
    /// What the listener is called wherever a listener is named: its
    /// address, or `tunnel` for the listener of a run's tunnel (section
    /// 13.17).
    pub listener: &'a str,
    /// http, or https when the connection is inside TLS.
    pub scheme: &'static str,
    /// What TLS negotiated, when the connection is inside it.
    pub tls: Option<&'a pb::TlsInfo>,
    /// Whether error pages show tracebacks.
    pub development: bool,
    /// What the run was told about the traceback page's seasonal themes.
    pub occasions: crate::occasions::Setting,
    /// Where the request's record goes once it is complete.
    pub access_log: Arc<AccessLog>,
    /// The timeouts in force.
    pub limits: Arc<Limits>,
    /// The virtual host name the application sees as SERVER_NAME, when a
    /// host matched (section 4.3).
    pub server_name: Option<String>,
    /// The configured name of the virtual host the request is for, when
    /// one takes it.
    pub virtual_host: Option<Arc<str>>,
    /// The name the request carried and that of the declared host its
    /// virtual host is like, kept while a request filter asks for hosts.
    pub names: Option<[Option<String>; 2]>,
    /// The application the request goes to, for the access log; empty
    /// before routing, or when nothing names it.
    pub app: String,
    /// The release, for the access log; empty when nothing names it.
    pub release: String,
    /// The worker group, for the access log; empty before routing.
    pub group: String,
    /// The routing snapshot's version, for the access log.
    pub snapshot: u64,
    /// The host a trusted proxy forwarded, replacing the Host header.
    pub forwarded_host: Option<String>,
    /// The port a trusted proxy forwarded, for SERVER_PORT.
    pub forwarded_port: Option<u16>,
    /// The path prefix a trusted proxy stripped, for SCRIPT_NAME.
    pub prefix: Option<String>,
    /// The mount the request goes to, empty for the default (section 6.7).
    pub mount: String,
    /// The mount's path, joined to SCRIPT_NAME.
    pub mount_path: String,
    /// Section 4.5: the leading part of the path the route strips, which
    /// joins SCRIPT_NAME before the mount's path, or for an upstream is
    /// taken off the path and sent in X-Forwarded-Prefix.
    pub stripped: String,
    /// The path of the route that took the request, for the listing of
    /// the requests in flight (section 11.7); empty when no route did.
    pub route: Arc<str>,
    /// The file hints by path the upstream or managed server may give
    /// (section 4.9), which the edge opens; a worker opens its own.
    pub sendfile: Arc<Sendfile>,
    /// For GET and HEAD, the encodings the route's compression policy
    /// would serve a precompressed variant in for this client, in its
    /// order (section 4.9): told to a worker, which opens the variant of
    /// a file a path hint names.
    pub precompressed: Vec<crate::compression::Encoding>,
    /// The origins whose pages may call the release through gRPC-Web
    /// (section 6.13).
    pub grpc_web: Arc<crate::grpc::WebOrigins>,
    /// How the request arrived by internal redirect (section 4.10), for
    /// the request head; none for a client's own request.
    pub internal: Option<Internal>,
    /// What rewrite rules made of the client's request (section 4.23);
    /// none for one served as it was sent.
    pub rewritten: Option<Rewritten>,
    /// When the client's request arrived: the request deadline bounds
    /// the whole redirect chain from here.
    pub arrived: Instant,
    /// How long the client's request took to arrive, from its first
    /// byte on the connection to its head being parsed (section 11.1),
    /// where that is known: on HTTP/1.x, for a request read after the
    /// response before it.
    pub read: Option<Duration>,
    /// The target the client asked for, on a redirect hop, so the one
    /// access log entry for the chain names it.
    pub client_target: Option<String>,
    /// The path the release sees, for the request filters (section
    /// 11.2), when it is not the client's.
    pub app_path: Option<String>,
    /// The targets the request has been redirected to so far.
    pub hops: Vec<String>,
    /// The error pages and override in force (section 4.12).
    pub errors: errors::Chain,
    /// This hop is a sub-request the edge makes for itself: for an error
    /// page (section 4.12) or an authorization decision (section 4.16).
    /// The value is the handler's budget, queueing included; its own
    /// errors are never replaced, and it is logged as a hop of the
    /// request it serves.
    pub handler: Option<Duration>,
    /// How the route's uploads are received (section 4.11); none for a
    /// route without uploads and for any request but a client's own.
    pub upload: Option<Arc<crate::uploads::Policy>>,
    /// What becomes of the request's body (section 4.6): the route's
    /// keys, then the release's rules'; nothing for any request but a
    /// client's own.
    pub bodies: crate::body::Asked,
    /// Where uploads are stored.
    pub spool: Option<Arc<crate::uploads::Spool>>,
    /// The client's class (section 4.14).
    pub client_class: Arc<str>,
    /// The route's site mode (section 4.15), for the application.
    pub mode: Option<Arc<str>>,
    /// The bytes of the request's body read so far and not yet taken by
    /// an access record (section 11.1).
    pub received: Arc<std::sync::atomic::AtomicU64>,
    /// What a development run notes of the request for its response
    /// (section 4.20); none outside development mode.
    pub noted: Option<Arc<crate::development::Request>>,
    /// The connection the request arrived on (section 11.7).
    pub connection: Arc<crate::development::Connection>,
    /// The request's position on it, 1 for the first.
    pub connection_request: u64,
    /// Section 4.21: how the request reached the detour it goes to, which
    /// the detour's run is told; none for anything else.
    pub detour: Option<crate::detour::Via>,
}

impl<'a> Context<'a> {
    /// The port an application is told the server has, its
    /// `SERVER_PORT`.
    pub(crate) fn server_port(&self) -> u16 {
        crate::server_port(self.local, self.scheme, self.forwarded_port)
    }

    /// The context of a sub-request the edge makes for itself (section
    /// 4.16), under this request: the same client and connection, the
    /// hops so far, and no application until the handler is selected.
    pub(crate) fn sub_request(
        &self,
        request_id: &'a str,
        budget: Duration,
        internal: Internal,
        target: String,
    ) -> Context<'a> {
        Context {
            request_id,
            peer: self.peer,
            proxy: self.proxy,
            local: self.local,
            listener: self.listener,
            scheme: self.scheme,
            tls: self.tls,
            development: self.development,
            occasions: self.occasions,
            access_log: Arc::clone(&self.access_log),
            limits: Arc::clone(&self.limits),
            server_name: self.server_name.clone(),
            virtual_host: self.virtual_host.clone(),
            names: self.names.clone(),
            app: String::new(),
            release: String::new(),
            group: String::new(),
            snapshot: self.snapshot,
            mount: String::new(),
            mount_path: String::new(),
            stripped: String::new(),
            route: Arc::default(),
            sendfile: Arc::default(),
            precompressed: Vec::new(),
            grpc_web: Arc::default(),
            forwarded_host: self.forwarded_host.clone(),
            forwarded_port: self.forwarded_port,
            prefix: self.prefix.clone(),
            internal: Some(internal),
            rewritten: None,
            arrived: self.arrived,
            read: self.read,
            client_target: Some(target),
            app_path: None,
            hops: self.hops.clone(),
            errors: errors::Chain::default(),
            handler: Some(budget),
            upload: None,
            bodies: crate::body::Asked::default(),
            spool: self.spool.clone(),
            client_class: Arc::clone(&self.client_class),
            mode: None,
            received: Arc::clone(&self.received),
            noted: self.noted.clone(),
            connection: Arc::clone(&self.connection),
            connection_request: self.connection_request,
            detour: None,
        }
    }
}

/// How long an application gets to produce an error page (section 4.12).
pub const HANDLER_TIMEOUT: Duration = Duration::from_secs(2);

/// What the application asked by a sub-request of the edge's own learns
/// about it (sections 4.10, 4.12 and 4.16): why the edge made it, the
/// client's request it stands in for, the trusted headers a redirecting
/// application added, and which hop this is.
#[derive(Debug, Clone)]
pub struct Internal {
    /// Why the edge made the request, as muru.subrequest.
    pub kind: SubRequest,
    /// The request as the client sent it, however many hops came between.
    pub original: Original,
    /// Headers added with X-Muru-Redirect-Header-NAME, by name.
    pub headers: Vec<(String, Bytes)>,
    /// 1 for the first sub-request.
    pub hop: u32,
}

/// A client's request that rewrite rules sent to another path (section
/// 4.23): still the client's own, with its method, headers and body.
#[derive(Debug, Clone)]
pub struct Rewritten {
    /// The level whose rule rewrote it last, as muru.rewritten_by: the
    /// release's when a route's rule and then the release's both did.
    pub level: crate::rewrite::Level,
    /// The request as the client sent it.
    pub original: Original,
    /// Each rule it went through, for the access log.
    pub notes: Vec<String>,
}

/// Why the edge made a sub-request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubRequest {
    /// An application redirected internally (section 4.10).
    Redirect,
    /// An application is asked for the page of an error (section 4.12).
    ErrorPage {
        /// The error's status, as muru.original_status.
        status: u16,
        /// Its reason, as muru.error_reason.
        reason: String,
    },
    /// A handler is asked whether the client's request may go on
    /// (section 4.16).
    AuthCheck,
}

impl SubRequest {
    /// The value of muru.subrequest.
    pub fn name(&self) -> &'static str {
        match self {
            SubRequest::Redirect => "redirect",
            SubRequest::ErrorPage { .. } => "error_page",
            SubRequest::AuthCheck => "auth_check",
        }
    }
}

/// The client's request a sub-request stands in for, as
/// muru.original_method, muru.original_path, muru.original_query and
/// muru.original_host.
#[derive(Debug, Clone)]
pub struct Original {
    /// Its method.
    pub method: String,
    /// Its path.
    pub path: String,
    /// Its query string, empty when it had none.
    pub query: String,
    /// The host it asked for.
    pub host: String,
}

impl Original {
    /// The request in `parts`, which asked for `host`.
    pub fn of(parts: &http::request::Parts, host: String) -> Self {
        Original {
            method: parts.method.as_str().to_owned(),
            path: parts.uri.path().to_owned(),
            query: parts.uri.query().unwrap_or_default().to_owned(),
            host,
        }
    }
}

/// What handling a request produced: a response for the client, or an
/// internal redirect to route afresh (section 4.10).
pub enum Handled {
    /// The response to send.
    Response(Response<ResponseBody>),
    /// The application redirected internally.
    Redirect(Box<Redirect>),
}

/// An internal redirect an application answered with (section 4.10).
#[derive(Debug)]
pub struct Redirect {
    /// The path, with its query, to route the sub-request to.
    pub target: String,
    /// Another configured host to route it under, when named.
    pub host: Option<String>,
    /// Trusted headers for the target, from X-Muru-Redirect-Header-NAME.
    pub headers: Vec<(String, Bytes)>,
    /// The redirecting response's headers that carry over to the final
    /// response: Content-Disposition, Cache-Control, Expires, Set-Cookie,
    /// Vary and a non-empty Content-Type.
    pub merged: HeaderMap,
    /// The client's request body, where what the application left
    /// unread of it is still being discarded: the final response waits
    /// for it, and the sub-request does not (issue 1240).
    pub settling: Option<Settling>,
}

/// A request body that is being read to its end or given up while the
/// request goes on as a sub-request (section 4.6, issue 1240).
#[derive(Debug)]
pub struct Settling {
    settled: watch::Receiver<Option<bool>>,
    until: tokio::time::Instant,
}

impl Settling {
    /// Wait for the body to be read to its end or given up, and say
    /// whether it was read, so the client connection can be kept.
    pub(crate) async fn read(mut self) -> bool {
        let waited =
            tokio::time::timeout_at(self.until, self.settled.wait_for(Option::is_some)).await;

        matches!(waited, Ok(Ok(read)) if *read == Some(true))
    }
}

/// The most hops an internal redirect chain may take.
pub const MAX_REDIRECT_HOPS: usize = 5;

/// The host the client asked for, without its port, from the Host header
/// or the request target.
pub(crate) fn requested_host(parts: &http::request::Parts) -> String {
    let header = parts
        .headers
        .get(http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| parts.uri.host())
        .unwrap_or("");
    crate::routing::host_only(header).to_owned()
}

/// The status and the reason of a request whose client left before its
/// response began (issue 1511). Nobody is sent the status, which is the
/// one nginx logs for the same thing.
const CLIENT_GONE: (u16, &str) = (499, "client_gone");

/// The access log record of a request in progress. One dropped before it
/// is completed is that of a client that left before the response began,
/// since hyper drops such a request where it stands, and is completed as
/// that. It is a box, since each step of a request that it is passed to
/// has room of its own for what it is given (issue 1563).
pub(crate) struct Recording(Option<Box<Recorded>>);

/// What a [`Recording`] has of its request.
pub(crate) struct Recorded {
    log: Arc<AccessLog>,
    /// Logged as a hop rather than a line of its own (section 4.12).
    silent: bool,
    pub(crate) record: Record,
    started: Instant,
    /// Where the request's time at the edge before its wait for a worker
    /// is counted from (section 11.1): the client's request's arrival,
    /// or for a request the edge made or sent on, when this hop began.
    entered: Instant,
    /// How far into the request its response head arrived, once it has,
    /// from when the rest is the `body` phase.
    head_at: Option<Duration>,
    /// Counted as in flight, and listed, until the recording is dropped
    /// (section 11.7).
    pub(crate) in_flight: crate::access::InFlight,
    /// The request body's bytes read so far, which the record takes when
    /// it is written.
    received: Arc<std::sync::atomic::AtomicU64>,
    /// Where a development run notes the times for the response.
    noted: Option<Arc<crate::development::Request>>,
    /// Since when the request waits for a worker, while it does.
    waiting: Option<Instant>,
    /// When the request went to its worker or upstream, until the head of
    /// its response arrives.
    dispatched: Option<Instant>,
}

impl std::ops::Deref for Recording {
    type Target = Recorded;

    fn deref(&self) -> &Recorded {
        self.0
            .as_deref()
            .expect("a recording is whole until it ends")
    }
}

impl std::ops::DerefMut for Recording {
    fn deref_mut(&mut self) -> &mut Recorded {
        self.0
            .as_deref_mut()
            .expect("a recording is whole until it ends")
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let Some(mut recorded) = self.0.take() else {
            return;
        };

        // A request the edge cuts off as it stops, or one that a panic
        // ends, is not one whose client left.

        if recorded.log.is_cutting() || std::thread::panicking() {
            return;
        }

        if let Some(waiting) = recorded.waiting {
            recorded.record.queue = waiting.elapsed();
        }

        if let Some(dispatched) = recorded.dispatched {
            recorded.record.application = dispatched.elapsed();
        }

        let (status, reason) = CLIENT_GONE;
        recorded.complete(status, reason, 0);
    }
}

/// A client's request while the edge waits for something before it has a
/// recording: an authentication handler's answer, or the delay of a rate
/// limit. Dropped before the wait is over, it records that the client
/// left, as a [`Recording`] does.
pub(crate) struct Pending<'a> {
    asked: Option<(&'a Context<'a>, &'a http::request::Parts)>,
}

impl<'a> Pending<'a> {
    pub(crate) fn new(context: &'a Context<'a>, parts: &'a http::request::Parts) -> Self {
        Self {
            asked: Some((context, parts)),
        }
    }

    /// The wait is over.
    pub(crate) fn over(mut self) {
        self.asked = None;
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some((context, parts)) = self.asked {
            let mut recording = Recording::new(context, parts);
            recording.started = context.arrived;
            drop(recording);
        }
    }
}

/// Record a response the edge produced itself, such as a static file,
/// in the access log.
pub(crate) fn record(
    context: &Context<'_>,
    parts: &http::request::Parts,
    status: u16,
    reason: &str,
    bytes: u64,
) {
    Recording::new(context, parts).complete(status, reason, bytes);
}

impl Recording {
    pub(crate) fn new(context: &Context<'_>, parts: &http::request::Parts) -> Self {
        // Section 11.2: the combined format names the referrer and the
        // user agent, which are kept only while it is written.

        let agent = context.access_log.wants_agent();
        let header = |parts: &http::request::Parts, name: http::HeaderName| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };

        let record = Record {
            started: SystemTime::now(),
            request_id: context.request_id.to_owned(),
            client: context.peer.ip(),
            app: context.app.clone(),
            release: context.release.clone(),
            host: context
                .server_name
                .clone()
                .unwrap_or_else(|| requested_host(parts)),
            virtual_host: context
                .virtual_host
                .as_deref()
                .unwrap_or_default()
                .to_owned(),
            names: context.names.clone(),
            referer: agent
                .then(|| header(parts, http::header::REFERER))
                .flatten(),
            user_agent: agent
                .then(|| header(parts, http::header::USER_AGENT))
                .flatten(),
            group: context.group.clone(),
            mount: if context.mount.is_empty() {
                crate::routing::DEFAULT_GROUP.to_owned()
            } else {
                context.mount.clone()
            },
            route: Arc::clone(&context.route),
            snapshot: context.snapshot,
            method: parts.method.as_str().to_owned(),
            target: context.client_target.clone().unwrap_or_else(|| {
                parts
                    .uri
                    .path_and_query()
                    .map_or_else(|| parts.uri.path().to_owned(), |target| target.to_string())
            }),
            app_path: context.app_path.clone(),
            version: format!("{:?}", parts.version),
            listener: context.listener.to_owned(),
            status: 0,
            reason: String::new(),
            bytes: 0,
            received: 0,
            worker: None,
            worker_pid: None,
            upstream: false,
            thread: None,
            retried: false,
            queue: Duration::ZERO,
            application: Duration::ZERO,
            total: Duration::ZERO,
            phases: Default::default(),
            waits: Default::default(),
            cpu: None,
            client_times: Default::default(),
            redirects: context.hops.clone(),
            rewrites: context
                .rewritten
                .as_ref()
                .map(|rewritten| rewritten.notes.clone())
                .unwrap_or_default(),
            client_class: context.client_class.to_string(),
            websocket: None,
            handoff: None,
            connection: context.connection.id.clone(),
            connection_requests: context.connection_request,
        };

        let started = Instant::now();
        let first_hop = context.handler.is_none() && context.hops.is_empty();
        let mut record = record;

        // Section 11.1: the client's own request took this long to
        // arrive; a request the edge made or sent on was not read.

        record.client_times.read = context.read.filter(|_| first_hop);

        Self(Some(Box::new(Recorded {
            log: Arc::clone(&context.access_log),
            silent: context.handler.is_some(),
            in_flight: context.access_log.begin(&record),
            record,
            started,
            entered: if first_hop { context.arrived } else { started },
            head_at: None,
            received: Arc::clone(&context.received),
            noted: context.noted.clone(),
            waiting: None,
            dispatched: None,
        })))
    }

    /// The request is over: what it has recorded, which its drop then
    /// leaves alone.
    fn end(mut self) -> Box<Recorded> {
        self.0.take().expect("a recording is whole until it ends")
    }

    /// Section 4.10: the request went on by internal redirect. The hop
    /// counts in the metrics of the application that answered it; the
    /// line is written once the chain ends.
    pub(crate) fn hop(self, status: u16) {
        self.end().hop(status);
    }

    /// The worker accepted a WebSocket: the request ends here, its line
    /// written with the handshake's time, and the socket is listed and
    /// counted as open until the returned guard is closed.
    pub(crate) fn open_websocket(self) -> crate::access::WebSocket {
        self.end().open_websocket()
    }

    pub(crate) fn complete(self, status: u16, reason: &str, bytes: u64) {
        self.end().complete(status, reason, bytes);
    }
}

impl Recorded {
    /// The worker says how far the request has got (section 5.5): what
    /// its listing shows, and the CPU time its record has should the
    /// worker say no more of it.
    pub(crate) fn progressed(&mut self, said: &pb::Progress) {
        if let Some(cpu_us) = said.cpu_us {
            self.record.cpu = Some(Duration::from_micros(cpu_us));
        }

        self.in_flight.progressed(said);
    }

    /// The response head arrived from a worker or an upstream after
    /// `application`: the record takes the time, and a development run
    /// notes it with the queue's for the response (section 4.20), and
    /// what the worker spent loading modules for the first time before
    /// the head and waiting on other threads' loads, unless this hop is
    /// a sub-request of the edge's own.
    pub(crate) fn head_arrived(
        &mut self,
        application: Duration,
        imports: Duration,
        import_wait: Duration,
    ) {
        self.record.application = application;
        self.dispatched = None;
        self.head_at = Some(self.started.elapsed());

        if let Some(noted) = &self.noted
            && !self.silent
        {
            noted.note(crate::development::Timing {
                queue: self.record.queue,
                application,
                imports,
                import_wait,
                pickup: self.record.phases.pickup,
                gil: self.record.phases.gil,
                event_loop: self.record.phases.event_loop,
            });
        }
    }

    /// The request starts its wait for a worker slot at `queued`: its
    /// time at the edge until then is the `edge` phase, taken the first
    /// time, since a request sent again waits again.
    pub(crate) fn queued(&mut self, queued: Instant) {
        self.waiting = Some(queued);
        self.dispatched = None;

        if self.record.phases.edge.is_none() {
            self.record.phases.edge = Some(queued.saturating_duration_since(self.entered));
        }
    }

    /// The wait for a worker slot that began at `queued` is over, whether
    /// one was found or not.
    pub(crate) fn waited(&mut self, queued: Instant) {
        self.waiting = None;
        self.record.queue = queued.elapsed();
    }

    /// The request goes to its worker, or upstream.
    pub(crate) fn sent(&mut self, dispatched: Instant) {
        self.dispatched = Some(dispatched);
    }

    /// The request opened a connection to its worker, in `connect`,
    /// rather than taking one kept idle: its `connect` phase, added up
    /// when it is sent again. The time is within its queue time as well.
    pub(crate) fn connected(&mut self, connect: Option<Duration>) {
        if let Some(connect) = connect {
            let phases = &mut self.record.phases;
            phases.connect = Some(phases.connect.unwrap_or_default() + connect);
        }
    }

    /// Take the request body's bytes read since the last record of this
    /// request took them, so a chain of hops counts them once.
    fn take_received(&mut self) {
        self.record.received += self.received.swap(0, std::sync::atomic::Ordering::Relaxed);
    }

    fn hop(mut self: Box<Self>, status: u16) {
        self.record.status = status;
        self.record.total = self.started.elapsed();
        self.take_received();
        self.log.record_hop(&self.record);
    }

    fn open_websocket(mut self: Box<Self>) -> crate::access::WebSocket {
        self.record.status = 101;
        self.record.total = self.started.elapsed();
        let opened = self.record.clone();
        let log = Arc::clone(&self.log);

        if let Some(noted) = &self.noted {
            noted.logged(&self.record);
        }

        log.record(self.record);
        log.open_websocket(opened)
    }

    fn complete(mut self: Box<Self>, status: u16, reason: &str, bytes: u64) {
        self.record.status = status;
        self.record.reason = reason.to_owned();
        self.record.bytes = bytes;
        self.record.total = self.started.elapsed();
        self.record.phases.body = self
            .head_at
            .map(|head_at| self.record.total.saturating_sub(head_at));
        self.take_received();

        // Section 4.12: an error page sub-request counts in the metrics
        // of the application that served it, while the line is the
        // failed request's own.

        if self.silent {
            self.log.record_hop(&self.record);
        } else {
            // Section 11.7: a development run's record of the request
            // takes the access log's.

            if let Some(noted) = &self.noted {
                noted.logged(&self.record);
            }

            self.log.record(self.record);
        }
    }
}

/// Answer a plain HTTP request with a redirect to the HTTPS listener
/// (--https-only, section 13.1). 307 keeps the method and is never cached,
/// so a later run without TLS on the same port is unaffected.
/// Answer a request the routing tables refuse (421 or 404), recording it
/// in the access log like any other edge-generated response.
pub(crate) fn reject(
    parts: &http::request::Parts,
    context: &Context<'_>,
    problem: Problem,
) -> Response<ResponseBody> {
    let recording = Recording::new(context, parts);
    failing(context, parts, Some(recording)).respond(problem)
}

/// How a request's failures are answered, with `recording` completed by
/// the first failure answered.
pub(crate) fn failing<'a>(
    context: &'a Context<'_>,
    parts: &http::request::Parts,
    recording: Option<Recording>,
) -> Failing<'a> {
    Failing {
        request_id: context.request_id,
        max_body_size: context.limits.max_body_size,
        body_cap: context.limits.body_cap_note(),
        deadline_cap: context.limits.deadline_cap_note(),
        negotiation: Negotiation::from_headers(&parts.headers, context.development),
        occasions: context.occasions,
        version: parts.version,
        recording: Mutex::new(recording),
        dispatched: OnceLock::new(),
        errors: &context.errors,
        asked: errors::Asked::new(parts, context.scheme, &context.app, &context.release),
        decoding: decoding_note(parts),
    }
}

/// The note of the decoder of a request's body, when the edge decodes
/// it.
fn decoding_note(parts: &http::request::Parts) -> Option<Arc<crate::body::CutNote>> {
    parts
        .extensions
        .get::<crate::body::Decoded>()
        .map(|decoded| Arc::clone(&decoded.note))
}

pub(crate) fn redirect_to_https(
    parts: &http::request::Parts,
    context: &Context<'_>,
    to: SocketAddr,
) -> Response<ResponseBody> {
    redirect(parts, context, Some(to), None, false)
}

/// Answer a request with the redirect a rewrite rule gives it (section
/// 4.23): `status` to `location`, with no body.
pub(crate) fn rule_redirect(
    parts: &http::request::Parts,
    context: &Context<'_>,
    status: StatusCode,
    location: &str,
) -> Response<ResponseBody> {
    let recording = Recording::new(context, parts);
    let empty = Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync();
    let mut response = Response::new(empty);
    *response.status_mut() = status;
    let headers = response.headers_mut();

    if let Ok(value) = http::HeaderValue::from_str(location) {
        headers.insert(http::header::LOCATION, value);
    }

    headers.insert(http::header::CONTENT_LENGTH, http::HeaderValue::from(0));
    headers.insert(http::header::SERVER, http::HeaderValue::from_static("muru"));
    recording.complete(status.as_u16(), "", 0);
    response
}

/// Redirect a request to the same path and query elsewhere (section
/// 4.3): over HTTPS on the port of `https`, under the name `canonical`
/// in place of the one the client used, or both. The answer is 307, or
/// 308 when `permanent`; both have the client repeat its method and body
/// (issue 1239).
pub(crate) fn redirect(
    parts: &http::request::Parts,
    context: &Context<'_>,
    https: Option<SocketAddr>,
    canonical: Option<&str>,
    permanent: bool,
) -> Response<ResponseBody> {
    let recording = Recording::new(context, parts);
    let asked = context.forwarded_host.clone().or_else(|| {
        parts
            .headers
            .get(http::header::HOST)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .or_else(|| parts.uri.authority().map(|authority| authority.to_string()))
    });

    let host = canonical
        .map(str::to_owned)
        .or_else(|| {
            asked
                .as_deref()
                .map(|asked| crate::routing::host_only(asked).to_owned())
        })
        .unwrap_or_else(|| match https.map_or(context.local.ip(), |to| to.ip()) {
            std::net::IpAddr::V4(ip) => ip.to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
        });

    // Over HTTPS the port is the TLS listener's. Otherwise it is the one
    // the client used, which its Host header carries when it is not the
    // scheme's own.

    let (scheme, port) = match https {
        Some(to) => ("https", (to.port() != 443).then(|| to.port())),
        None => {
            let own = if context.scheme == "https" { 443 } else { 80 };
            let port = context.forwarded_port.or_else(|| {
                let asked = asked.as_deref()?;
                asked
                    .strip_prefix(crate::routing::host_only(asked))?
                    .strip_prefix(':')?
                    .parse()
                    .ok()
            });
            (context.scheme, port.filter(|port| *port != own))
        }
    };

    let port = port.map_or_else(String::new, |port| format!(":{port}"));
    let location = format!("{scheme}://{host}{port}{}", recording.record.target);
    let empty = Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync();

    let status = if permanent {
        StatusCode::PERMANENT_REDIRECT
    } else {
        StatusCode::TEMPORARY_REDIRECT
    };
    let mut response = Response::new(empty);
    *response.status_mut() = status;
    let headers = response.headers_mut();

    if let Ok(value) = http::HeaderValue::from_str(&location) {
        headers.insert(http::header::LOCATION, value);
    }

    headers.insert(http::header::CONTENT_LENGTH, http::HeaderValue::from(0));
    headers.insert(http::header::SERVER, http::HeaderValue::from_static("muru"));
    recording.complete(status.as_u16(), "", 0);
    response
}

/// Send a request to a worker of the pool and relay its response. `body`
/// is the client's body, or none for a redirected sub-request, which
/// has none (issue 1235); `flags` say which response
/// forms from the mount count as internal redirects (section 4.10).
pub async fn handle(
    parts: &mut http::request::Parts,
    body: Option<crate::body::RequestBody>,
    pool: Arc<LinkPool>,
    context: &Context<'_>,
    flags: RedirectFlags,
) -> Handled {
    // Section 6.13: a client's gRPC call to a release that registered
    // gRPC methods takes its own path.

    if context.internal.is_none() && context.handler.is_none() && pool.serves_grpc() {
        if context.grpc_web.is_preflight(parts) {
            let response = context.grpc_web.preflight(parts);
            Recording::new(context, parts).complete(response.status().as_u16(), "", 0);
            return Handled::Response(response);
        }

        if let Some(protocol) = crate::grpc::Protocol::of(&parts.headers) {
            let mut response = crate::grpc::handle(parts, body, pool, context, protocol).await;

            if protocol.is_web() {
                context.grpc_web.decorate(&parts.headers, &mut response);
            }

            return Handled::Response(response);
        }
    }

    // Section 4.6 (issue 153): a body with a content coding reaches the
    // application only as it asked for it. Refused, the answer comes
    // before any of the body is read; decoded, the request goes on as
    // one whose body has no coding and no length.

    let mut body = body;

    if let Some(incoming) = body.as_mut()
        && !incoming.is_end_stream()
        && let Some(refusal) = take_encoded(parts, incoming, context)
    {
        return Handled::Response(refusal);
    }

    // Section 4.11: an upload route with precheck asks the application
    // with the headers alone before the body is read, and anything but a
    // 2xx is the answer; the client is told to send its body only after.

    if let Some(policy) = &context.upload
        && policy.precheck
        && body.as_ref().is_some_and(|body| !body.is_end_stream())
    {
        let mut redirected = None;
        let response = handle_inner(
            parts,
            None,
            Arc::clone(&pool),
            context,
            flags,
            true,
            &mut redirected,
        )
        .await;

        if let Some(redirect) = redirected {
            return Handled::Redirect(redirect);
        }

        if !response.status().is_success() {
            return Handled::Response(response);
        }
    }

    let mut redirected = None;
    let response = handle_inner(parts, body, pool, context, flags, false, &mut redirected).await;

    match redirected {
        Some(redirect) => Handled::Redirect(redirect),
        None => Handled::Response(response),
    }
}

/// What becomes of a client's body that has a content coding (section
/// 4.6, issue 153), by the request's `request_encoding`: none when the
/// request goes on, with the body set to decode and the headers that
/// described the encoded body removed when the edge decodes it, and the
/// refusal otherwise.
fn take_encoded(
    parts: &mut http::request::Parts,
    body: &mut crate::body::RequestBody,
    context: &Context<'_>,
) -> Option<Response<ResponseBody>> {
    let codings = crate::body::codings(&parts.headers);

    if codings.is_empty() {
        return None;
    }

    let refuse = |accepted: &'static str, text: &'static str| {
        let failing = failing(context, parts, Some(Recording::new(context, parts)));
        let mut response = failing.close(Problem::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_encoding",
            text,
        ));
        response.headers_mut().insert(
            http::header::ACCEPT_ENCODING,
            HeaderValue::from_static(accepted),
        );
        response
    };

    match context.bodies.encoding.unwrap_or_default() {
        Encoded::Pass => return None,
        Encoded::Reject => {
            return Some(refuse(
                "identity",
                "The request body has a Content-Encoding, which the application does not take. \
                 A requests rule or a route with request_encoding = 'decode' has the body \
                 decoded for it, and 'pass' gives it the body as it was sent.",
            ));
        }
        Encoded::Decode => {}
    }

    // The length comes first: a body without one is refused where the
    // application takes none, whatever its coding. An upload takes it.

    let declared = parts
        .headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());

    if declared.is_none()
        && context.upload.is_none()
        && context.bodies.chunked.unwrap_or_default() == Undeclared::Reject
    {
        let failing = failing(context, parts, Some(Recording::new(context, parts)));
        return Some(failing.length_required());
    }

    // max_body_size bounds the body as sent as well as decoded.

    let limit = context.limits.max_body_size;

    if declared.is_some_and(|length| length > limit) {
        let failing = failing(context, parts, Some(Recording::new(context, parts)));
        return Some(failing.too_large());
    }

    let coding = match &codings[..] {
        [one] => crate::body::Coding::named(one),
        _ => None,
    };

    let note = coding.and_then(|coding| body.decode(coding, limit).ok());

    let (Some(coding), Some(note)) = (coding, note) else {
        return Some(refuse(
            "gzip, zstd, br",
            "The request body's Content-Encoding is not one the edge decodes: gzip, zstd \
             or br, one at a time.",
        ));
    };

    // What described the encoded body describes nothing now.

    for name in [
        http::header::CONTENT_ENCODING,
        http::header::CONTENT_LENGTH,
        HeaderName::from_static("content-md5"),
        HeaderName::from_static("content-digest"),
        HeaderName::from_static("repr-digest"),
    ] {
        parts.headers.remove(name);
    }

    parts.extensions.insert(crate::body::Decoded {
        coding,
        received_length: declared,
        note,
    });
    None
}

/// `handle` itself: a redirect is reported through `redirected`, with a
/// placeholder response the caller discards. A `precheck` request goes
/// with the headers alone and is logged as a hop when it is allowed.
#[allow(clippy::too_many_arguments)] // two call sites; each argument is a distinct part of the request
async fn handle_inner(
    parts: &mut http::request::Parts,
    mut body: Option<crate::body::RequestBody>,
    mut pool: Arc<LinkPool>,
    context: &Context<'_>,
    flags: RedirectFlags,
    precheck: bool,
    redirected: &mut Option<Box<Redirect>>,
) -> Response<ResponseBody> {
    let upgrade = crate::websocket::detect(parts);
    let mut head = request_head(parts, context);
    let limits = &context.limits;

    if precheck {
        head.precheck = true;
        head.expect_continue = false;
    }

    // Sections 4.12 and 4.16: an application asked for an error page or
    // an authorization decision gets the handler's budget out of what is
    // left of the deadline, queueing included.

    let (mut deadline, queue_timeout) = if let Some(budget) = context.handler {
        (
            (context.arrived + limits.request_deadline).min(Instant::now() + budget),
            limits.queue_timeout.min(budget),
        )
    } else {
        (
            context.arrived + limits.request_deadline,
            limits.queue_timeout,
        )
    };
    head.deadline_unix_ms = unix_deadline(deadline);
    let mut recording = Recording::new(context, parts);
    let failing = Failing {
        request_id: context.request_id,
        max_body_size: limits.max_body_size,
        body_cap: limits.body_cap_note(),
        deadline_cap: limits.deadline_cap_note(),
        negotiation: Negotiation::from_headers(&parts.headers, context.development),
        occasions: context.occasions,
        version: parts.version,
        recording: Mutex::new(None),
        dispatched: OnceLock::new(),
        errors: &context.errors,
        asked: errors::Asked::new(parts, context.scheme, &context.app, &context.release),
        decoding: decoding_note(parts),
    };

    head.max_body_size = limits.max_body_size;
    if head
        .content_length
        .is_some_and(|length| length > limits.max_body_size)
    {
        *failing.recording.lock().expect("recording poisoned") = Some(recording);
        return failing.too_large();
    }

    // What the edge holds whole of the body: the form an upload leaves.

    let mut buffered: Option<Bytes> = None;

    // Section 4.11: an upload route receives the body into the spool
    // first. The application sees the rewritten form, or an empty body
    // for a raw upload, with the files by descriptor, and the request
    // deadline runs from when the upload has arrived.

    let mut received: Option<crate::uploads::Received> = None;

    if !precheck
        && buffered.is_none()
        && let Some(policy) = context.upload.as_ref()
        && let Some(incoming) = body.as_mut()
        && !incoming.is_end_stream()
    {
        let receiving = Instant::now();

        let outcome = match context.spool.as_ref() {
            Some(spool) => {
                crate::uploads::receive(
                    policy,
                    spool,
                    &context.app,
                    &parts.headers,
                    incoming,
                    limits.max_body_size,
                    limits.body_idle_timeout,
                )
                .await
            }
            None => Err(crate::uploads::Refusal::SpoolFull(Some(
                std::io::Error::other("the edge has no spool directory"),
            ))),
        };

        match outcome {
            Ok(Some(upload)) => {
                // Section 11.1: the body was read from the client before
                // the request was sent anywhere, which is part of how
                // long the request took to arrive.

                let reading = receiving.elapsed();
                recording.record.client_times.read =
                    Some(recording.record.client_times.read.unwrap_or_default() + reading);
                let length = upload.body.len() as u64;
                set_content_length(&mut head, length);
                head.content_length = Some(length);
                head.body_buffered = true;
                head.expect_continue = false;
                head.uploads = upload.refs();
                buffered = Some(upload.body.clone());
                received = Some(upload);
                deadline = Instant::now() + limits.request_deadline;
                head.deadline_unix_ms = unix_deadline(deadline);
            }
            Ok(None) => {}
            Err(crate::uploads::Refusal::BodyTooLarge) => {
                *failing.recording.lock().expect("recording poisoned") = Some(recording);
                return failing.too_large();
            }
            Err(_) if failing.undecoded().is_some() => {
                // The decoder stopped the body, and says why.

                *failing.recording.lock().expect("recording poisoned") = Some(recording);
                return failing.undecoded().expect("checked above");
            }
            Err(refusal) => {
                match &refusal {
                    crate::uploads::Refusal::SpoolFull(Some(error)) => {
                        tracing::warn!(%error, app = %context.app, "storing an upload failed");
                    }
                    crate::uploads::Refusal::SpoolFull(None) => {
                        tracing::warn!(app = %context.app, "an upload was refused: the spool quota is reached");
                    }
                    crate::uploads::Refusal::Malformed(error) => {
                        tracing::debug!(%error, "a multipart upload could not be parsed");
                    }
                    _ => {}
                }

                let problem = refusal
                    .problem()
                    .expect("only a body over max_body_size has none");
                *failing.recording.lock().expect("recording poisoned") = Some(recording);
                return failing.close(problem);
            }
        }
    }

    // Section 4.6 (issue 1231): a body without a declared length, which
    // no upload received, is refused before any of it is read unless the
    // application has said it reads one to its end. It then goes to the
    // worker as it arrives, with no length, and is counted on the way.
    // A body the edge decodes (issue 153) has no length whatever the
    // client declared, and goes the same way.

    let undeclared = buffered.is_none()
        && upgrade.is_none()
        && head.content_length.is_none()
        && body.as_ref().is_some_and(|body| !body.is_end_stream());

    let decoded = failing.decoding.is_some();

    if undeclared && !decoded && context.bodies.chunked.unwrap_or_default() == Undeclared::Reject {
        *failing.recording.lock().expect("recording poisoned") = Some(recording);
        return failing.length_required();
    }

    let counted = undeclared.then_some(limits.max_body_size);

    let expect_continue = head.expect_continue && !head.body_buffered;

    // Section 4.8: a worker that closes its connection before it has read
    // the request head, because it is stopping or has just gone, has seen
    // none of the request, so the request goes once more, to another
    // worker where there is one.

    let mut avoid: Option<usize> = None;
    let mut retried = false;

    // Issue 993: what a worker that did not start the request was sent of
    // a body passed on as it arrives, sent first to the next.

    let mut replayed: Vec<Bytes> = Vec::new();

    // Section 5.3 (issue 986): a worker that is stopping says so in
    // place of a response to a request it did not start, and that
    // request goes once more as well, when all of it is still here to
    // send.

    let (back, mut reader, response, upgrading, dispatched, held) = 'send: loop {
        let (back, reader, mut writer, end, upgrading) = loop {
            let queued = Instant::now();
            recording.queued(queued);

            if retried {
                recording.in_flight.queued_again();
            }

            let mut opening = false;

            let acquired = tokio::time::timeout(
                queue_timeout,
                pool.acquire_avoiding(
                    &head.mount,
                    avoid,
                    upgrade.is_some(),
                    queue_timeout,
                    &mut opening,
                ),
            )
            .await;

            // The time waited is recorded whether a worker was found or not,
            // so a 503 for the queue timeout logs the whole wait.

            recording.waited(queued);

            let lease = match acquired {
                Ok(Ok(lease)) => lease,
                Ok(Err(unserved)) => {
                    if let Unserved::NoWorker(error) = &unserved {
                        tracing::warn!(%error, "no worker connection");
                    }

                    *failing.recording.lock().expect("recording poisoned") = Some(recording);
                    return failing.respond(unserved.problem());
                }
                Err(_) if opening => {
                    // Issue 1328: the request had its slot, and its time
                    // ran out on a worker that had still to answer on the
                    // connection opened for it. No worker was busy, so it
                    // is refused as it is when the worker's own time to
                    // answer runs out first.

                    tracing::warn!(
                        "no worker connection: the worker had not answered HELLO when the queue timeout ran out"
                    );
                    let mut problem = Problem::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "no_workers",
                        "No worker is available to handle the request.",
                    );
                    problem.retry_after = Some(1);
                    *failing.recording.lock().expect("recording poisoned") = Some(recording);
                    return failing.respond(problem);
                }
                Err(_) => {
                    // Section 7.6: the queue wait is bounded by queue_timeout.
                    // A pool waiting for a wake had no worker to be busy: the
                    // group was at zero, its host was starting, or its
                    // workers were on their way (section 7.4).

                    let mut problem = if pool.wakes().is_some() {
                        Problem::new(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "cold_start_timeout",
                            "No worker had started for the request within the queue timeout.",
                        )
                    } else {
                        Problem::new(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "queue_timeout",
                            "Every worker stayed busy for the whole queue timeout.",
                        )
                    };
                    problem.retry_after = Some(1);
                    *failing.recording.lock().expect("recording poisoned") = Some(recording);
                    return failing.respond(problem);
                }
            };

            let Lease {
                conn,
                permit,
                worker,
                number,
                borrowed,
                on_loop,
                websockets,
                records,
                woken,
                connect,
            } = lease;
            head.borrowed = borrowed;
            recording.connected(connect);

            if let Some(woken) = woken {
                pool = woken;
            }

            let Conn {
                reader,
                mut writer,
                pid,
            } = conn;
            recording.record.worker = Some(number);
            recording.record.worker_pid = pid;
            recording.record.retried = retried;
            recording
                .in_flight
                .dispatched(number, pid, on_loop, recording.record.queue);

            // Section 5.6: a worker that takes websocket scopes gets the
            // upgrade as one, with no body; any other worker sees an ordinary
            // request.

            let upgrading = upgrade.is_some() && websockets;
            head.scope = if upgrading {
                pb::Scope::Websocket as i32
            } else {
                pb::Scope::Http as i32
            };

            // Section 11.7: a development run that keeps records asks the
            // worker for its part of the record of a client's request, sent
            // after the response; not for a sub-request of the edge's own.

            let noted = context
                .noted
                .as_ref()
                .filter(|noted| noted.recorded())
                .filter(|_| records && !upgrading && !precheck && context.handler.is_none());
            head.record = noted.is_some();

            let end = upgrading
                || buffered.as_ref().map_or_else(
                    || replayed.is_empty() && body.as_ref().is_none_or(|body| body.is_end_stream()),
                    Bytes::is_empty,
                );
            let frame_flags = if end { flag::END } else { 0 };

            // Section 5.3: the head says when it was written, by the
            // clock the worker reads too, which is how the worker tells
            // how long the head took to reach it.

            head.dispatched_mono_ns = muru_proto::clock::monotonic_ns();
            head.no_cpu = context.access_log.no_request_cpu();

            // Section 5.7: stored uploads go with the request head, attached
            // to its first bytes.

            let written = match &received {
                Some(upload) if !upload.files.is_empty() => {
                    let encoded = frame::encode_message(kind::REQUEST, frame_flags, &head);
                    muru_proto::descriptors::write_with_fds(&mut writer, &encoded, &upload.fds())
                        .await
                }
                _ => {
                    let encoded = frame::encode_message(kind::REQUEST, frame_flags, &head);
                    writer.write_all(&encoded).await
                }
            };

            match written {
                Ok(()) => {
                    let back = Return::new(Arc::clone(&pool), worker, pid, permit);

                    if let Some(noted) = noted {
                        back.expect_record(Arc::clone(noted));
                    }

                    break (back, reader, writer, end, upgrading);
                }
                Err(error) if !retried => {
                    tracing::debug!(%error, worker, "the worker closed its connection before reading the request; sending it again");
                    pool.forget_idle(worker);
                    drop(permit);
                    retried = true;
                    avoid = Some(worker);
                }
                Err(error) => {
                    tracing::warn!(%error, worker, "writing the request head failed again");
                    pool.forget_idle(worker);
                    drop(permit);
                    *failing.recording.lock().expect("recording poisoned") = Some(recording);
                    return failing.respond(Problem::new(
                        StatusCode::BAD_GATEWAY,
                        "worker_unavailable",
                        "The worker closed its connection before reading the request.",
                    ));
                }
            }
        };

        let dispatched = Instant::now();
        failing.put_recording(Some(recording));
        failing.sent(dispatched);

        // The stored files stay until the request ends: an unnamed one
        // vanishes with its last descriptor, a named one is removed. The
        // request can be sent again while all of it is still here, which a
        // body passed on as it arrives is while what was written of it is
        // kept (issue 993).

        let mut pumping: Option<Arc<Replay<crate::body::RequestBody>>> = None;

        if let Some(upload) = received.take() {
            back.hold(upload);
        }

        match buffered.clone() {
            _ if upgrading && upgrade.is_some() => back.give_writer(Some(writer)),
            Some(data) if !data.is_empty() => {
                match frame::write(&mut writer, kind::BODY, flag::END, data).await {
                    Ok(()) => back.give_writer(Some(writer)),
                    Err(error) => {
                        tracing::warn!(%error, "writing the request body failed");
                        back.give_writer(None);
                    }
                }
            }
            Some(_) => back.give_writer(Some(writer)),
            None if end => back.give_writer(Some(writer)),
            None => {
                let replay = Replay::new();
                back.body_pending();
                tokio::spawn(pump_body(
                    std::mem::take(&mut replayed),
                    body.take(),
                    writer,
                    Arc::clone(&back),
                    Arc::clone(&replay),
                    expect_continue,
                    limits.body_idle_timeout,
                    counted,
                ));
                pumping = Some(replay);
            }
        }

        // From here a client that leaves drops this with the request.

        let mut awaited = Awaited::new(
            reader,
            Arc::clone(&back),
            head.mount.clone(),
            limits.response_idle_timeout,
        );

        // Section 5.5 (issue 1276): while a debugger holds the request
        // at a breakpoint the deadline's clock is stopped, and the time
        // it was held is given back when the debugger lets it go.

        let mut held: Option<Instant> = None;

        let response = loop {
            let next = if held.is_some() {
                awaited.frame().await
            } else {
                match tokio::time::timeout_at(deadline.into(), awaited.frame()).await {
                    Ok(next) => next,
                    Err(_) => {
                        // Section 7.6: the deadline cancels the request, as
                        // `awaited` is dropped. Its place in the worker is
                        // free once the worker is done with it.

                        drop(awaited);
                        return failing.respond(failing.past_deadline("application"));
                    }
                }
            };

            match next {
                Ok(Some(next)) if next.kind == kind::CONTINUE => back.continue_request(),

                // Section 5.3: what the request waited for, sent ahead
                // of a head that ends the response with it.
                Ok(Some(next)) if next.kind == kind::TOTALS => {
                    if let Some(recording) = failing
                        .recording
                        .lock()
                        .expect("recording poisoned")
                        .as_mut()
                    {
                        let totals = pb::End::decode(next.payload).unwrap_or_default();
                        recording.record.take_totals(&totals);
                    }
                }
                Ok(Some(next)) if next.kind == kind::HOLD => {
                    let hold = pb::Hold::decode(next.payload).unwrap_or_default();
                    deadline = held_deadline(deadline, &mut held, hold.held, Instant::now());
                }

                // Section 5.5 (issue 1451): how far the request has got,
                // which its listing says.
                Ok(Some(next)) if next.kind == kind::PROGRESS => {
                    let said = pb::Progress::decode(next.payload).unwrap_or_default();

                    if let Some(recording) = failing
                        .recording
                        .lock()
                        .expect("recording poisoned")
                        .as_mut()
                    {
                        recording.progressed(&said);
                    }
                }
                Ok(Some(next)) if next.kind == kind::DETACH => {
                    // Section 6.14: the request was handed across in the
                    // worker, so it counts on the other side now.

                    let detach = pb::Detach::decode(next.payload).unwrap_or_default();
                    let to_loop = detach.target == pb::detach::Target::Loop as i32;
                    back.detach(to_loop, &head.mount);

                    if let Some(recording) = failing
                        .recording
                        .lock()
                        .expect("recording poisoned")
                        .as_mut()
                    {
                        recording.record.handoff = Some(if to_loop { "asgi" } else { "wsgi" });
                        recording.in_flight.handed(to_loop);
                    }
                }
                Ok(Some(next)) if next.kind == kind::RESPONSE => {
                    if let Some(replay) = &pumping {
                        replay.release();
                    }

                    // A body that broke off on its way to the worker is
                    // answered for what became of it; what the worker
                    // made of the part it had is not delivered.

                    if let Some(response) = failing.body_cut(&back) {
                        awaited.give_up();
                        return response;
                    }

                    break next;
                }
                Ok(Some(next)) if next.kind == kind::END => {
                    // The application failed before producing a head: the
                    // worker says why, and the connection is still good.

                    back.give_reader(awaited.take());
                    back.abort_request();

                    // An application that read a body cut short fails on
                    // the read (issue 1234), and the answer is for the
                    // body, not for the failure.

                    if let Some(response) = failing.body_cut(&back) {
                        return response;
                    }

                    let end = pb::End::decode(next.payload).unwrap_or_default();

                    if let Some(recording) = failing
                        .recording
                        .lock()
                        .expect("recording poisoned")
                        .as_mut()
                    {
                        recording.record.take_totals(&end);
                    }

                    return failing.worker_failed(end);
                }
                Ok(Some(next)) if next.kind == kind::STOPPING => {
                    // The worker is stopping and did not start the request.
                    // The other connections kept to it are as good as
                    // closed, so they go, and the next one made to its path
                    // reaches whatever listens there now.

                    let again = match &pumping {
                        _ if retried => false,
                        None => true,
                        Some(replay) => match replay.take().await {
                            Some((sent, rest)) => {
                                replayed = sent;
                                body = rest;
                                true
                            }
                            None => false,
                        },
                    };

                    let record = back.record.lock().expect("record poisoned").take();
                    pool.forget_idle(back.worker);
                    back.abort_request();
                    let taken = failing.recording.lock().expect("recording poisoned").take();

                    match taken {
                        Some(taken) if again => {
                            tracing::debug!(
                                worker = back.worker,
                                "the worker is stopping and did not start the request; sending it again"
                            );
                            received = back.uploads.lock().expect("uploads poisoned").take();
                            awaited.give_up();
                            retried = true;
                            avoid = Some(back.worker);
                            recording = taken;
                            continue 'send;
                        }
                        taken => {
                            // The request's record is still owed by a
                            // worker that will not send it.

                            *back.record.lock().expect("record poisoned") = record;
                            awaited.give_up();
                            *failing.recording.lock().expect("recording poisoned") = taken;
                            return failing.respond(Problem::new(
                                StatusCode::BAD_GATEWAY,
                                "worker_unavailable",
                                "The worker stopped before reading the request.",
                            ));
                        }
                    }
                }
                Ok(Some(next)) => {
                    // Issue 734: a frame out of place says something other
                    // than a worker that went away, so the two are told apart.

                    tracing::warn!(
                        kind = next.kind,
                        "the worker sent an unexpected frame before the response head"
                    );
                    awaited.give_up();
                    return failing.worker_crashed(&format!(
                    "The worker sent an unexpected frame, of type {}, before the response head.",
                    next.kind
                ));
                }
                Ok(None) => {
                    awaited.give_up();
                    return failing.worker_crashed("The worker sent no response head.");
                }
                Err(error) => {
                    tracing::warn!(%error, "reading the response head failed");
                    awaited.give_up();
                    return failing.worker_crashed("The worker failed.");
                }
            }
        };

        break 'send (
            back,
            awaited
                .take()
                .expect("the wait keeps the read half until it is over"),
            response,
            upgrading,
            dispatched,
            held.is_some(),
        );
    };

    let upgrade = upgrade.filter(|_| upgrading);

    let response_end = response.is_end();
    let received_mono_ns = muru_proto::clock::monotonic_ns();
    let Ok(head) = pb::ResponseHead::decode(response.payload) else {
        back.give_reader(None);
        return failing.worker_crashed("The worker sent an invalid response head.");
    };
    let mut recording = failing.recording.lock().expect("recording poisoned").take();

    if let Some(recording) = recording.as_mut() {
        // Section 5.3: the head says where the worker's part of the
        // request went, and when it was produced.

        recording.record.phases.take_worker(&head, received_mono_ns);
        recording.record.thread = head.thread;
        recording.head_arrived(
            dispatched.elapsed(),
            Duration::from_secs_f64(head.imports_ms.max(0.0) / 1000.0),
            Duration::from_secs_f64(head.import_wait_ms.max(0.0) / 1000.0),
        );
        recording.record.status = u16::try_from(head.status).unwrap_or(500);
        recording.in_flight.responding(
            recording.record.status,
            recording.record.application,
            Some(&head),
        );

        // Section 11.7: a response flushed as it goes streams, for as long
        // as it needs to, which the listing says.

        if head.flush == pb::FlushPolicy::Immediate as i32 {
            recording.in_flight.streaming();
        }

        // Section 4.11: a precheck the application allows is a hop of the
        // request that follows it; one it refuses is the answer.

        recording.silent |= precheck && (200..300).contains(&recording.record.status);
    }

    let settles = matches!(
        failing.version,
        http::Version::HTTP_10 | http::Version::HTTP_11
    );

    // Section 4.10: an internal redirect is not a response for the client
    // but a request to route afresh. The rest of the worker's response
    // is drained so the connection goes back to the pool, and the hop
    // is counted for the application that answered it.

    if upgrade.is_none()
        && let Some(mut redirect) = redirect_from(&head, response_end, flags)
    {
        // What the application left unread of the request body is
        // discarded while the sub-request runs, which never sees it, and
        // the final response is what waits for that to end (issue 1240).

        set_aside(reader, &back, response_end, limits, false).await;

        if settles {
            redirect.settling = Some(back.settling());
        }

        if let Some(recording) = recording.take() {
            recording.hop(u16::try_from(head.status).unwrap_or(500));
        }

        *redirected = Some(Box::new(redirect));
        return failing.respond(Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "redirect",
            "The application redirected internally.",
        ));
    }

    // Section 4.12: the override replaces an error response of the
    // application's own with the error page, before any body byte goes
    // out. The rest of the response is drained as for a redirect.

    if upgrade.is_none()
        && context.handler.is_none()
        && let Some(problem) =
            override_from(&head, response_end, &failing.negotiation, &context.errors)
    {
        let read = set_aside(reader, &back, response_end, limits, settles).await;
        *failing.recording.lock().expect("recording poisoned") = recording.take();
        let response = failing.respond(problem);

        return if read {
            response
        } else {
            close_after(response, failing.version)
        };
    }

    // Section 4.9 (issue 848): the worker took a path hint from the
    // response, opened the file beneath its mount's roots and says how
    // that went. An opened file's descriptors follow the head, and the
    // edge serves the file in place of the response's body, with
    // static-file behavior.

    if upgrade.is_none()
        && let Some(hint) = head.path_hint.clone()
    {
        let opened = hint.outcome == pb::PathHintOutcome::Opened as i32 && !response_end;

        let (located, read) = if opened {
            match read_hinted(&mut reader, &hint.path, limits.response_idle_timeout).await {
                Ok(found) => (
                    Ok(found),
                    set_aside(reader, &back, true, limits, settles).await,
                ),
                Err(error) => {
                    tracing::warn!(
                        path = hint.path,
                        "reading a hinted file's descriptor failed: {error}"
                    );
                    back.give_reader(None);
                    back.abort_request();
                    *failing.recording.lock().expect("recording poisoned") = recording.take();
                    return failing
                        .worker_crashed("The worker failed while sending a hinted file.");
                }
            }
        } else {
            let located = if hint.outcome == pb::PathHintOutcome::Refused as i32 {
                Err(crate::static_files::Located::Refused)
            } else {
                Err(crate::static_files::Located::Missing)
            };

            (
                located,
                set_aside(reader, &back, response_end, limits, settles).await,
            )
        };

        let response = serve_hint(
            &hint.path,
            parts,
            context,
            &head,
            &failing,
            recording,
            Some(located),
        )
        .await;

        return if read {
            response
        } else {
            close_after(response, failing.version)
        };
    }

    // The worker accepted the WebSocket: finish the handshake and relay
    // messages for the life of the socket on the leased connection. Any
    // other answer is the response to the upgrade, sent as usual.

    if let Some(upgrade) = upgrade
        && head.status == 101
    {
        let Some(writer) = back.take_writer() else {
            back.give_reader(None);
            return failing.worker_crashed("The worker connection was lost.");
        };
        back.websocket_accepted();
        let response = crate::websocket::accepted_response(&upgrade, head.headers);
        tokio::spawn(crate::websocket::relay(crate::websocket::Relay {
            upgrade,
            reader,
            writer,
            back,
            socket: recording.map(Recording::open_websocket),
            limits: Arc::clone(&context.limits),
        }));
        return response;
    }

    // Section 4.5 (issue 1362): an event stream stays open and is idle
    // between events, so from its head on it does not count as an
    // ordinary request when a worker is chosen.

    if is_event_stream(&head) {
        back.long_lived();
    }

    let status = crate::status_code(head.status);
    let mut builder = Response::builder().status(status);

    if let Some(headers) = builder.headers_mut() {
        crate::copy_headers(headers, head.headers);

        if context.development {
            let host = parts
                .headers
                .get(http::header::HOST)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("this host");
            crate::warn_about_hsts(headers, host, parts.uri.path());
        }
    }

    if !head.reason.is_empty()
        && let Ok(reason) = hyper::ext::ReasonPhrase::try_from(head.reason.into_bytes())
    {
        builder = builder.extension(reason);
    }

    // A client still waiting for 100 Continue may send the body after this
    // response, so the connection cannot be reused (section 4.6).

    let mut close = expect_continue && !back.proceeded.load(Ordering::Relaxed);

    let response = if response_end {
        back.give_reader(Some(reader));
        back.abort_request();

        // Section 4.6: the rest of the request body is read or given up
        // before the response goes out, and the connection is kept only
        // when it was read.

        if settles && !back.request_settled().await {
            close = true;
        }

        if let Some(recording) = recording.take() {
            let status = recording.record.status;
            recording.complete(status, "", 0);
        }

        let empty = Empty::<Bytes>::new()
            .map_err(|never| match never {})
            .boxed_unsync();
        builder.body(empty)
    } else {
        // A body dropped sooner than this is one whose client has gone. An
        // error page's or an authorization decision's is dropped by the
        // edge, which has what it wanted.

        let bodiless = parts.method == http::Method::HEAD
            || context.handler.is_some()
            || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED);

        let wanted = if bodiless {
            Some(0)
        } else {
            builder
                .headers_ref()
                .and_then(|headers| headers.get(http::header::CONTENT_LENGTH))
                .and_then(|value| value.to_str().ok()?.parse().ok())
        };

        let stream = futures::stream::unfold(
            BodyState {
                reader: Some(reader),
                reading: frame::Reading::default(),
                wanted,
                back,
                recording,
                bytes: 0,
                idle_timeout: limits.response_idle_timeout,
                held,
                file: None,
                piece: None,
                settles,
                handed: None,
                blocked: None,
            },
            next_chunk,
        );
        builder.body(UnsyncBoxBody::new(StreamBody::new(stream)))
    };

    let mut response = match response {
        Ok(response) => response,
        Err(_) => return failing.worker_crashed("The worker sent an invalid response head."),
    };

    crate::activity::Patience::note(&mut response, limits.response_idle_timeout);

    if close {
        close_after(response, failing.version)
    } else {
        response
    }
}

/// The internal redirect a response head carries, if any (section 4.10):
/// X-Muru-Redirect always, X-Accel-Redirect and the CGI local redirect (a
/// 200 with a Location starting with `/` and no body) when the mount
/// opts in. The target must be an absolute path on this server.
pub(crate) fn redirect_from(
    head: &pb::ResponseHead,
    response_end: bool,
    flags: RedirectFlags,
) -> Option<Redirect> {
    const HEADER_PREFIX: &str = "x-muru-redirect-header-";

    // Nearly every response names no target, which its headers' names say
    // without any being copied.

    let names_target = |header: &pb::Header| {
        let is = |name: &str| header.name.eq_ignore_ascii_case(name.as_bytes());

        is("x-muru-redirect")
            || (flags.accel_redirect && is("x-accel-redirect"))
            || (flags.cgi_local_redirect && is("location"))
    };

    if !head.headers.iter().any(names_target) {
        return None;
    }

    let mut target: Option<String> = None;
    let mut accel: Option<String> = None;
    let mut location: Option<String> = None;
    let mut host = None;
    let mut empty_body = response_end;
    let mut headers = Vec::new();
    let mut merged = HeaderMap::new();

    for header in &head.headers {
        let name = String::from_utf8_lossy(&header.name).to_ascii_lowercase();
        let value = String::from_utf8_lossy(&header.value).trim().to_owned();

        match name.as_str() {
            "x-muru-redirect" => target = Some(value),
            "x-accel-redirect" => accel = Some(value),
            "x-muru-redirect-host" => host = Some(value),
            "location" => location = Some(value),
            "content-length" => empty_body |= value == "0",
            "content-disposition" | "cache-control" | "expires" | "set-cookie" | "vary" => {
                if let (Ok(name), Ok(value)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_bytes(&header.value),
                ) {
                    merged.append(name, value);
                }
            }
            "content-type" if !value.is_empty() => {
                if let Ok(value) = HeaderValue::from_bytes(&header.value) {
                    merged.insert(http::header::CONTENT_TYPE, value);
                }
            }
            name => {
                if let Some(added) = name.strip_prefix(HEADER_PREFIX)
                    && !added.is_empty()
                {
                    headers.push((added.to_owned(), header.value.clone()));
                }
            }
        }
    }

    if target.is_none() && flags.accel_redirect {
        target = accel;
    }

    if target.is_none()
        && flags.cgi_local_redirect
        && head.status == 200
        && empty_body
        && location
            .as_deref()
            .is_some_and(|location| location.starts_with('/'))
    {
        target = location;
    }

    let target = target?;

    if !target.starts_with('/') || target.starts_with("//") {
        tracing::warn!(%target, "an internal redirect must name an absolute path on this server; the response is sent as it is");
        return None;
    }

    Some(Redirect {
        target,
        host: host.filter(|name| !name.is_empty()),
        headers,
        merged,
        settling: None,
    })
}

/// The file hint by path a response head carries (section 4.9):
/// X-Muru-Sendfile, or the second header the policy names, with a value.
pub(crate) fn sendfile_from(head: &pb::ResponseHead, policy: &Sendfile) -> Option<String> {
    head.headers.iter().find_map(|header| {
        let name = String::from_utf8_lossy(&header.name).to_ascii_lowercase();

        if name == "x-muru-sendfile" || policy.header.as_deref() == Some(name.as_str()) {
            let value = String::from_utf8_lossy(&header.value).trim().to_owned();
            (!value.is_empty()).then_some(value)
        } else {
            None
        }
    })
}

/// Serve the file a hint names in place of the response it came with
/// (section 4.9), recording the outcome for the access log. `located` is
/// the file a worker opened, or why it did not; without it the edge looks
/// for the file beneath the upstream's or managed server's roots.
pub(crate) async fn serve_hint(
    path: &str,
    parts: &http::request::Parts,
    context: &Context<'_>,
    head: &pb::ResponseHead,
    failing: &Failing<'_>,
    recording: Option<Recording>,
    located: Option<Result<crate::static_files::Found, crate::static_files::Located>>,
) -> Response<ResponseBody> {
    let strip: Vec<&str> = std::iter::once("x-muru-sendfile")
        .chain(context.sendfile.header.as_deref())
        .collect();

    let served = match located {
        Some(located) => {
            crate::static_files::serve_located(
                path,
                located,
                &parts.method,
                &parts.headers,
                head,
                &strip,
            )
            .await
        }
        None => {
            crate::static_files::serve_hint(
                path,
                &context.sendfile.roots,
                &parts.method,
                &parts.headers,
                head,
                &strip,
            )
            .await
        }
    };

    match served {
        Ok(crate::static_files::Outcome::Served {
            response,
            status,
            bytes,
            ..
        }) => {
            if let Some(recording) = recording {
                recording.complete(status, "", bytes);
            }

            let mut response = response;
            response.extensions_mut().insert(crate::toolbar::EdgeFile);
            response
        }
        Ok(_) => {
            // The file was found and opened, and its first bytes could not
            // be read: to the client it is as good as absent.

            failing.put_recording(recording);
            failing.respond(crate::static_files::missing())
        }
        Err(problem) => {
            failing.put_recording(recording);
            failing.respond(problem)
        }
    }
}

/// The files a worker opened for a path hint (section 4.9), from the FILE
/// frames with the PATH_HINT flag that follow the head: the file, and its
/// precompressed variant when one follows, each checked with fstat to be
/// a regular file.
async fn read_hinted(
    reader: &mut Reader,
    path: &str,
    idle_timeout: Duration,
) -> Result<crate::static_files::Found, String> {
    let mut files: Vec<(String, std::fs::File)> = Vec::new();

    loop {
        let next = tokio::time::timeout(idle_timeout, frame::read(reader))
            .await
            .map_err(|_| "the worker stopped sending".to_owned())?
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "the worker closed the connection".to_owned())?;

        if next.kind != kind::FILE || next.flags & flag::PATH_HINT == 0 || files.len() == 2 {
            return Err(format!("a frame of type {} out of place", next.kind));
        }

        let hint = pb::FileHint::decode(next.payload.clone()).unwrap_or_default();
        let fd = reader
            .get_mut()
            .take_fd()
            .ok_or_else(|| "a file came without its descriptor".to_owned())?;
        files.push((hint.encoding, std::fs::File::from(fd)));

        if next.is_end() {
            break;
        }
    }

    let mut files = files.into_iter();
    let Some((_, file)) = files.next() else {
        return Err("no file came".to_owned());
    };
    let metadata = file.metadata().map_err(|error| error.to_string())?;

    if !metadata.is_file() {
        return Err("the file is not a regular file".to_owned());
    }

    let mut found = crate::static_files::Found {
        length: metadata.len(),
        modified: metadata.modified().ok(),
        file,
        name: std::path::PathBuf::from(path),
        relative: String::new(),
        variant: None,
    };

    if let Some((encoding, file)) = files.next() {
        let encoding = crate::compression::Encoding::parse(&encoding)
            .ok_or_else(|| format!("{encoding:?} is not a content coding"))?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;

        if metadata.is_file() {
            found.variant = Some(crate::static_files::Variant {
                file,
                length: metadata.len(),
                encoding,
            });
        }
    }

    Ok(found)
}

/// Whether a frame carries response body: bytes, or a file range whose
/// descriptor the edge has to let go of when it drains the response.
fn carries_body(next: &frame::Frame, reader: &mut Reader) -> bool {
    if next.kind == kind::FILE {
        drop(reader.get_mut().take_fd());
        return true;
    }

    // A gRPC call's messages, or those of a WebSocket whose client left
    // before it was accepted, are drained as a body is.

    matches!(next.kind, kind::BODY | kind::MESSAGE)
}

/// Read the rest of a response the edge has no use for, so the worker
/// connection goes back to the pool intact (section 4.10).
///
/// `reading` has the part already read of a frame whose reader left off in
/// the middle of it.
pub(crate) async fn drain_response(
    mut reader: Reader,
    mut reading: frame::Reading,
    back: &Arc<Return>,
    idle_timeout: Duration,
) {
    let mut quiet_since = Instant::now();

    loop {
        let left = idle_timeout.saturating_sub(quiet_since.elapsed());
        let next = tokio::time::timeout(left, read_drained(&mut reader, &mut reading)).await;

        // A worker says how far a request has got while its response is
        // stuck, so that is no sign that the response is not idle.

        if matches!(&next, Ok(Ok(Some(next))) if next.kind == kind::PROGRESS) {
            continue;
        }

        quiet_since = Instant::now();

        match next {
            Ok(Ok(Some(next))) if next.kind == kind::CONTINUE => back.continue_request(),

            // A response set aside for another is not waited for longer
            // because a debugger holds its request (section 5.5).
            Ok(Ok(Some(next))) if next.kind == kind::HOLD => {}

            // Nor is anything made of what its request waited for.
            Ok(Ok(Some(next))) if next.kind == kind::TOTALS => {}
            Ok(Ok(Some(next))) if carries_body(&next, &mut reader) && !next.is_end() => {}
            Ok(Ok(Some(next))) if next.kind == kind::BODY || next.kind == kind::END => {
                back.give_reader(Some(reader));
                back.abort_request();
                return;
            }
            _ => {
                back.give_reader(None);
                back.abort_request();
                return;
            }
        }
    }
}

/// Set aside the worker's response, which another response replaces:
/// give the connection back once it has ended, draining what is left of
/// it, then, on HTTP/1, wait for the request body to be read or given up
/// (section 4.6). Says whether the client connection can be kept.
async fn set_aside(
    reader: Reader,
    back: &Arc<Return>,
    response_end: bool,
    limits: &Limits,
    settles: bool,
) -> bool {
    if response_end {
        back.give_reader(Some(reader));
        back.abort_request();
    } else {
        // In a task of its own, which goes on should the client leave.

        let back = Arc::clone(back);
        let idle_timeout = limits.response_idle_timeout;
        let drained = tokio::spawn(async move {
            drain_response(reader, frame::Reading::default(), &back, idle_timeout).await;
        });
        let _ = drained.await;
    }

    !settles || back.request_settled().await
}

/// Read one frame of a response being drained. A BODY frame's payload is
/// skipped through the reader's buffer rather than read whole, since
/// nothing uses it, and the frame comes back with none.
async fn read_drained(
    reader: &mut Reader,
    reading: &mut frame::Reading,
) -> io::Result<Option<frame::Frame>> {
    if reading.is_partial() {
        return reading.frame(reader).await;
    }

    let Some(header) = frame::read_header(reader).await? else {
        return Ok(None);
    };

    if header.kind != kind::BODY {
        return frame::read_payload(reader, header).await.map(Some);
    }

    frame::skip(reader, header.len).await?;

    Ok(Some(frame::Frame {
        kind: header.kind,
        flags: header.flags,
        payload: Bytes::new(),
    }))
}

/// How this request's failures are answered: with the error pages of
/// section 4.12, in the client's preferred format, and a record in the
/// access log.
pub(crate) struct Failing<'a> {
    request_id: &'a str,
    max_body_size: u64,
    /// What the 413 and the 504 say of a cap that lowered the limit
    /// (section 4.6); empty where none did.
    body_cap: String,
    deadline_cap: String,
    negotiation: Negotiation,
    /// What the run was told about the traceback page's seasonal themes.
    occasions: crate::occasions::Setting,
    version: http::Version,
    recording: Mutex<Option<Recording>>,
    /// When the request went to the application, so that a failure
    /// answered after that is logged with the time the application ran.
    pub(crate) dispatched: OnceLock<Instant>,
    /// The custom pages in force (section 4.12).
    errors: &'a errors::Chain,
    /// What a template has of the request.
    asked: errors::Asked<'a>,
    /// Where the decoder of the request's body says why it stopped,
    /// when the edge decodes it (section 4.6).
    decoding: Option<Arc<crate::body::CutNote>>,
}

impl Failing<'_> {
    /// The recording, for the response that is not a failure.
    pub(crate) fn take_recording(&self) -> Option<Recording> {
        self.recording.lock().expect("recording poisoned").take()
    }

    /// The request went to its worker or upstream at `dispatched`.
    pub(crate) fn sent(&self, dispatched: Instant) {
        let _ = self.dispatched.set(dispatched);

        if let Some(recording) = self.recording.lock().expect("recording poisoned").as_mut() {
            recording.sent(dispatched);
        }
    }

    /// An address of the upstream has the request, or does not after all.
    pub(crate) fn taken(&self, taken: bool) {
        if let Some(recording) = self.recording.lock().expect("recording poisoned").as_mut() {
            recording.record.upstream = taken;
        }
    }

    /// Note something of the request in flight on its listing (section
    /// 11.7), while the recording is held here.
    pub(crate) fn note_in_flight(&self, note: impl FnOnce(&crate::access::InFlight)) {
        if let Some(recording) = self.recording.lock().expect("recording poisoned").as_ref() {
            note(&recording.in_flight);
        }
    }

    /// Hand the recording back, for a failure found after all.
    pub(crate) fn put_recording(&self, recording: Option<Recording>) {
        *self.recording.lock().expect("recording poisoned") = recording;
    }

    /// The client's preferred error format.
    pub(crate) fn negotiation(&self) -> &Negotiation {
        &self.negotiation
    }

    pub(crate) fn respond(&self, problem: Problem) -> Response<ResponseBody> {
        let response = errors::respond(
            &problem,
            &errors::Rendering {
                request_id: self.request_id,
                negotiation: &self.negotiation,
                errors: self.errors,
                request: &self.asked,
                occasions: self.occasions,
            },
        );

        if let Some(mut recording) = self.recording.lock().expect("recording poisoned").take() {
            // A failure after the application had the request, its END
            // or the deadline, ran for as long as it took to come.

            if let Some(dispatched) = self.dispatched.get()
                && recording.record.application.is_zero()
            {
                recording.record.application = dispatched.elapsed();
            }

            let bytes = response
                .headers()
                .get(http::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok()?.parse().ok())
                .unwrap_or(0);
            recording.complete(problem.status.as_u16(), problem.reason, bytes);
        }

        response
    }

    /// Respond and close an HTTP/1.1 connection, whose state is suspect.
    pub(crate) fn close(&self, problem: Problem) -> Response<ResponseBody> {
        close_after(self.respond(problem), self.version)
    }

    /// The 504 of a request past its deadline, naming a cap that
    /// lowered it.
    pub(crate) fn past_deadline(&self, what: &str) -> Problem {
        Problem::new(
            StatusCode::GATEWAY_TIMEOUT,
            "deadline",
            format!(
                "The {what} did not respond within the request deadline.{}",
                self.deadline_cap
            ),
        )
    }

    pub(crate) fn too_large(&self) -> Response<ResponseBody> {
        self.close(Problem::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            format!(
                "The request body is larger than max_body_size allows ({} bytes{}).{}",
                self.max_body_size,
                if self.decoding.is_some() {
                    ", of the body as sent and as decoded"
                } else {
                    ""
                },
                self.body_cap
            ),
        ))
    }

    /// The answer for a request whose body broke off on its way to the
    /// worker, when it did: 413 for one sent without a length that
    /// passed max_body_size, 400 for one that could not be read, and 408
    /// for a client that stopped sending.
    fn body_cut(&self, back: &Return) -> Option<Response<ResponseBody>> {
        if let Some(response) = self.undecoded() {
            return Some(response);
        }

        if back.client_too_large.load(Ordering::Relaxed) {
            return Some(self.too_large());
        }

        if back.client_failed.load(Ordering::Relaxed) {
            return Some(self.close(Problem::new(
                StatusCode::BAD_REQUEST,
                "malformed",
                "The request body could not be read.",
            )));
        }

        back.client_stalled
            .load(Ordering::Relaxed)
            .then(|| self.stalled())
    }

    /// The answer for a body the edge was decoding (section 4.6) that
    /// stopped for the decoder's own reason, when it did: 400 for one
    /// that is not what its Content-Encoding says, and 413 for one whose
    /// encoded bytes passed max_body_size.
    fn undecoded(&self) -> Option<Response<ResponseBody>> {
        match self.decoding.as_ref()?.get()? {
            Cut::Undecodable => Some(self.close(Problem::new(
                StatusCode::BAD_REQUEST,
                "encoding_malformed",
                "The request body could not be decoded from its Content-Encoding.",
            ))),
            Cut::TooLarge => Some(self.too_large()),
            _ => None,
        }
    }

    /// The 411 of a body sent without a length to an application that
    /// has not said it reads one to its end (section 4.6).
    pub(crate) fn length_required(&self) -> Response<ResponseBody> {
        self.close(Problem::new(
            StatusCode::LENGTH_REQUIRED,
            "length_required",
            "The request body was sent without a Content-Length, which the application does \
             not take. A requests rule or a route with chunked_body = 'stream' passes such a \
             body to the application as it arrives.",
        ))
    }

    /// The 408 of a client that stopped sending its body.
    pub(crate) fn stalled(&self) -> Response<ResponseBody> {
        self.close(Problem::new(
            StatusCode::REQUEST_TIMEOUT,
            "client_timeout",
            "The request body stopped arriving.",
        ))
    }

    fn worker_crashed(&self, description: &str) -> Response<ResponseBody> {
        self.respond(Problem::new(
            StatusCode::BAD_GATEWAY,
            "worker_crashed",
            description,
        ))
    }

    /// The worker reported a failure instead of a response head.
    fn worker_failed(&self, end: pb::End) -> Response<ResponseBody> {
        let description = if end.error.is_empty() {
            "The worker failed before producing a response.".to_owned()
        } else {
            capitalize(&end.error)
        };

        // Section 7.6: a request the worker's soft timeout interrupted
        // is a 504; any other failure the application raised is a 500.

        let mut problem = match end.reason.as_str() {
            "app_error" => {
                Problem::new(StatusCode::INTERNAL_SERVER_ERROR, "app_error", description)
            }
            "soft_timeout" => {
                Problem::new(StatusCode::GATEWAY_TIMEOUT, "soft_timeout", description)
            }
            "hard_timeout" => {
                Problem::new(StatusCode::GATEWAY_TIMEOUT, "hard_timeout", description)
            }
            "worker_stalled" => {
                Problem::new(StatusCode::BAD_GATEWAY, "worker_stalled", description)
            }
            "mount_not_loaded" => Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "mount_not_loaded",
                description,
            ),
            // The name a runtime library of an earlier version has for it
            // is the first.
            "queue_full" | "queue_timeout" => Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "queue_timeout",
                description,
            ),
            _ => Problem::new(StatusCode::BAD_GATEWAY, "worker_crashed", description),
        };

        if !end.detail.is_empty() {
            problem.detail = Some(end.detail);
        }

        self.respond(problem)
    }
}

/// The problem the override makes of an application's response head
/// (section 4.12), if the status is listed, the condition holds and the
/// application did not opt out with X-Muru-Error-Override: off. The
/// response's Retry-After, WWW-Authenticate and Allow are kept.
pub(crate) fn override_from(
    head: &pb::ResponseHead,
    response_end: bool,
    negotiation: &Negotiation,
    errors: &errors::Chain,
) -> Option<Problem> {
    let status = u16::try_from(head.status).ok()?;
    let when = errors.override_for(status)?;
    let header = |wanted: &str| {
        head.headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(wanted.as_bytes()))
            .map(|header| header.value.clone())
    };

    if header("x-muru-error-override").is_some_and(|value| value.eq_ignore_ascii_case(b"off")) {
        return None;
    }

    let applies = match when {
        errors::When::All => true,
        errors::When::EmptyBody => {
            response_end || header("content-length").is_some_and(|value| value.as_ref() == b"0")
        }
        errors::When::NotJson => !header("content-type").is_some_and(|value| {
            let value = value.to_ascii_lowercase();
            value.starts_with(b"application/json") || value.starts_with(b"application/problem+json")
        }),
        errors::When::HtmlOnly => negotiation.format == errors::Format::Html,
    };

    if !applies {
        return None;
    }

    let status = StatusCode::from_u16(status).ok()?;
    let mut problem = Problem::new(
        status,
        errors::OVERRIDE_REASON,
        format!(
            "The application answered {} {}.",
            status.as_u16(),
            status.canonical_reason().unwrap_or("Error")
        ),
    );

    for name in ["retry-after", "www-authenticate", "allow"] {
        if let Some(value) = header(name)
            && let Ok(value) = http::HeaderValue::from_bytes(&value)
        {
            problem
                .headers
                .push((http::HeaderName::from_static(name), value));
        }
    }

    Some(problem)
}

/// Start a sentence with a capital letter and end it with a full stop.
fn capitalize(sentence: &str) -> String {
    let mut out: String = sentence
        .chars()
        .take(1)
        .flat_map(char::to_uppercase)
        .collect();
    out.extend(sentence.chars().skip(1));

    if !out.ends_with('.') {
        out.push('.');
    }

    out
}

/// Why a request body could not be read whole.
pub(crate) enum BodyError {
    /// It is larger than max_body_size.
    TooLarge,
    /// Nothing arrived for the body idle timeout.
    Stalled,
    /// The client's connection failed.
    Read,
}

/// The request deadline after a HOLD frame that arrived at `now`
/// (section 5.5): a request held at a breakpoint notes when in `held`,
/// and one let go has the time it was held added to its deadline, so the
/// clock runs only while the application does. A second frame that says
/// what the first said changes nothing.
fn held_deadline(
    deadline: Instant,
    held: &mut Option<Instant>,
    now_held: bool,
    now: Instant,
) -> Instant {
    if now_held {
        held.get_or_insert(now);
        return deadline;
    }

    match held.take() {
        Some(since) => deadline + now.saturating_duration_since(since),
        None => deadline,
    }
}

/// A deadline as Unix milliseconds, for the request head.
pub(crate) fn unix_deadline(deadline: Instant) -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
        .saturating_add(
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64,
        )
}

/// Replace the head's Content-Length with the body the application gets.
fn set_content_length(head: &mut pb::RequestHead, length: u64) {
    head.headers
        .retain(|header| header.name.as_ref() != b"content-length");
    head.headers.push(pb::Header {
        name: Bytes::from_static(b"content-length"),
        value: Bytes::from(length.to_string()),
    });
}

/// Read a request body in full, up to the size limit, giving up on a
/// client that sends nothing for `idle_timeout` (section 4.6, issue
/// 1230): a body held whole is otherwise a way to hold a connection and
/// its memory for as long as the client likes.
pub(crate) async fn read_body(
    body: &mut crate::body::RequestBody,
    max_body_size: u64,
    idle_timeout: Duration,
) -> Result<Bytes, BodyError> {
    let mut data = BytesMut::new();

    loop {
        let Ok(next) = tokio::time::timeout(idle_timeout, body.frame()).await else {
            return Err(BodyError::Stalled);
        };
        let Some(next) = next else { break };
        let next = next.map_err(|_| BodyError::Read)?;

        if let Ok(chunk) = next.into_data() {
            if (data.len() + chunk.len()) as u64 > max_body_size {
                return Err(BodyError::TooLarge);
            }

            data.extend_from_slice(&chunk);
        }
    }

    Ok(data.freeze())
}

/// A BODY frame larger than this is passed on to the client in pieces of
/// at most this size as they arrive, so writing to the client overlaps
/// reading from the worker (section 5.4).
const BODY_PIECE: usize = 64 * 1024;

/// The response body in flight: the read half until the body ends.
struct BodyState {
    reader: Option<Reader>,
    /// The frame being read, which a body dropped part way leaves off in
    /// the middle of.
    reading: frame::Reading,
    /// How much of the body hyper asks for before it drops it with the
    /// response sent: the declared length, or none of it for a response
    /// that has no body, or one the edge itself asked for.
    wanted: Option<u64>,
    back: Arc<Return>,
    recording: Option<Recording>,
    bytes: u64,
    idle_timeout: Duration,
    /// A debugger holds the request at a breakpoint (section 5.5): the
    /// wait for its next frame is not timed until it is let go.
    held: bool,
    /// A file range a FILE frame handed over, being read (section 5.7).
    file: Option<FileRange>,
    /// A large BODY frame being passed on in pieces.
    piece: Option<Piece>,
    /// The last chunk waits for the request body to settle, as on HTTP/1.
    settles: bool,
    /// When the piece of the body last handed to hyper was handed over,
    /// until hyper asks for the next (section 11.1).
    handed: Option<Instant>,
    /// How long hyper took, in all, to ask for the next piece after it
    /// was handed one: the time the client held the response back. None
    /// until it has asked after a piece.
    blocked: Option<Duration>,
}

/// What is left of a large BODY frame being passed on in pieces.
#[derive(Clone, Copy)]
struct Piece {
    remaining: usize,
    /// The frame ends the body.
    last: bool,
}

/// What the edge reads next of a response body.
enum Next {
    /// A frame read whole.
    Frame(frame::Frame),
    /// The start of a BODY frame too large to hold before passing it on.
    Piece(Piece),
}

/// Read the next frame of a response body, or only the header of a BODY
/// frame larger than `BODY_PIECE`.
async fn next_frame(reader: &mut Reader, reading: &mut frame::Reading) -> io::Result<Option<Next>> {
    let Some(header) = reading.header(reader).await? else {
        return Ok(None);
    };

    if header.kind == kind::BODY && header.len > BODY_PIECE {
        reading.leave_payload();
        return Ok(Some(Next::Piece(Piece {
            remaining: header.len,
            last: header.is_end(),
        })));
    }

    Ok(reading.frame(reader).await?.map(Next::Frame))
}

/// The range of a file the edge is sending for a FILE frame.
struct FileRange {
    /// The file, away on the blocking pool while a chunk is read.
    file: Option<std::fs::File>,
    /// Where the range starts, until its first chunk is read.
    offset: u64,
    remaining: u64,
    /// The frame ended the body: nothing follows the range.
    last: bool,
}

impl BodyState {
    /// Another `len` bytes of the body are on their way to the client.
    fn count(&mut self, len: usize) {
        self.bytes += len as u64;

        if let Some(recording) = &self.recording {
            recording.in_flight.sent(self.bytes);
        }
    }

    fn finish(&mut self, intact: bool) {
        let reader = self.reader.take();
        self.back.give_reader(if intact { reader } else { None });
        self.back.abort_request();
        self.record();
    }

    /// Finish the body intact, then hold its last chunk until the request
    /// body has been read or given up (section 4.6), so hyper sees the
    /// request end before the response does. One left unread is dropped
    /// by then, and hyper closes the connection after the response.
    async fn end(&mut self) {
        self.finish(true);

        if self.settles {
            self.back.request_settled().await;
        }
    }

    fn record(&mut self) {
        if let Some(mut recording) = self.recording.take() {
            let status = recording.record.status;
            recording.record.client_times.send_blocked = self.blocked;
            recording.complete(status, "", self.bytes);
        }
    }
}

impl Drop for BodyState {
    /// hyper drops a body once the declared length is written, which can be
    /// before the END frame has been read, and when the client goes away.
    /// The worker is told of the latter, so that an endless response ends
    /// (section 5.5, issue 1512). Drain to the end in the background so the
    /// connection can go back to the pool, within the idle timeout, so a
    /// worker that never ends the response costs the connection rather than
    /// a slot for good.
    fn drop(&mut self) {
        // A client that left, or was given up on, with a piece in hand
        // held the response back until now.

        if self.reader.is_some()
            && self.wanted.is_none_or(|wanted| self.bytes < wanted)
            && let Some(handed) = self.handed.take()
        {
            self.blocked = Some(self.blocked.unwrap_or_default() + handed.elapsed());
        }

        self.record();

        let Some(mut reader) = self.reader.take() else {
            return;
        };

        // Section 5.7: a FILE frame that ended the body was the worker's
        // last word, so a range left unsent leaves nothing to drain.

        if self.file.as_ref().is_some_and(|range| range.last) {
            self.back.give_reader(Some(reader));
            self.back.abort_request();
            return;
        }

        if self.wanted.is_none_or(|wanted| self.bytes < wanted) {
            self.back.abandon();
        }

        // A large BODY frame passed on in part has the rest of it to read
        // before the frames that follow.

        let piece = self.piece.take();
        let reading = std::mem::take(&mut self.reading);
        let back = Arc::clone(&self.back);
        let idle_timeout = self.idle_timeout;

        tokio::spawn(async move {
            if let Some(piece) = piece {
                let skipped =
                    tokio::time::timeout(idle_timeout, frame::skip(&mut reader, piece.remaining))
                        .await;

                if !matches!(skipped, Ok(Ok(()))) {
                    back.give_reader(None);
                    back.abort_request();
                    return;
                }

                if piece.last {
                    back.give_reader(Some(reader));
                    back.abort_request();
                    return;
                }
            }

            drain_response(reader, reading, &back, idle_timeout).await;
        });
    }
}

/// The next piece of a response body for hyper, which asks for one once
/// it has room for it: the time from handing it a piece to its asking
/// for the next is time the client kept the edge from sending (section
/// 11.1). hyper may drop a body after its last piece without asking
/// again, so the wait to send the last piece is not always seen.
async fn next_chunk(mut state: BodyState) -> Option<(Result<Frame<Bytes>, BoxError>, BodyState)> {
    if let Some(handed) = state.handed.take() {
        state.blocked = Some(state.blocked.unwrap_or_default() + handed.elapsed());
    }

    let (next, mut state) = read_chunk(state).await?;
    state.handed = Some(Instant::now());
    Some((next, state))
}

async fn read_chunk(mut state: BodyState) -> Option<(Result<Frame<Bytes>, BoxError>, BodyState)> {
    let mut quiet_since: Option<Instant> = None;

    loop {
        if let Some(range) = state.file.as_mut() {
            // The range's end is noticed with its last chunk, not on the
            // poll after it: hyper drops a body once the declared length
            // is written, and the connection must be back by then.

            match read_range(range).await {
                Ok(Some(chunk)) => {
                    let ended = (range.remaining == 0).then_some(range.last);
                    state.count(chunk.len());

                    if let Some(last) = ended {
                        state.file = None;

                        if last {
                            state.end().await;
                        }
                    }

                    return Some((Ok(Frame::data(chunk)), state));
                }
                Ok(None) => {
                    let last = range.last;
                    state.file = None;

                    if last {
                        state.end().await;
                        return None;
                    }

                    continue;
                }
                Err(error) => {
                    state.file = None;
                    state.finish(false);
                    return Some((Err(error), state));
                }
            }
        }

        if let Some(piece) = state.piece {
            let reader = state.reader.as_mut()?;
            let most = piece.remaining.min(BODY_PIECE);
            let read = tokio::time::timeout(state.idle_timeout, frame::read_piece(reader, most));

            let chunk = match read.await {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(error)) => {
                    state.piece = None;
                    state.finish(false);
                    return Some((Err(BoxError::from(error)), state));
                }
                Err(_) => {
                    state.piece = None;
                    state.finish(false);
                    return Some((
                        Err(BoxError::from("the worker stopped sending the response")),
                        state,
                    ));
                }
            };

            // As with a file range, the frame's end is noticed with its
            // last piece.

            let remaining = piece.remaining - chunk.len();
            state.count(chunk.len());
            state.piece = (remaining > 0).then_some(Piece { remaining, ..piece });

            if remaining == 0 && piece.last {
                state.end().await;
            }

            return Some((Ok(Frame::data(chunk)), state));
        }

        // Section 5.5 (issue 1283): a response whose request a debugger
        // holds at a breakpoint is not idle, so the wait for its next
        // frame is timed only while nothing holds it. A PROGRESS frame
        // is no sign that the response goes on, since one comes every
        // second while the application is stuck in it (issue 1451), so
        // the wait goes on over it.

        let idle_timeout = state.idle_timeout;
        let held = state.held;
        let reader = state.reader.as_mut()?;

        let read = if held {
            Ok(next_frame(reader, &mut state.reading).await)
        } else {
            let since = *quiet_since.get_or_insert_with(Instant::now);
            let left = idle_timeout.saturating_sub(since.elapsed());
            tokio::time::timeout(left, next_frame(reader, &mut state.reading)).await
        };

        let next = match read {
            Ok(Ok(Some(Next::Piece(piece)))) => {
                state.piece = Some(piece);
                continue;
            }
            Ok(Ok(Some(Next::Frame(next)))) => Ok(Some(next)),
            Ok(Ok(None)) => Ok(None),
            Ok(Err(error)) => Err(error),
            Err(_) => {
                state.finish(false);
                return Some((
                    Err(BoxError::from("the worker stopped sending the response")),
                    state,
                ));
            }
        };

        if let Ok(Some(next)) = &next
            && next.kind == kind::PROGRESS
        {
            if let Some(recording) = &mut state.recording {
                let said = pb::Progress::decode(next.payload.clone()).unwrap_or_default();
                recording.progressed(&said);
            }

            continue;
        }

        quiet_since = None;

        return match next {
            Ok(Some(next)) if next.kind == kind::CONTINUE => {
                state.back.continue_request();
                continue;
            }
            Ok(Some(next)) if next.kind == kind::HOLD => {
                state.held = pb::Hold::decode(next.payload).unwrap_or_default().held;
                continue;
            }

            // Section 5.3: what the request waited for, sent ahead of
            // the frame whose END flag ends the response.
            Ok(Some(next)) if next.kind == kind::TOTALS => {
                if let Some(recording) = state.recording.as_mut() {
                    let totals = pb::End::decode(next.payload).unwrap_or_default();
                    recording.record.take_totals(&totals);
                }

                continue;
            }

            Ok(Some(next)) if next.kind == kind::BODY => {
                state.count(next.payload.len());

                if next.is_end() {
                    state.end().await;
                }

                Some((Ok(Frame::data(next.payload)), state))
            }
            Ok(Some(next)) if next.kind == kind::FILE => {
                // Section 5.7: the descriptor arrived with the frame; the
                // range is read from it on the blocking pool.

                let last = next.is_end();
                let hint = pb::FileHint::decode(next.payload).unwrap_or_default();
                let Some(fd) = reader.get_mut().take_fd() else {
                    state.finish(false);
                    return Some((
                        Err(BoxError::from(
                            "the worker sent a file hint without a descriptor",
                        )),
                        state,
                    ));
                };

                if let Some(recording) = &state.recording {
                    recording.in_flight.sent_by_edge();
                }

                state.file = Some(FileRange {
                    file: Some(std::fs::File::from(fd)),
                    offset: hint.offset,
                    remaining: hint.length,
                    last,
                });
                continue;
            }
            Ok(Some(next)) if next.kind == kind::END => {
                let end = pb::End::decode(next.payload).unwrap_or_default();

                if let Some(recording) = state.recording.as_mut() {
                    recording.record.take_totals(&end);
                }

                state.end().await;

                if end.error.is_empty() {
                    None
                } else {
                    Some((Err(BoxError::from(end.error)), state))
                }
            }
            Ok(Some(next)) => {
                state.finish(false);
                let error = format!("unexpected frame type {} in a response body", next.kind);
                Some((Err(BoxError::from(error)), state))
            }
            Ok(None) => {
                state.finish(false);
                Some((
                    Err(BoxError::from("the worker closed the connection")),
                    state,
                ))
            }
            Err(error) => {
                state.finish(false);
                Some((Err(BoxError::from(error)), state))
            }
        };
    }
}

/// The next chunk of a file range, or none once it is all sent: read as
/// a static file is, a chunk to a call on the blocking pool, with the
/// seek to the range's start in the first. A file shorter than the hint
/// said is an error, since the client was promised the length.
async fn read_range(range: &mut FileRange) -> Result<Option<Bytes>, BoxError> {
    if range.remaining == 0 {
        return Ok(None);
    }

    let Some(mut file) = range.file.take() else {
        return Err(BoxError::from("the hinted file was lost while being read"));
    };
    let offset = std::mem::take(&mut range.offset);
    let remaining = range.remaining;
    let (file, chunk) = tokio::task::spawn_blocking(move || {
        if offset > 0 {
            file.seek(std::io::SeekFrom::Start(offset))?;
        }

        let chunk = crate::static_files::read_chunk(&mut file, remaining)?;
        Ok::<_, std::io::Error>((file, chunk))
    })
    .await
    .map_err(std::io::Error::other)??;
    range.file = Some(file);

    if chunk.is_empty() {
        return Err(BoxError::from(format!(
            "the file ended {} bytes before the hinted range did",
            range.remaining
        )));
    }

    range.remaining -= chunk.len() as u64;
    Ok(Some(chunk))
}

/// What a body pump has written of a request body to a worker, kept
/// until the response head arrives, so that a request the worker answers
/// STOPPING can be sent again with it (section 4.8, issue 993). `R` is
/// what the pump has still to read: the client's body, and for a gRPC
/// call its decoder too.
pub(crate) struct Replay<R> {
    state: Mutex<ReplayState<R>>,
    /// Asks the pump to stop and leave what it has not read.
    recall: Notify,
    /// Whether the pump has stopped.
    stopped: watch::Sender<bool>,
}

struct ReplayState<R> {
    /// The payloads written, in order.
    sent: Vec<Bytes>,
    size: usize,
    /// Whether all that was written is kept: not once it passed the
    /// limit, the response head arrived or the pump gave the body up.
    whole: bool,
    /// What the pump left unread when it stopped, none when it read the
    /// body to its end.
    rest: Option<R>,
}

impl<R> Replay<R> {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ReplayState {
                sent: Vec::new(),
                size: 0,
                whole: true,
                rest: None,
            }),
            recall: Notify::new(),
            stopped: watch::Sender::new(false),
        })
    }

    /// Keep a payload about to be written; past the limit nothing is
    /// kept any more.
    pub(crate) fn wrote(&self, data: &Bytes) {
        let mut state = self.state.lock().expect("replay poisoned");

        if !state.whole {
            return;
        }

        state.size += data.len();

        if state.size > REPLAY_LIMIT {
            state.whole = false;
            state.sent = Vec::new();
            return;
        }

        state.sent.push(data.clone());
    }

    /// The response head arrived, so the request is never sent again.
    pub(crate) fn release(&self) {
        let mut state = self.state.lock().expect("replay poisoned");
        state.whole = false;
        state.sent = Vec::new();
        state.rest = None;
    }

    /// The pump has stopped. `rest` is what it left unread, none when it
    /// read the body to its end; `intact` is false when it gave the body
    /// up, which cannot then be sent again.
    pub(crate) fn stop(&self, rest: Option<R>, intact: bool) {
        let mut state = self.state.lock().expect("replay poisoned");

        if intact && state.whole {
            state.rest = rest;
        } else {
            state.whole = false;
            state.sent = Vec::new();
        }

        drop(state);
        self.stopped.send_replace(true);
    }

    /// Wait until the pump is asked to stop.
    pub(crate) async fn recalled(&self) {
        self.recall.notified().await;
    }

    /// Stop the pump and take what it wrote and what it left unread, when
    /// all that it wrote is still kept.
    pub(crate) async fn take(&self) -> Option<(Vec<Bytes>, Option<R>)> {
        if !self.state.lock().expect("replay poisoned").whole {
            return None;
        }

        self.recall.notify_one();
        let mut stopped = self.stopped.subscribe();
        let waited = tokio::time::timeout(RECALL_WAIT, stopped.wait_for(|stopped| *stopped)).await;

        if !matches!(waited, Ok(Ok(_))) {
            return None;
        }

        let mut state = self.state.lock().expect("replay poisoned");

        if !state.whole {
            return None;
        }

        state.whole = false;
        Some((std::mem::take(&mut state.sent), state.rest.take()))
    }
}

/// Send the request body as BODY frames, then END: first `replayed`,
/// what was written of it to a worker that did not start the request,
/// then what `body` still has, none when the client has sent it all. If
/// the response ends first, or the client goes away, send ABORT instead
/// and discard what remains of the body. What is written is kept in
/// `replay`, which can stop the pump to send the request again. `limit`
/// is max_body_size for a body sent without a length, which is counted
/// here because nothing declared it (section 4.6).
#[allow(clippy::too_many_arguments)] // one call site; each argument is a distinct part of the request
async fn pump_body(
    replayed: Vec<Bytes>,
    body: Option<crate::body::RequestBody>,
    mut writer: Writer,
    back: Arc<Return>,
    replay: Arc<Replay<crate::body::RequestBody>>,
    expect: bool,
    idle_timeout: Duration,
    limit: Option<u64>,
) {
    let mut passed: u64 = replayed.iter().map(|data| data.len() as u64).sum();

    if expect {
        // hyper sends 100 Continue when the body is first polled, so hold
        // off until the worker says the application is reading. If the
        // response ends first the client is never told to send the body,
        // and there is nothing to discard.

        tokio::select! {
            _ = back.proceed.notified() => {}
            _ = replay.recalled() => {
                back.give_writer(None);
                back.body_settled(false);
                replay_stopped(&replay, replayed, body);
                return;
            }
            _ = back.abort.notified() => {
                replay.stop(None, false);

                match body {
                    Some(body) => abort(body, writer, back, false).await,
                    None => abort_written(writer, &back, true).await,
                }

                return;
            }
        }
    }

    // What an earlier worker was sent goes first, and is kept again.

    for data in replayed {
        replay.wrote(&data);

        if frame::write(&mut writer, kind::BODY, 0, data)
            .await
            .is_err()
        {
            back.give_writer(None);
            back.body_settled(false);
            replay.stop(body, true);
            return;
        }
    }

    let Some(mut body) = body else {
        replay.stop(None, true);
        back.body_settled(true);
        end_body(writer, &back).await;
        return;
    };

    loop {
        let next = tokio::select! {
            next = tokio::time::timeout(idle_timeout, body.frame()) => match next {
                Ok(next) => next,
                Err(_) => {
                    // Section 4.6: a client that stops mid-body is treated
                    // as gone; the response path answers with 408 if the
                    // worker has not responded yet.

                    back.client_stalled.store(true, Ordering::Relaxed);
                    replay.stop(None, false);
                    abort(body, writer, back, false).await;
                    return;
                }
            },
            _ = replay.recalled() => {
                back.give_writer(None);
                back.body_settled(false);
                replay.stop(Some(body), true);
                return;
            }
            _ = back.abort.notified() => {
                replay.stop(None, false);
                abort(body, writer, back, true).await;
                return;
            }
        };

        match next {
            Some(Ok(next)) => {
                let Ok(data) = next.into_data() else {
                    continue;
                };

                if data.is_empty() {
                    continue;
                }

                // Section 4.6: a body without a declared length is
                // counted as it arrives. One over the limit is treated
                // as a client that stopped: the worker learns by ABORT,
                // and the response path answers 413 if the worker has
                // not responded yet.

                passed += data.len() as u64;

                if limit.is_some_and(|limit| passed > limit) {
                    back.client_too_large.store(true, Ordering::Relaxed);
                    replay.stop(None, false);
                    abort(body, writer, back, false).await;
                    return;
                }

                // Kept before it is written: a worker that answers
                // STOPPING started nothing, whatever it read.

                replay.wrote(&data);

                if frame::write(&mut writer, kind::BODY, 0, data)
                    .await
                    .is_err()
                {
                    back.give_writer(None);
                    back.body_settled(false);
                    replay.stop(Some(body), true);
                    return;
                }
            }
            Some(Err(_)) => {
                // The client went away mid-body, or sent a body that
                // cannot be read. The worker learns by ABORT and the
                // connection stays in the pool; a client still there is
                // answered 400 if the worker has not responded yet
                // (issue 1234).

                back.client_failed.store(true, Ordering::Relaxed);
                replay.stop(None, false);
                abort(body, writer, back, true).await;
                return;
            }
            None => break,
        }
    }

    // The client has sent the whole body, whatever becomes of the link.

    replay.stop(None, true);
    back.body_settled(true);
    end_body(writer, &back).await;
}

/// A pump recalled before it wrote anything leaves all it was given.
fn replay_stopped(
    replay: &Replay<crate::body::RequestBody>,
    replayed: Vec<Bytes>,
    body: Option<crate::body::RequestBody>,
) {
    for data in &replayed {
        replay.wrote(data);
    }

    replay.stop(body, true);
}

/// End the request direction with END and return the writer.
async fn end_body(mut writer: Writer, back: &Arc<Return>) {
    let end = pb::End::default().encode_to_vec();

    if frame::write(&mut writer, kind::END, 0, end.into())
        .await
        .is_err()
    {
        back.give_writer(None);
        return;
    }

    back.give_writer(Some(writer));
}

/// End the request direction with ABORT and return the writer, for a
/// body the client has already sent in full.
async fn abort_written(mut writer: Writer, back: &Arc<Return>, read: bool) {
    let payload = pb::Abort::default().encode_to_vec();

    match frame::write(&mut writer, kind::ABORT, 0, payload.into()).await {
        Ok(()) => back.give_aborted(Some(writer)),
        Err(_) => back.give_aborted(None),
    }

    back.body_settled(read);
}

/// End the request direction with ABORT and return the writer. When the
/// client may be sending the body, discard what it still sends within the
/// limits, so that its connection can be kept alive when the body was
/// small. A client still waiting for 100 Continue has sent nothing; its
/// body is left unread and hyper closes the connection after the
/// response, since the body may yet follow.
async fn abort(
    body: crate::body::RequestBody,
    mut writer: Writer,
    back: Arc<Return>,
    discard_rest: bool,
) {
    let payload = pb::Abort::default().encode_to_vec();

    match frame::write(&mut writer, kind::ABORT, 0, payload.into()).await {
        Ok(()) => back.give_aborted(Some(writer)),
        Err(_) => back.give_aborted(None),
    }

    // hyper closes the client connection after the response if the body is
    // left unread, so read a bounded amount first. Dropping the body past
    // the limit lets hyper close it, and a remainder declared longer than
    // the limit is given up without reading any of it.

    let within = hyper::body::Body::size_hint(&body).lower() <= DISCARD_LIMIT as u64;

    let read = if discard_rest && within {
        matches!(
            tokio::time::timeout(DISCARD_DELAY, discard(body)).await,
            Ok(true)
        )
    } else {
        drop(body);
        false
    };

    back.body_settled(read);
}

/// Read and drop the rest of a request body, saying whether it ended
/// within the limit.
async fn discard(mut body: crate::body::RequestBody) -> bool {
    let mut seen = 0;

    loop {
        match body.frame().await {
            None => return true,
            Some(Err(_)) => return false,
            Some(Ok(next)) => {
                if let Ok(data) = next.into_data() {
                    seen += data.len();

                    if seen > DISCARD_LIMIT {
                        return false;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use muru_proto::frame::{self, kind};
    use muru_proto::socket;
    use muru_proto::worker::v1 as pb;
    use prost::Message;
    use tokio::io::BufReader;
    use tokio::net::{UnixListener, UnixStream};

    use super::{
        Awaited, Conn, Held, IDLE_KEPT, IDLE_SWEEP_EVERY, IdlePool, Kept, LinkPool, LoopLoad,
        REPLAY_LIMIT, Replay, Return, Side, Slot, Unserved, busier, connect_within,
        is_event_stream, redirect_from,
    };
    use crate::routing::RedirectFlags;

    /// A worker that answers HELLO on every connection and counts them.
    fn fake_worker(path: &Path) -> Arc<AtomicUsize> {
        fake_worker_saying(
            path,
            pb::Hello {
                protocol_version: pb::PROTOCOL_VERSION.to_owned(),
                slots: 2,
                ..Default::default()
            },
        )
    }

    /// A worker that answers every connection with `hello`, and counts
    /// the connections.
    fn fake_worker_saying(path: &Path, hello: pb::Hello) -> Arc<AtomicUsize> {
        let listener = UnixListener::bind(path).unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&accepted);

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let (reader, mut writer) = socket::split(stream).unwrap();
                let mut reader = BufReader::new(reader);
                let reply = hello.clone();

                tokio::spawn(async move {
                    let Ok(Some(_)) = frame::read(&mut reader).await else {
                        return;
                    };

                    let _ = frame::write(&mut writer, kind::HELLO, 0, reply.encode_to_vec().into())
                        .await;

                    // The connection stays open until the edge drops it.

                    let _ = frame::read(&mut reader).await;
                });
            }
        });

        accepted
    }

    /// A pool of one worker that said `hello`.
    async fn pool_of(dir: &Path, hello: pb::Hello) -> LinkPool {
        let path = dir.join("worker-0.sock");
        fake_worker_saying(&path, hello);
        LinkPool::connect(std::slice::from_ref(&path), &Kept::default())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_request_given_up_keeps_its_slot_until_the_worker_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let hello = pb::Hello {
            protocol_version: pb::PROTOCOL_VERSION.to_owned(),
            slots: 1,
            ..Default::default()
        };
        let pool = Arc::new(pool_of(dir.path(), hello).await);
        let busy = || pool.workers()[0].in_flight;

        // The client leaves with the request sent, or while the task that
        // sends its body is about to end it with END.

        for body_ending in [false, true] {
            let mut opening = false;
            let lease = pool
                .acquire_avoiding("default", None, false, Duration::from_secs(5), &mut opening)
                .await
                .unwrap();
            let (near, far) = UnixStream::pair().unwrap();
            let (reader, writer) = socket::split(near).unwrap();
            let (far_reader, mut far_writer) = socket::split(far).unwrap();
            let mut far_reader = BufReader::new(far_reader);
            let back = Return::new(Arc::clone(&pool), lease.worker, None, lease.permit);
            let mut writer = Some(writer);

            if !body_ending {
                back.give_writer(writer.take());
            }

            drop(Awaited::new(
                super::LinkReader::new(reader),
                Arc::clone(&back),
                "default".to_owned(),
                Duration::from_secs(5),
            ));

            if let Some(writer) = writer.take() {
                back.give_writer(Some(writer));
            }

            let told = frame::read(&mut far_reader).await.unwrap().unwrap();
            assert_eq!(told.kind, kind::ABORT);
            assert_eq!(busy(), 1);

            frame::write(&mut far_writer, kind::END, 0, Bytes::new())
                .await
                .unwrap();
            let until = Instant::now() + Duration::from_secs(5);

            while busy() > 0 {
                assert!(Instant::now() < until, "the slot was never given back");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }

    /// A named mount without slots of its own, on one side.
    fn mount(name: &str, on_loop: bool) -> pb::MountPool {
        pb::MountPool {
            mount: name.to_owned(),
            on_loop,
            ..Default::default()
        }
    }

    /// Whether a request to the mount is given a slot at once.
    async fn waits(pool: &LinkPool, mount: &str) -> bool {
        tokio::time::timeout(std::time::Duration::from_millis(50), pool.acquire(mount))
            .await
            .is_err()
    }

    #[tokio::test]
    async fn an_asgi_mount_beside_a_wsgi_application_is_held_against_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let pool = pool_of(
            dir.path(),
            pb::Hello {
                protocol_version: pb::PROTOCOL_VERSION.to_owned(),
                worker_type: "wsgi".to_owned(),
                slots: 2,
                async_slots: 5,
                mount_pools: vec![mount("live", true), mount("reports", false)],
                ..Default::default()
            },
        )
        .await;

        // More requests to the ASGI mount than the worker has threads
        // are all dispatched, and none of them holds a thread.

        let mut held = Vec::new();

        for _ in 0..3 {
            let lease = pool.acquire("live").await.unwrap();
            assert!(lease.on_loop);
            held.push(lease);
        }

        let status = &pool.workers()[0];
        assert_eq!((status.threads, status.threads_busy), (2, 0));
        assert_eq!((status.loop_slots, status.loop_busy), (5, 3));

        // The WSGI application and the WSGI mount share the threads, and
        // a full thread pool does not hold the ASGI mount back.

        let first = pool.acquire("").await.unwrap();
        assert!(!first.on_loop);
        held.push(first);
        held.push(pool.acquire("reports").await.unwrap());
        assert!(waits(&pool, "").await);
        assert!(waits(&pool, "reports").await);
        held.push(pool.acquire("live").await.unwrap());

        let status = &pool.workers()[0];
        assert_eq!(status.threads_busy, 2);
        assert_eq!(status.loop_busy, 4);
        assert_eq!((status.slots, status.in_flight), (7, 6));
    }

    #[tokio::test]
    async fn a_wsgi_mount_beside_an_asgi_application_is_held_against_the_threads() {
        let dir = tempfile::tempdir().unwrap();
        let pool = pool_of(
            dir.path(),
            pb::Hello {
                protocol_version: pb::PROTOCOL_VERSION.to_owned(),
                worker_type: "asgi".to_owned(),
                slots: 1,
                async_slots: 5,
                mount_pools: vec![mount("legacy", false)],
                ..Default::default()
            },
        )
        .await;

        // The mount's requests queue at the edge once its threads are
        // busy, however much room the loop has.

        let legacy = pool.acquire("legacy").await.unwrap();
        assert!(!legacy.on_loop);
        assert!(waits(&pool, "legacy").await);

        let default = pool.acquire("").await.unwrap();
        assert!(default.on_loop);

        let status = &pool.workers()[0];
        assert_eq!((status.threads, status.threads_busy), (1, 1));
        assert_eq!((status.loop_slots, status.loop_busy), (5, 1));
    }

    #[tokio::test]
    async fn a_mount_that_borrows_takes_a_thread_whatever_the_default_mount_is() {
        let dir = tempfile::tempdir().unwrap();
        let pool = pool_of(
            dir.path(),
            pb::Hello {
                protocol_version: pb::PROTOCOL_VERSION.to_owned(),
                worker_type: "asgi".to_owned(),
                slots: 1,
                async_slots: 5,
                mount_pools: vec![pb::MountPool {
                    reserved: 1,
                    max: 2,
                    ..mount("reports", false)
                }],
                ..Default::default()
            },
        )
        .await;

        let own = pool.acquire("reports").await.unwrap();
        assert!(!own.borrowed);
        let borrowed = pool.acquire("reports").await.unwrap();
        assert!(borrowed.borrowed);
        assert!(waits(&pool, "reports").await);

        let status = &pool.workers()[0];
        assert_eq!((status.threads, status.threads_busy), (2, 2));
        assert_eq!(status.loop_busy, 0);
    }

    #[tokio::test]
    async fn a_mount_the_worker_did_not_name_is_held_against_the_default_side() {
        let dir = tempfile::tempdir().unwrap();
        let pool = pool_of(
            dir.path(),
            pb::Hello {
                protocol_version: pb::PROTOCOL_VERSION.to_owned(),
                worker_type: "wsgi".to_owned(),
                slots: 1,
                async_slots: 5,
                ..Default::default()
            },
        )
        .await;

        let lease = pool.acquire("live").await.unwrap();
        assert!(!lease.on_loop);
        assert!(waits(&pool, "live").await);
    }

    #[tokio::test]
    async fn an_asgi_worker_that_runs_nothing_on_threads_has_only_its_loop() {
        let dir = tempfile::tempdir().unwrap();
        let pool = pool_of(
            dir.path(),
            pb::Hello {
                protocol_version: pb::PROTOCOL_VERSION.to_owned(),
                worker_type: "asgi".to_owned(),
                async_slots: 3,
                ..Default::default()
            },
        )
        .await;

        let status = &pool.workers()[0];
        assert_eq!((status.threads, status.loop_slots), (0, 3));
        assert_eq!(
            status.sides().collect::<Vec<_>>(),
            vec![(super::SIDE_LOOP, 3, 0)]
        );
    }

    #[test]
    fn a_held_request_gets_the_time_it_was_held_back() {
        use std::time::{Duration, Instant};

        use super::held_deadline;

        // Issue 1276: the deadline's clock stops while a debugger holds
        // the request, and what was left of it is left when it lets go.

        let start = Instant::now();
        let second = Duration::from_secs(1);
        let deadline = start + 60 * second;
        let mut held = None;

        assert_eq!(
            held_deadline(deadline, &mut held, true, start + 10 * second),
            deadline
        );
        assert_eq!(held, Some(start + 10 * second));

        // Said again, the hold is still the first one's.

        assert_eq!(
            held_deadline(deadline, &mut held, true, start + 20 * second),
            deadline
        );
        assert_eq!(held, Some(start + 10 * second));

        let after = held_deadline(deadline, &mut held, false, start + 100 * second);
        assert_eq!(after, start + 150 * second);
        assert_eq!(held, None);

        // A request let go that was not held keeps its deadline.

        assert_eq!(
            held_deadline(after, &mut held, false, start + 101 * second),
            after
        );
    }

    #[test]
    fn a_group_is_as_busy_as_its_busier_side() {
        // Four threads all busy beside a loop with room: the threads.

        assert_eq!(busier([(4, 4), (1000, 20)]), (4, 4));

        // A full loop beside idle threads: the loop.

        assert_eq!(busier([(4, 1), (1000, 900)]), (1000, 900));

        // Level, the first; a side without slots is never chosen.

        assert_eq!(busier([(4, 0), (1000, 0)]), (4, 0));
        assert_eq!(busier([(0, 0), (1000, 0)]), (1000, 0));
        assert_eq!(busier([]), (0, 0));
    }

    #[tokio::test]
    async fn a_request_handed_across_moves_its_slot() {
        let threads = Side::new(1).unwrap();
        let event_loop = Side::new(1).unwrap();
        let free = |side: &Side| side.semaphore.available_permits();
        let permit = Arc::clone(&threads.semaphore).try_acquire_owned().unwrap();
        let load = Arc::new(LoopLoad::default());
        let mut slot = Slot::new(permit, None, None, Arc::clone(&load), Held::Elsewhere);
        let requests = || load.requests.load(Ordering::Relaxed);

        // With room on the other side, the slot moves at once and the
        // thread is given back. The loop holds one more request.

        slot.detach(&event_loop.target(), true);
        assert_eq!((free(&threads), free(&event_loop)), (1, 0));
        assert_eq!(requests(), 1);

        // Moving to the side it is on changes nothing.

        slot.detach(&event_loop.target(), true);
        assert_eq!(free(&event_loop), 0);
        assert_eq!(requests(), 1);

        // With the other side full, the request goes over its bound,
        // where the side counts it (issue 1376), and takes the next
        // place that frees there.

        let busy = Arc::clone(&threads.semaphore).try_acquire_owned().unwrap();
        slot.detach(&threads.target(), false);
        assert_eq!((free(&threads), free(&event_loop)), (0, 1));
        assert_eq!(requests(), 0);
        assert_eq!(threads.busy(), 2, "one with a place and one over the bound");
        drop(busy);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(free(&threads), 0, "the moved request took it");
        assert_eq!(threads.busy(), 1);

        drop(slot);
        assert_eq!(free(&threads), 1);
        assert_eq!(threads.busy(), 0);

        // A request that ends while it is over the bound is no longer
        // counted there.

        let busy = Arc::clone(&threads.semaphore).try_acquire_owned().unwrap();
        let permit = Arc::clone(&event_loop.semaphore)
            .try_acquire_owned()
            .unwrap();
        let mut slot = Slot::new(permit, None, None, Arc::clone(&load), Held::Request);
        slot.detach(&threads.target(), false);
        assert_eq!(threads.busy(), 2);
        drop(slot);
        assert_eq!(threads.busy(), 1);
        drop(busy);
    }

    #[tokio::test]
    async fn a_worker_whose_loop_has_room_is_preferred_for_a_mount_that_hands_to_it() {
        // Issue 1376: two workers of a WSGI application with handoff =
        // "asgi", each with two threads and a loop of one place.

        let dir = tempfile::tempdir().unwrap();
        let hello = pb::Hello {
            worker_type: "wsgi".to_owned(),
            slots: 2,
            async_slots: 1,
            websockets: true,
            ..Default::default()
        };

        let sockets = [dir.path().join("0.sock"), dir.path().join("1.sock")];

        for path in &sockets {
            fake_worker_saying(path, hello.clone());
        }

        let pool = LinkPool::connect(&sockets, &Kept::default()).await.unwrap();

        // A request is handed to one worker's loop: its thread is free
        // again and its loop is full. The next two go to the other
        // worker, and only with that one's threads taken does a request
        // come here, to be handed over the loop's bound.

        let mut first = pool.acquire("").await.unwrap();
        let full = first.worker;
        let target = pool.workers[full].handed_to(true, "").unwrap();
        first.permit.detach(&target, true);

        let others = (
            pool.acquire("").await.unwrap(),
            pool.acquire("").await.unwrap(),
        );
        assert_eq!((others.0.worker, others.1.worker), (1 - full, 1 - full));
        let mut second = pool.acquire("").await.unwrap();
        assert_eq!(second.worker, full);
        second.permit.detach(&target, true);
        drop(others);

        let status = &pool.workers()[full];
        assert_eq!((status.loop_busy, status.loop_slots), (2, 1));
        assert_eq!(status.threads_busy, 0);

        // Both workers have two threads free, and every request goes to
        // the one whose loop has room.

        assert_eq!(sent_to(&pool, 4).await, [1 - full; 4]);

        // The handed requests end: the loop holds none, once the task
        // that waited for the second one's place has been dropped.

        drop((first, second));
        tokio::task::yield_now().await;
        assert_eq!(pool.workers()[full].loop_busy, 0);
    }

    /// A pool of `workers` ASGI workers, each with a loop of `concurrency`.
    async fn asgi_pool(dir: &Path, workers: usize, concurrency: u32) -> LinkPool {
        let hello = pb::Hello {
            worker_type: "asgi".to_owned(),
            async_slots: concurrency,
            websockets: true,
            ..Default::default()
        };

        let sockets: Vec<PathBuf> = (0..workers)
            .map(|index| dir.join(format!("worker-{index}.sock")))
            .collect();

        for (index, path) in sockets.iter().enumerate() {
            fake_worker_saying(
                path,
                pb::Hello {
                    worker: u32::try_from(index).unwrap(),
                    ..hello.clone()
                },
            );
        }

        LinkPool::connect(&sockets, &Kept::default()).await.unwrap()
    }

    /// The worker each of `count` requests is sent to, one after the
    /// other, each ending before the next is sent.
    async fn sent_to(pool: &LinkPool, count: usize) -> Vec<usize> {
        let mut workers = Vec::new();

        for _ in 0..count {
            workers.push(pool.acquire("").await.unwrap().worker);
        }

        workers
    }

    #[tokio::test]
    async fn idle_streams_do_not_count_as_load_when_a_worker_is_chosen() {
        // Issue 1362: three workers, two of them holding ten open event
        // streams each and the third none, as a worker that has just
        // replaced another.

        let dir = tempfile::tempdir().unwrap();
        let pool = asgi_pool(dir.path(), 3, 1000).await;
        let mut streams = Vec::new();
        let mut others = Vec::new();

        // The requests sent to the third worker meanwhile are held until
        // the streams are in place, so the choice goes on round the
        // three.

        while streams.len() < 20 {
            let mut lease = pool.acquire("").await.unwrap();

            if lease.worker == 2 {
                others.push(lease);
                continue;
            }

            lease.permit.long_lived();
            streams.push(lease);
        }

        drop(others);
        let held = |worker: usize| pool.workers[worker].load.streams.load(Ordering::Relaxed);
        assert_eq!((held(0), held(1), held(2)), (10, 10, 0));

        // Thirty ordinary requests at once are spread ten to a worker,
        // by the ordinary requests each holds. By places free, the first
        // ten would all have gone to the worker without streams.

        let mut counts = [0; 3];
        let mut ordinary = Vec::new();

        for _ in 0..30 {
            let lease = pool.acquire("").await.unwrap();
            counts[lease.worker] += 1;
            ordinary.push(lease);
        }

        assert_eq!(counts, [10, 10, 10]);
        drop(ordinary);

        // Requests that come one at a time find the workers level, with
        // no ordinary request each, and go to the one holding the fewest
        // streams.

        assert_eq!(sent_to(&pool, 3).await, [2, 2, 2]);

        // New streams go to the worker holding the fewest, so they
        // spread too: the next ten all go to the worker with none.

        for _ in 0..10 {
            let mut lease = pool
                .acquire_avoiding("", None, true, Duration::from_secs(5), &mut false)
                .await
                .unwrap();
            assert_eq!(lease.worker, 2);
            lease.permit.accepted();
            streams.push(lease);
        }

        // They still take their places of the loop's concurrency.

        assert_eq!(pool.workers[2].busy(true), 10);
        drop(streams);
        assert_eq!((held(0), held(1), held(2)), (0, 0, 0));
    }

    #[tokio::test]
    async fn a_worker_with_no_place_free_is_not_preferred_to_one_with_room() {
        // Two workers with a loop of two places. Worker 0 holds two
        // streams and so no ordinary request, and has no place free.

        let dir = tempfile::tempdir().unwrap();
        let pool = asgi_pool(dir.path(), 2, 2).await;
        let first = pool.acquire("").await.unwrap();
        let second = pool.acquire("").await.unwrap();
        let third = pool.acquire("").await.unwrap();
        let mut leases = vec![first, second, third];
        leases.sort_by_key(|lease| lease.worker);
        assert_eq!(leases[1].worker, 0, "two of three went to worker 0");
        let mut held: Vec<_> = leases.drain(..2).collect();

        for lease in &mut held {
            lease.permit.long_lived();
        }

        drop(leases);
        let busy = pool.acquire("").await.unwrap();
        assert_eq!(busy.worker, 1);

        // Worker 1 has an ordinary request and worker 0 none, and the
        // next request still goes to worker 1, which has the place.

        let next = tokio::time::timeout(Duration::from_secs(1), pool.acquire(""))
            .await
            .expect("a place is free")
            .unwrap();
        assert_eq!(next.worker, 1);
    }

    #[test]
    fn an_event_stream_is_told_by_its_content_type() {
        let head = |value: &[u8]| pb::ResponseHead {
            headers: vec![pb::Header {
                name: b"content-type".to_vec().into(),
                value: value.to_vec().into(),
            }],
            ..Default::default()
        };

        assert!(is_event_stream(&head(b"text/event-stream")));
        assert!(is_event_stream(&head(b"Text/Event-Stream; charset=utf-8")));
        assert!(!is_event_stream(&head(b"text/plain")));
        assert!(!is_event_stream(&pb::ResponseHead::default()));
    }

    /// How many requests the pool's tally has waiting for a thread, and how
    /// long all have.
    fn queued(pool: &LinkPool) -> (u32, std::time::Duration) {
        pool.queue
            .as_ref()
            .expect("a tally")
            .counted(super::SIDE_THREADS)
    }

    /// A pool of two workers of one thread each, both of them busy, with
    /// the requests holding them, worker 0's first.
    async fn two_busy_workers(dir: &Path) -> (Arc<LinkPool>, Vec<super::Lease>) {
        let hello = pb::Hello {
            protocol_version: pb::PROTOCOL_VERSION.to_owned(),
            slots: 1,
            ..Default::default()
        };

        let paths = [dir.join("worker-0.sock"), dir.join("worker-1.sock")];

        for path in &paths {
            fake_worker_saying(path, hello.clone());
        }

        let tallies = crate::metrics::GroupTallies {
            connects: None,
            queue: Some(Arc::default()),
            rooms: crate::queue::Rooms::default(),
        };
        let kept = Kept::default();
        let pool = LinkPool::connect_counted(&paths, &kept, tallies);
        let pool = Arc::new(pool.await.unwrap());
        let mut held = vec![
            pool.acquire("").await.unwrap(),
            pool.acquire("").await.unwrap(),
        ];
        held.sort_by_key(|lease| lease.worker);
        assert_eq!((held[0].worker, held[1].worker), (0, 1));

        // Neither had to wait, so none of their time is counted.

        assert_eq!(queued(&pool), (0, std::time::Duration::ZERO));

        (pool, held)
    }

    #[tokio::test]
    async fn a_waiting_request_takes_the_first_slot_freed_in_its_group() {
        // Issue 1089: while both workers are busy, a request waits for
        // whichever frees a slot first. Each worker in turn frees its
        // slot, so one of the two requests waits for a worker other than
        // the one the turn of the group would have given it.

        let dir = tempfile::tempdir().unwrap();
        let (pool, mut held) = two_busy_workers(dir.path()).await;
        let within = std::time::Duration::from_millis(200);

        for freed in [1, 0] {
            let waiter = Arc::clone(&pool);
            let waiting = tokio::spawn(async move { waiter.acquire("").await.unwrap() });

            while pool.waiting() < 1 {
                tokio::task::yield_now().await;
            }

            // Issue 1454: it is counted while it waits, and what it has
            // waited stays counted once it does not.

            while queued(&pool).0 < 1 {
                tokio::task::yield_now().await;
            }

            let position = held.iter().position(|lease| lease.worker == freed);
            drop(held.remove(position.unwrap()));
            let lease = tokio::time::timeout(within, waiting).await;
            let lease = lease.unwrap().unwrap();
            assert_eq!(lease.worker, freed);
            assert_eq!(pool.waiting(), 0);
            let (waiting, waited) = queued(&pool);
            assert_eq!(waiting, 0);
            assert!(waited > std::time::Duration::ZERO);
            held.push(lease);
        }
    }

    #[tokio::test]
    async fn a_request_over_the_limit_on_those_that_wait_is_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let hello = pb::Hello {
            protocol_version: pb::PROTOCOL_VERSION.to_owned(),
            slots: 1,
            ..Default::default()
        };
        let mut pool = pool_of(dir.path(), hello).await;
        pool.rooms = crate::queue::Rooms::of("limited-link", "r1", "default");
        crate::queue::group_room("limited-link", "r1", "default").set_limit(1);
        let pool = Arc::new(pool);

        // One that finds a worker free does not count.

        let busy = pool.acquire("").await.unwrap();
        let waiter = Arc::clone(&pool);
        let waiting = tokio::spawn(async move { waiter.acquire("").await.unwrap() });

        while pool.waiting() < 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        let refused = tokio::time::timeout(Duration::from_secs(5), pool.acquire(""))
            .await
            .expect("it is refused and does not wait");
        assert!(matches!(refused, Err(Unserved::QueueFull)));

        // One sent again waits, though as many do already.

        let mut opening = false;
        let timeout = Duration::from_secs(5);
        let again = pool.acquire_avoiding("", Some(0), false, timeout, &mut opening);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), again)
                .await
                .is_err()
        );

        // The one that waited gets the worker, and there is room again.

        drop(busy);
        let _busy = waiting.await.unwrap();
        assert!(waits(&pool, "").await);
    }

    #[tokio::test]
    async fn a_request_waits_for_less_while_the_workers_are_behind() {
        let dir = tempfile::tempdir().unwrap();
        let hello = pb::Hello {
            protocol_version: pb::PROTOCOL_VERSION.to_owned(),
            slots: 1,
            mount_pools: vec![pb::MountPool {
                mount: "own".to_owned(),
                reserved: 1,
                max: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut pool = pool_of(dir.path(), hello).await;
        pool.rooms = crate::queue::Rooms::of("behind-link", "r1", "default");
        pool.queue = Some(Arc::default());
        let pool = Arc::new(pool);
        let timeout = Duration::from_millis(400);

        let ask = |mount: &'static str, times: usize| {
            for _ in 0..times {
                let pool = Arc::clone(&pool);
                tokio::spawn(async move {
                    let mut opening = false;
                    let lease = pool.acquire_avoiding(mount, None, false, timeout, &mut opening);
                    let lease = tokio::time::timeout(timeout, lease).await;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    drop(lease);
                });
            }
        };

        // More come than the one worker serves, for as long as it takes.

        let mut refused = None;

        for _ in 0..400 {
            ask("", 2);
            tokio::time::sleep(Duration::from_millis(5)).await;

            if pool.shortened().is_some() {
                let began = Instant::now();
                let mut opening = false;
                let asked = pool.acquire_avoiding("", None, false, timeout, &mut opening);

                if let Err(unserved) = asked.await {
                    refused = Some((unserved, began.elapsed()));
                    break;
                }
            }
        }

        let (unserved, waited) = refused.expect("a request was refused");
        assert!(matches!(unserved, Unserved::QueueTooSlow));
        assert!(waited < timeout, "{waited:?}");
        assert_eq!(unserved.reason().0, "queue_too_slow");

        // A mount with a slot of its own has a line of its own.

        let own = pool.acquire("own").await.unwrap();
        assert!(waits(&pool, "own").await);
        drop(own);
        assert!(pool.acquire("own").await.is_ok());
    }

    #[tokio::test]
    async fn a_waiting_request_sent_again_does_not_take_the_worker_it_avoids() {
        let dir = tempfile::tempdir().unwrap();
        let (pool, mut held) = two_busy_workers(dir.path()).await;
        let waiter = Arc::clone(&pool);
        let mut retried = tokio::spawn(async move {
            waiter
                .acquire_avoiding("", Some(0), false, Duration::from_secs(5), &mut false)
                .await
                .unwrap()
        });

        while pool.waiting() < 1 {
            tokio::task::yield_now().await;
        }

        // Worker 0 frees its slot, which the request does not take.

        let busy = held.pop().unwrap();
        drop(held.pop());
        let short = std::time::Duration::from_millis(100);
        assert!(tokio::time::timeout(short, &mut retried).await.is_err());
        assert_eq!(pool.workers()[0].in_flight, 0);

        drop(busy);
        let lease = tokio::time::timeout(short * 2, retried).await;
        assert_eq!(lease.unwrap().unwrap().worker, 1);
    }

    #[tokio::test]
    async fn a_kept_worker_is_not_connected_to_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker-0.sock");
        let accepted = fake_worker(&path);
        let first = LinkPool::connect(std::slice::from_ref(&path), &Kept::default())
            .await
            .unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        assert_eq!(first.workers()[0].threads, 2);
        assert_eq!(first.workers()[0].loop_slots, 0);

        // The next routing keeps the worker, connections and all, and
        // connects only to what is new to it; a socket that is missing
        // is listed as unreachable.

        let mut kept = Kept::default();
        kept.add(&first);
        assert_eq!(kept.len(), 1);
        let missing = dir.path().join("worker-1.sock");
        let second = LinkPool::connect(&[path.clone(), missing.clone()], &kept)
            .await
            .unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        assert_eq!(second.workers.len(), 1);
        assert!(Arc::ptr_eq(&first.workers[0], &second.workers[0]));
        assert_eq!(second.unreachable().len(), 1);
        assert_eq!(second.unreachable()[0].path, missing);

        // With nothing to keep from, as in a new edge process, the worker
        // is connected to afresh.

        let third = LinkPool::connect(std::slice::from_ref(&path), &Kept::default())
            .await
            .unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        assert!(!Arc::ptr_eq(&first.workers[0], &third.workers[0]));
    }

    #[tokio::test]
    async fn a_group_between_workers_holds_a_request_until_one_is_back() {
        // Issue 662: the group's last worker stopped first, so its
        // routing has none; a request waits rather than being refused.

        let key = ("between".to_owned(), "r1".to_owned(), "default".to_owned());
        let empty = LinkPool::connect(&[], &Kept::default()).await.unwrap();
        let Err(Unserved::NoWorker(error)) = empty.acquire("").await else {
            panic!("a pool with no workers served a request");
        };
        assert_eq!(error.to_string(), "the group has no worker in routing");

        let waiting = LinkPool::waking(key.clone());
        assert!(waits(&waiting, "").await);

        // The replacement is announced: the request is handed its pool.

        let dir = tempfile::tempdir().unwrap();
        let hello = pb::Hello {
            protocol_version: pb::PROTOCOL_VERSION.to_owned(),
            worker_type: "wsgi".to_owned(),
            slots: 1,
            ..Default::default()
        };
        let back = Arc::new(pool_of(dir.path(), hello).await);
        let request =
            tokio::spawn(
                async move { waiting.acquire("").await.map(|lease| lease.woken.is_some()) },
            );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        crate::wake::wakes().publish(&[(key, back)]);

        assert!(request.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn what_was_sent_of_a_body_is_taken_back_with_the_rest_until_the_head_arrives() {
        let replay = Replay::<&str>::new();
        replay.wrote(&bytes::Bytes::from_static(b"one"));
        replay.wrote(&bytes::Bytes::from_static(b"two"));

        // A pump asked to stop leaves what it has not read.

        let pump = Arc::clone(&replay);

        tokio::spawn(async move {
            pump.recalled().await;
            pump.stop(Some("rest"), true);
        });

        let (sent, rest) = replay.take().await.expect("all of it is kept");
        assert_eq!(sent, [&b"one"[..], &b"two"[..]]);
        assert_eq!(rest, Some("rest"));
        assert!(replay.take().await.is_none(), "taken once");

        // A body read to its end comes back whole, with nothing left.

        let ended = Replay::<&str>::new();
        ended.wrote(&bytes::Bytes::from_static(b"all"));
        ended.stop(None, true);
        assert_eq!(ended.take().await.expect("kept").1, None);

        // Nothing comes back once the head has arrived, once the pump gave
        // the body up, or past the limit.

        let answered = Replay::<&str>::new();
        answered.wrote(&bytes::Bytes::from_static(b"some"));
        answered.release();
        assert!(answered.take().await.is_none());

        let given_up = Replay::<&str>::new();
        given_up.wrote(&bytes::Bytes::from_static(b"some"));
        given_up.stop(Some("rest"), false);
        assert!(given_up.take().await.is_none());

        let long = Replay::<&str>::new();
        long.wrote(&bytes::Bytes::from(vec![0; REPLAY_LIMIT]));
        long.wrote(&bytes::Bytes::from_static(b"over"));
        long.stop(None, true);
        assert!(long.take().await.is_none());
    }

    /// A connection for an idle pool, with the worker's end of it.
    fn idle_conn() -> (Conn, std::os::unix::net::UnixStream) {
        let (edge, worker) = UnixStream::pair().unwrap();
        let (reader, writer) = socket::split(edge).unwrap();
        let reader = super::LinkReader::new(reader);
        let conn = Conn {
            reader,
            writer,
            pid: None,
        };
        (conn, worker.into_std().unwrap())
    }

    /// Whether the edge has closed the connection the worker's end is
    /// of: a read that does not wait finds its end.
    fn closed_by_the_edge(worker: &std::os::unix::net::UnixStream) -> bool {
        use std::io::Read as _;

        let mut byte = [0u8; 1];
        let mut worker = worker;
        matches!(worker.read(&mut byte), Ok(0))
    }

    #[tokio::test]
    async fn connections_idle_for_a_minute_are_closed_and_a_few_are_kept() {
        // Issue 1369: what a burst left, ten connections put back a
        // second apart.

        let pool = IdlePool::default();
        let start = Instant::now();
        let mut workers = Vec::new();

        for second in 0..10 {
            let (conn, worker) = idle_conn();
            pool.put_at(conn, start + Duration::from_secs(second));
            workers.push(worker);
        }

        // None has been idle for the time yet.

        assert_eq!(pool.close_aged(start + Duration::from_secs(59)), 0);
        assert_eq!(pool.len(), 10);

        // The three oldest have, and go; the others are not old enough.

        assert_eq!(pool.close_aged(start + Duration::from_secs(62)), 3);
        assert_eq!(pool.len(), 7);

        // Every one is old enough now: all but the few kept are closed,
        // and the ones kept are those put back last, which the next
        // request takes first.

        assert_eq!(pool.close_aged(start + Duration::from_secs(600)), 3);
        assert_eq!(pool.len(), IDLE_KEPT);
        assert_eq!(pool.close_aged(start + Duration::from_secs(6000)), 0);

        let closed: Vec<bool> = workers.iter().map(closed_by_the_edge).collect();
        assert_eq!(
            closed,
            [
                true, true, true, true, true, true, false, false, false, false
            ]
        );

        // A worker that is stopping has them all closed.

        pool.clear();
        assert_eq!(pool.len(), 0);
        assert!(workers.iter().all(closed_by_the_edge));
    }

    #[tokio::test]
    async fn steady_load_opens_no_connection_again() {
        // Issue 1369: a burst left 20 connections, and from then on six
        // requests are in flight at a time, each for a second, with the
        // pool swept every ten seconds, for ten minutes. The six the
        // load uses are never idle for long, so they are never closed
        // and no request finds the pool empty. Of the rest, the few
        // kept stay beside them, as room for a little more load, and
        // the others are closed.

        let pool = IdlePool::default();
        let start = Instant::now();
        let mut workers = Vec::new();

        for _ in 0..20 {
            let (conn, worker) = idle_conn();
            pool.put_at(conn, start);
            workers.push(worker);
        }

        for second in 1..=600 {
            let now = start + Duration::from_secs(second);
            let taken: Vec<Conn> = (0..6)
                .map(|_| pool.take().expect("a request found no idle connection"))
                .collect();

            if second % IDLE_SWEEP_EVERY.as_secs() == 0 {
                pool.close_aged(now);
            }

            for conn in taken {
                pool.put_at(conn, now);
            }
        }

        assert_eq!(pool.len(), 6 + IDLE_KEPT);
        let closed = workers.iter().filter(|worker| closed_by_the_edge(worker));
        assert_eq!(closed.count(), 20 - 6 - IDLE_KEPT);

        // When the load stops, the pool falls to the few it keeps.

        pool.close_aged(start + Duration::from_secs(700));
        assert_eq!(pool.len(), IDLE_KEPT);
    }

    #[tokio::test]
    async fn a_connection_opened_for_a_request_is_counted_and_timed_and_an_idle_one_is_not() {
        use crate::metrics::{ConnectOutcome, ConnectTally};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker-0.sock");
        let accepted = fake_worker(&path);
        let connects = Arc::new(ConnectTally::default());
        let pool = LinkPool::connect_counted(
            std::slice::from_ref(&path),
            &Kept::default(),
            crate::metrics::GroupTallies {
                connects: Some(Arc::clone(&connects)),
                queue: None,
                rooms: crate::queue::Rooms::default(),
            },
        )
        .await
        .unwrap();

        // The pool's first connection, which no request opened.

        assert_eq!(connects.counted(ConnectOutcome::Ok), 1);

        // It is idle in the pool: the first request takes it, and opens
        // none.

        let first = pool.acquire("").await.unwrap();
        assert_eq!(first.connect, None);
        assert_eq!(connects.counted(ConnectOutcome::Ok), 1);

        // The second finds none idle and opens one, which is its own
        // connect time and one more counted.

        let second = pool.acquire("").await.unwrap();
        assert!(
            second
                .connect
                .is_some_and(|connect| connect > std::time::Duration::ZERO),
            "{:?}",
            second.connect
        );
        assert_eq!(connects.counted(ConnectOutcome::Ok), 2);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);

        for failed in [
            ConnectOutcome::Refused,
            ConnectOutcome::Timeout,
            ConnectOutcome::Error,
        ] {
            assert_eq!(connects.counted(failed), 0);
        }
    }

    #[tokio::test]
    async fn a_connection_given_up_before_the_worker_answers_is_counted_as_a_timeout() {
        use crate::metrics::{ConnectOutcome, ConnectTally};

        // Issue 1328: a worker that takes the connection and says
        // nothing, and a request whose queue timeout runs out before
        // the worker's time to answer does.

        let dir = tempfile::tempdir().unwrap();
        let connects = ConnectTally::default();
        let silent = dir.path().join("silent.sock");
        let listener = UnixListener::bind(&silent).unwrap();

        tokio::spawn(async move {
            let mut held = Vec::new();

            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let given_up = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            connect_within(&silent, Some(&connects), super::HELLO_TIMEOUT),
        )
        .await;

        assert!(given_up.is_err());
        assert_eq!(connects.counted(ConnectOutcome::Timeout), 1);

        for other in [
            ConnectOutcome::Ok,
            ConnectOutcome::Refused,
            ConnectOutcome::Error,
        ] {
            assert_eq!(connects.counted(other), 0);
        }
    }

    #[tokio::test]
    async fn a_connection_that_is_not_opened_is_counted_by_how_it_failed() {
        use crate::metrics::{ConnectOutcome, ConnectTally};

        let dir = tempfile::tempdir().unwrap();
        let connects = ConnectTally::default();
        let within = std::time::Duration::from_millis(200);

        // Nothing listens on the socket: refused.

        let gone = dir.path().join("gone.sock");
        assert!(
            connect_within(&gone, Some(&connects), within)
                .await
                .is_err()
        );
        assert_eq!(connects.counted(ConnectOutcome::Refused), 1);

        // A worker that takes the connection and says nothing, as one
        // whose link runtime is not running: no HELLO in time.

        let silent = dir.path().join("silent.sock");
        let listener = UnixListener::bind(&silent).unwrap();

        tokio::spawn(async move {
            let mut held = Vec::new();

            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let error = connect_within(&silent, Some(&connects), within)
            .await
            .err()
            .expect("no HELLO came");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(connects.counted(ConnectOutcome::Timeout), 1);

        // A worker that takes the connection and closes it: an error.

        let closing = dir.path().join("closing.sock");
        let listener = UnixListener::bind(&closing).unwrap();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                drop(stream);
            }
        });

        assert!(
            connect_within(&closing, Some(&connects), within)
                .await
                .is_err()
        );
        assert_eq!(connects.counted(ConnectOutcome::Error), 1);

        // None of them connected, so none is timed.

        assert_eq!(connects.counted(ConnectOutcome::Ok), 0);
        assert_eq!(connects.counted(ConnectOutcome::Refused), 1);
    }

    #[test]
    fn a_redirect_is_found_whatever_the_case_of_its_header_and_only_where_the_mount_takes_it() {
        let head = |name: &'static str, value: &'static str| pb::ResponseHead {
            status: 200,
            headers: vec![
                pb::Header {
                    name: Bytes::from_static(b"Set-Cookie"),
                    value: Bytes::from_static(b"a=1"),
                },
                pb::Header {
                    name: Bytes::from_static(name.as_bytes()),
                    value: Bytes::from_static(value.as_bytes()),
                },
            ],
            ..Default::default()
        };
        let none = RedirectFlags::default();
        let accel = RedirectFlags {
            accel_redirect: true,
            ..none
        };
        let local = RedirectFlags {
            cgi_local_redirect: true,
            ..none
        };
        let target = |head: &pb::ResponseHead, flags| {
            redirect_from(head, true, flags).map(|redirect| redirect.target)
        };

        let own = head("X-Muru-Redirect", " /next ");
        assert_eq!(target(&own, none).as_deref(), Some("/next"));
        let redirect = redirect_from(&own, true, none).expect("a target was named");
        assert_eq!(redirect.merged["set-cookie"], "a=1");

        for (name, takes) in [("X-Accel-Redirect", accel), ("Location", local)] {
            let head = head(name, "/next");
            assert_eq!(target(&head, takes).as_deref(), Some("/next"), "{name}");
            assert_eq!(target(&head, none), None, "{name}");
        }

        assert_eq!(target(&head("Location", "/next"), accel), None);
        assert_eq!(target(&head("X-Muru-Redirect-Host", "a"), local), None);
        assert_eq!(target(&head("X-Muru-Redirect", "//elsewhere"), none), None);
    }
}
