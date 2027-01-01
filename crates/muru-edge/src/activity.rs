//! Whether a connection is in use, and for how long it has not been
//! (design specification section 4.18): the one record that the idle
//! timeout of both protocols goes by.
//!
//! A connection is active while it has a request in progress, which is
//! from the arrival of the request's head until its response body has
//! been sent or dropped, or until the WebSocket it became has closed. An
//! HTTP/1.x connection is active too while a head is arriving. Anything
//! else is idle.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use futures::task::AtomicWaker;
use http_body::{Body, Frame, SizeHint};

use crate::connections::Guard;
use crate::reading;

/// How long a connection that was told to close may take over it with
/// nothing in progress and nothing sent: a client that has gone never
/// answers the PING that comes with a GOAWAY.
const CLOSING: Duration = Duration::from_secs(5);

/// The shortest time between two looks at a connection, whatever its
/// timeouts are set to.
const SOONEST: Duration = Duration::from_millis(50);

/// `idle_since` while a request is in progress.
const IN_USE: u64 = u64::MAX;

/// What one connection is doing.
#[derive(Debug)]
pub struct Activity {
    /// What the times are counted from.
    epoch: Instant,
    /// Requests in progress.
    requests: AtomicUsize,
    /// Pieces of responses over HTTP/2 that the client has not had room
    /// for yet, some of whose requests can be over.
    unsent: AtomicUsize,
    /// Nanoseconds from the epoch to when the last request ended, or
    /// `IN_USE`. A request writes it twice, and nothing else does.
    idle_since: AtomicU64,
    /// A request has arrived on it since it was accepted.
    asked: AtomicBool,
    /// What is known from reading and writing the connection.
    mark: Arc<reading::Mark>,
    /// What the connection has been told from outside, as a `Told`, and
    /// the task that serves it.
    told: AtomicU8,
    server: AtomicWaker,
}

/// What a connection is told by whoever looks after them all. The higher
/// takes the place of the lower.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// It has been idle for longer than it may be while the listener is
    /// nearly full. It closes if it still is.
    Idle = 1,
    /// Its place has been given to another: it finishes what there is and
    /// closes.
    Evicted = 2,
    /// It has taken too long over closing: it is dropped.
    Dropped = 3,
}

impl Activity {
    /// The record of a connection that has just been accepted, idle from
    /// now.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            epoch: Instant::now(),
            requests: AtomicUsize::new(0),
            unsent: AtomicUsize::new(0),
            idle_since: AtomicU64::new(0),
            asked: AtomicBool::new(false),
            mark: Arc::new(reading::Mark::new()),
            told: AtomicU8::new(0),
            server: AtomicWaker::new(),
        })
    }

    /// What the connection's stream notes its reads and writes in.
    pub fn mark(&self) -> &Arc<reading::Mark> {
        &self.mark
    }

    /// A request has arrived: it is in progress until what this returns,
    /// and every clone of it, is dropped.
    pub fn begin(self: &Arc<Self>) -> Busy {
        if !self.asked.load(Ordering::Relaxed) {
            self.asked.store(true, Ordering::Relaxed);
        }

        self.hold()
    }

    /// Keep the connection in use without a request, as while it makes
    /// its TLS handshake.
    pub fn hold(self: &Arc<Self>) -> Busy {
        if self.requests.fetch_add(1, Ordering::AcqRel) == 0 {
            self.idle_since.store(IN_USE, Ordering::Release);
        }

        Busy {
            activity: Arc::clone(self),
        }
    }

    /// Whether a request is in progress.
    fn in_use(&self) -> bool {
        self.requests.load(Ordering::Acquire) > 0
    }

    /// Since when the connection has been idle with nothing left to send,
    /// so that it can be closed without cutting anything off. Nothing
    /// while it is active.
    pub fn idle_since(&self) -> Option<Instant> {
        let sending = self.unsent.load(Ordering::Acquire) > 0 || self.mark.blocked();

        if sending || self.mark.arriving().is_some() {
            return None;
        }

        self.unused_since()
    }

    /// Whether a request has ever arrived on the connection.
    pub fn asked(&self) -> bool {
        self.asked.load(Ordering::Relaxed)
    }

    /// Tell the connection something.
    pub fn tell(&self, told: Told) {
        self.told.fetch_max(told as u8, Ordering::AcqRel);
        self.server.wake();
    }

    /// What the connection is told next. One task waits for it at a time.
    pub async fn told(&self) -> Told {
        std::future::poll_fn(|context| {
            if self.told.load(Ordering::Acquire) == 0 {
                self.server.register(context.waker());
            }

            match self.told.swap(0, Ordering::AcqRel) {
                0 => Poll::Pending,
                1 => Poll::Ready(Told::Idle),
                2 => Poll::Ready(Told::Evicted),
                _ => Poll::Ready(Told::Dropped),
            }
        })
        .await
    }

    /// Since when the connection has had no request in progress, or
    /// nothing while it has one.
    fn unused_since(&self) -> Option<Instant> {
        if self.in_use() {
            return None;
        }

        // Between the end of the last request and the note of when that
        // was, the connection is taken to be in use.

        match self.idle_since.load(Ordering::Acquire) {
            IN_USE => None,
            since => Some(self.epoch + Duration::from_nanos(since)),
        }
    }
}

/// A request in progress on a connection.
#[derive(Debug)]
pub struct Busy {
    activity: Arc<Activity>,
}

impl Clone for Busy {
    fn clone(&self) -> Self {
        self.activity.hold()
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let activity = &self.activity;

        if activity.requests.fetch_sub(1, Ordering::AcqRel) == 1 {
            let since = u64::try_from(activity.epoch.elapsed().as_nanos()).unwrap_or(IN_USE - 1);
            activity.idle_since.store(since, Ordering::Release);
        }
    }
}

/// What a WebSocket takes along from the connection it came on: it keeps
/// the connection in use, and keeps its place in the counts of its
/// listener and its client, until the WebSocket has closed. Over HTTP/1.1
/// hyper is done with the connection as soon as the WebSocket is open.
#[derive(Clone)]
pub struct Upgraded {
    _busy: Busy,
    _place: Arc<Guard>,
}

impl Upgraded {
    /// What goes along with the request `busy` stands for, should it open
    /// a WebSocket.
    pub fn new(busy: Busy, place: Arc<Guard>) -> Self {
        Self {
            _busy: busy,
            _place: place,
        }
    }
}

/// A piece of a response that the client may not have room for yet.
#[derive(Debug)]
struct Unsent(Arc<Activity>);

impl Unsent {
    fn new(activity: &Arc<Activity>) -> Self {
        activity.unsent.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(activity))
    }
}

impl Drop for Unsent {
    fn drop(&mut self) {
        self.0.unsent.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What is to be done about a connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Due {
    /// Nothing, until this time at the earliest.
    At(Instant),
    /// It has been idle for its timeout: finish what there is and close.
    Close,
    /// It is not finishing, or a request's head has not come in its
    /// time: drop it.
    Cut,
}

/// The times one connection is held to. It is asked what is due whenever
/// the time it last gave has come, rather than told of each request, so
/// that a request costs no timer.
#[derive(Debug)]
pub struct Watch {
    activity: Arc<Activity>,
    /// How long the connection may be idle.
    idle: Duration,
    /// How long a request's head may take to arrive, over HTTP/1.x.
    head: Duration,
    /// The writes there had been when the connection was last looked at.
    writes: u64,
    closing: Closing,
}

/// How far a connection is into closing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closing {
    /// It has not been told to close.
    No,
    /// It is to close whatever comes, once a head that is arriving is
    /// there.
    Asked,
    /// It has just been told, and what tells the client, a GOAWAY, is
    /// still to be written.
    Told,
    /// The client knows, and is waited for.
    Waiting,
}

impl Watch {
    /// Hold a connection to its idle timeout and head timeout.
    pub fn new(activity: Arc<Activity>, idle: Duration, head: Duration) -> Self {
        Self {
            activity,
            idle,
            head,
            writes: 0,
            closing: Closing::No,
        }
    }

    /// The connection has been told to close, for whatever reason, at
    /// `now`: when to look at it next.
    pub fn close(&mut self, now: Instant) -> Instant {
        self.closing = Closing::Told;
        now + SOONEST
    }

    /// The connection is to close however long it has been idle, unless it
    /// is closing already.
    pub fn ask(&mut self) {
        if self.closing == Closing::No {
            self.closing = Closing::Asked;
        }
    }

    /// Whether anything was written since this was last asked.
    fn wrote(&mut self) -> bool {
        let writes = self.activity.mark.writes();
        std::mem::replace(&mut self.writes, writes) != writes
    }

    /// What is due at `now`.
    pub fn due(&mut self, now: Instant) -> Due {
        // A connection that is closing has as long as its requests take,
        // and as long as the client goes on taking what it was sent. The
        // first look only takes note of what was written by then, the
        // GOAWAY itself among it.

        if matches!(self.closing, Closing::Told | Closing::Waiting) {
            let first = std::mem::replace(&mut self.closing, Closing::Waiting) == Closing::Told;

            return if self.wrote() || first || self.activity.in_use() {
                Due::At(now + CLOSING)
            } else {
                Due::Cut
            };
        }

        // Whatever begins after this look ends no sooner than this.

        let next = now + self.idle.min(self.head).max(SOONEST);

        if let Some(began) = self.activity.mark.arriving() {
            let end = began + self.head;
            return if end <= now {
                Due::Cut
            } else if self.closing == Closing::Asked {
                Due::At(now + SOONEST)
            } else {
                Due::At(next.min(end))
            };
        }

        if self.closing == Closing::Asked {
            return Due::Close;
        }

        let Some(since) = self.activity.unused_since() else {
            return Due::At(next);
        };
        let end = since + self.idle;

        if end > now {
            return Due::At(next.min(end));
        }

        // The end of a response can still be on its way to a client that
        // reads it slowly, which is given more time while it does read.

        if self.activity.mark.blocked() && self.wrote() {
            return Due::At(next);
        }

        Due::Close
    }
}

/// A response body whose request is in progress until the body has been
/// sent or dropped.
pub struct Tracked<B> {
    body: B,
    busy: Busy,
    /// Over HTTP/2 what is taken from the body can wait for the client to
    /// have room for it, after the body itself has ended.
    waits: bool,
}

impl<B> Tracked<B> {
    /// `body`, the response to the request `busy` stands for.
    pub fn new(body: B, busy: Busy, http2: bool) -> Self {
        Self {
            body,
            busy,
            waits: http2,
        }
    }
}

impl<B> Body for Tracked<B>
where
    B: Body<Data = Bytes> + Unpin,
{
    type Data = Piece;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        let frame = ready!(Pin::new(&mut this.body).poll_frame(context));

        Poll::Ready(frame.map(|frame| {
            frame.map(|frame| {
                frame.map_data(|bytes| Piece {
                    bytes,
                    _unsent: this.waits.then(|| Unsent::new(&this.busy.activity)),
                })
            })
        }))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// A piece of a response body, counted until it has been sent where it
/// may have to wait for that.
#[derive(Debug)]
pub struct Piece {
    bytes: Bytes,
    _unsent: Option<Unsent>,
}

impl Buf for Piece {
    fn remaining(&self) -> usize {
        self.bytes.remaining()
    }

    fn chunk(&self) -> &[u8] {
        self.bytes.chunk()
    }

    fn advance(&mut self, count: usize) {
        self.bytes.advance(count);
    }

    fn copy_to_bytes(&mut self, length: usize) -> Bytes {
        self.bytes.copy_to_bytes(length)
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::{BodyExt as _, Full};

    use super::*;

    const IDLE: Duration = Duration::from_secs(20);
    const HEAD: Duration = Duration::from_secs(30);

    /// The times of a connection that was accepted now.
    fn watched() -> (Arc<Activity>, Watch, Instant) {
        let activity = Activity::new();
        let watch = Watch::new(Arc::clone(&activity), IDLE, HEAD);
        let epoch = activity.epoch;
        (activity, watch, epoch)
    }

    #[test]
    fn a_connection_is_idle_from_the_end_of_its_last_request() {
        let (activity, mut watch, start) = watched();
        assert_eq!(watch.due(start), Due::At(start + IDLE));

        // Two requests at once, as over HTTP/2: the connection is in use
        // until both are over, for however long they take.

        let first = activity.begin();
        let second = activity.begin();
        drop(first);
        let later = start + IDLE * 10;
        assert_eq!(activity.unused_since(), None);
        assert_eq!(watch.due(later), Due::At(later + IDLE));

        drop(second);
        let since = activity.unused_since().expect("it is idle now");
        assert!(since > start);
        assert_eq!(watch.due(since), Due::At(since + IDLE));
        assert_eq!(watch.due(since + IDLE), Due::Close);
    }

    #[test]
    fn a_head_that_is_arriving_has_its_own_time_and_not_what_is_left_of_the_idle_one() {
        let (activity, mut watch, _) = watched();
        activity.mark.read();
        let began = activity.mark.arriving().expect("a head is arriving");
        assert_eq!(watch.due(began + IDLE), Due::At(began + HEAD));
        assert_eq!(watch.due(began + HEAD), Due::Cut);

        // Over HTTP/2 what arrives need not be a request.

        activity.mark.speaks_http2();
        assert!(activity.unused_since().is_some());
        assert_eq!(activity.mark.arriving(), None);
    }

    #[test]
    fn a_connection_asked_to_close_waits_for_the_head_that_is_arriving() {
        let (activity, mut watch, start) = watched();
        activity.mark.read();
        watch.ask();
        assert_eq!(watch.due(start), Due::At(start + SOONEST));
        activity.mark.take();
        let _request = activity.begin();
        assert_eq!(watch.due(start), Due::Close);
    }

    #[tokio::test]
    async fn the_strongest_thing_a_connection_is_told_is_what_it_hears() {
        let activity = Activity::new();
        activity.tell(Told::Evicted);
        activity.tell(Told::Idle);
        assert_eq!(activity.told().await, Told::Evicted);

        let waiting = Arc::clone(&activity);
        let heard = tokio::spawn(async move { waiting.told().await });
        tokio::task::yield_now().await;
        activity.tell(Told::Dropped);
        assert_eq!(heard.await.unwrap(), Told::Dropped);
    }

    #[test]
    fn a_connection_that_closes_is_dropped_once_nothing_happens_on_it() {
        let (activity, mut watch, start) = watched();
        let request = activity.begin();
        assert_eq!(watch.close(start), start + SOONEST);
        assert_eq!(watch.due(start), Due::At(start + CLOSING));
        assert_eq!(watch.due(start), Due::At(start + CLOSING));

        // The rest of a response is still being sent, then no longer.

        drop(request);
        activity.mark.wrote();
        assert_eq!(watch.due(start), Due::At(start + CLOSING));
        assert_eq!(watch.due(start), Due::Cut);
    }

    /// A response that a client reads slowly is not idle time while it
    /// is being read.
    #[test]
    fn a_client_that_still_takes_its_response_is_given_more_time() {
        let (activity, mut watch, start) = watched();
        let end = start + IDLE;
        activity.mark.blocked_at_write(true);
        activity.mark.wrote();
        activity.mark.blocked_at_write(true);
        assert_eq!(watch.due(end), Due::At(end + IDLE));
        assert_eq!(watch.due(end), Due::Close);
    }

    #[tokio::test]
    async fn a_response_is_in_progress_until_its_body_is_dropped() {
        for http2 in [false, true] {
            let activity = Activity::new();
            let body = Full::new(Bytes::from_static(b"hello"));
            let mut body = Tracked::new(body, activity.begin(), http2);
            assert!(activity.unused_since().is_none());

            let mut piece = body.frame().await.unwrap().unwrap().into_data().unwrap();
            assert!(body.is_end_stream());
            drop(body);
            assert!(activity.unused_since().is_some());
            assert_eq!(activity.unsent.load(Ordering::Acquire), usize::from(http2));
            assert_eq!(piece.copy_to_bytes(5), "hello");
            drop(piece);
            assert_eq!(activity.unsent.load(Ordering::Acquire), 0);
        }
    }
}
