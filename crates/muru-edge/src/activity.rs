//! Whether a connection is in use, and for how long it has not been
//! (design specification section 4.18): the one record that the idle
//! timeout of both protocols goes by.
//!
//! A connection is active while it has a request in progress, which is
//! from the arrival of the request's head until its response body has
//! been sent or dropped, or until the WebSocket it became has closed. An
//! HTTP/1.x connection is active too while a head is arriving. Anything
//! else is idle.

use std::os::fd::RawFd;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use futures::task::AtomicWaker;
use http_body::{Body, Frame, SizeHint};

use crate::connections::Guard;
use crate::reading;
use crate::{BoxError, ResponseBody};

/// How long a connection that was told to close may take over it with
/// nothing in progress and nothing sent: a client that has gone never
/// answers the PING that comes with a GOAWAY.
const CLOSING: Duration = Duration::from_secs(5);

/// The shortest time between two looks at a connection, whatever its
/// timeouts are set to.
const SOONEST: Duration = Duration::from_millis(50);

/// `idle_since` while a request is in progress, and a response's
/// `waits_since` while it is not the client that is waited for.
const IN_USE: u64 = u64::MAX;

/// How long a client may take nothing of a response unless the response
/// has a [`Patience`] of its own: what its request has where nothing is
/// asked (section 4.6).
pub const PATIENCE: Duration = crate::RequestValues::DEFAULTS.response_idle_timeout;

/// How long the client may take nothing of a response, as an extension of
/// it: the request's response idle timeout where that is not [`PATIENCE`].
#[derive(Debug, Clone, Copy)]
pub struct Patience(Duration);

impl Patience {
    /// Note the request's response idle timeout on its response. The
    /// usual one is not noted, which spares most responses an allocation.
    pub fn note<B>(response: &mut http::Response<B>, idle_timeout: Duration) {
        if idle_timeout != PATIENCE {
            response.extensions_mut().insert(Self(idle_timeout));
        }
    }

    /// Take what was noted on a response.
    pub fn take<B>(response: &mut http::Response<B>) -> Duration {
        response
            .extensions_mut()
            .remove::<Self>()
            .map_or(PATIENCE, |patience| patience.0)
    }
}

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
    /// How long the client may take nothing of the response in progress,
    /// in nanoseconds, over HTTP/1.x, which has one at a time.
    patience: AtomicU64,
    /// The responses in progress over HTTP/2.
    streams: Mutex<Vec<Weak<dyn Stream>>>,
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
            patience: AtomicU64::new(nanos(PATIENCE)),
            streams: Mutex::new(Vec::new()),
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
            let since = nanos(activity.epoch.elapsed());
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
struct Unsent(Arc<Sending>);

impl Unsent {
    fn new(sending: &Arc<Sending>) -> Self {
        sending.activity.unsent.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(sending))
    }

    /// The client had room for some of it.
    fn taken(&self) {
        if self.0.waits_since.load(Ordering::Relaxed) != IN_USE {
            self.0.waits();
        }
    }
}

impl Drop for Unsent {
    fn drop(&mut self) {
        self.0.activity.unsent.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A time in nanoseconds, never `IN_USE`.
fn nanos(time: Duration) -> u64 {
    u64::try_from(time.as_nanos()).map_or(IN_USE - 1, |nanos| nanos.min(IN_USE - 1))
}

/// A response in progress over HTTP/2, as the connection's watch sees it.
trait Stream: Send + Sync + std::fmt::Debug {
    /// The times it is held to.
    fn sending(&self) -> &Sending;

    /// Give the response up: what makes it is dropped, which lets go of
    /// its worker, and the request is over. hyper asks for no more of it
    /// until the client has room, so it has to be done from outside.
    fn give_up(&self);
}

/// Since when a response over HTTP/2 waits for the client.
#[derive(Debug)]
struct Sending {
    activity: Arc<Activity>,
    patience: Duration,
    /// Nanoseconds from the connection's epoch to when the client last
    /// took something, or was first given something to take, and `IN_USE`
    /// while the rest of the response is waited for instead.
    waits_since: AtomicU64,
}

impl Sending {
    /// The client has something to take, or has taken some of it.
    fn waits(&self) {
        let now = nanos(self.activity.epoch.elapsed());
        self.waits_since.store(now, Ordering::Relaxed);
    }

    /// Since when the client is waited for, if it is.
    fn waits_since(&self) -> Option<Instant> {
        match self.waits_since.load(Ordering::Relaxed) {
            IN_USE => None,
            since => Some(self.activity.epoch + Duration::from_nanos(since)),
        }
    }
}

/// What is to be done about a connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Due {
    /// Nothing, until this time at the earliest.
    At(Instant),
    /// It has been idle for its timeout: finish what there is and close.
    Close,
    /// It is not finishing, a request's head has not come in its time, or
    /// the client takes nothing of its response: drop it.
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
    /// The connection's socket, which is open for as long as this is
    /// asked what is due.
    socket: RawFd,
    /// The writes and what was untaken at the last look, if the client was
    /// waited for then, and when a look last found them changed.
    untaken: Option<(u64, Option<u32>)>,
    taken_at: Instant,
    /// Responses given up on since this was last asked.
    stalled: u64,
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
    /// Hold a connection over `socket` to its idle timeout and head
    /// timeout, and its responses to theirs.
    pub fn new(activity: Arc<Activity>, idle: Duration, head: Duration, socket: RawFd) -> Self {
        Self {
            taken_at: activity.epoch,
            activity,
            idle,
            head,
            writes: 0,
            closing: Closing::No,
            socket,
            untaken: None,
            stalled: 0,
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

    /// Whether the client still has the end of a response to take and has
    /// taken some within the time a response has for it, whatever the edge
    /// itself could write since (issue 1560).
    fn taking(&self, now: Instant) -> bool {
        let patience = self.activity.patience.load(Ordering::Relaxed);
        self.untaken.is_some() && self.taken_at + Duration::from_nanos(patience) > now
    }

    /// How many responses have been given up on, because the client took
    /// nothing of them, since this was last asked.
    pub fn stalled(&mut self) -> u64 {
        std::mem::take(&mut self.stalled)
    }

    /// Section 4.6 (issue 1555): give up on the responses whose client has
    /// taken nothing for their time. Returns when the next is due, or
    /// nothing where no client is waited for, and an error when it is the
    /// connection that has to go.
    fn give_up(&mut self, now: Instant) -> Result<Option<Instant>, ()> {
        let blocked = self.activity.mark.blocked();

        // While the connection itself is blocked the client is taking
        // something as long as what it has left to take changes.

        if blocked {
            let untaken = Some((self.activity.mark.writes(), reading::untaken(self.socket)));

            if std::mem::replace(&mut self.untaken, untaken) != untaken {
                self.taken_at = now;
            }
        } else {
            self.untaken = None;
        }

        if !self.activity.in_use() {
            return Ok(None);
        }

        if !self.activity.mark.is_http2() {
            if !blocked {
                return Ok(None);
            }

            let patience = self.activity.patience.load(Ordering::Relaxed);
            let end = self.taken_at + Duration::from_nanos(patience);

            if end > now {
                return Ok(Some(end));
            }

            self.stalled += 1;
            return Err(());
        }

        // Over HTTP/2 a client can hold back one response and take others,
        // so each has its own time, and goes alone.

        let streams: Vec<_> = {
            let streams = self.activity.streams.lock().expect("streams poisoned");
            streams.iter().filter_map(Weak::upgrade).collect()
        };

        let mut next: Option<Instant> = None;

        for stream in streams {
            let sending = stream.sending();

            let Some(mut since) = sending.waits_since() else {
                continue;
            };

            if blocked {
                since = since.max(self.taken_at);
            }

            let end = since + sending.patience;

            if end > now {
                next = Some(next.map_or(end, |next| next.min(end)));
            } else {
                stream.give_up();
                self.stalled += 1;
            }
        }

        Ok(next)
    }

    /// What is due at `now`.
    pub fn due(&mut self, now: Instant) -> Due {
        let Ok(given_up_at) = self.give_up(now) else {
            return Due::Cut;
        };

        match self.due_of_the_connection(now) {
            Due::At(next) => Due::At(given_up_at.map_or(next, |at| at.min(next))),
            due => due,
        }
    }

    /// What is due at `now` of the connection as a whole.
    fn due_of_the_connection(&mut self, now: Instant) -> Due {
        // A connection that is closing has as long as its requests take,
        // and as long as the client goes on taking what it was sent. The
        // first look only takes note of what was written by then, the
        // GOAWAY itself among it.

        if matches!(self.closing, Closing::Told | Closing::Waiting) {
            let first = std::mem::replace(&mut self.closing, Closing::Waiting) == Closing::Told;

            return if self.wrote() || first || self.activity.in_use() || self.taking(now) {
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
        // reads it slowly, which has the time for it that it had for the
        // rest of the response.

        if self.taking(now) {
            return Due::At(next);
        }

        Due::Close
    }
}

/// A response body whose request is in progress until the body has been
/// sent or dropped.
pub struct Tracked(Kept);

enum Kept {
    /// Over HTTP/1.x the connection goes with the response when that is
    /// given up on.
    Own { body: ResponseBody, _busy: Busy },
    /// Over HTTP/2 the response can be given up on alone. What is taken
    /// from the body can wait for the client to have room for it, also
    /// after the body itself has ended.
    Shared(Arc<Held>),
}

/// A response over HTTP/2, until it ends or is given up on.
struct Held {
    sending: Arc<Sending>,
    body: Mutex<Option<(ResponseBody, Busy)>>,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.sending.fmt(formatter)
    }
}

impl Stream for Held {
    fn sending(&self) -> &Sending {
        &self.sending
    }

    fn give_up(&self) {
        let body = self.body.lock().expect("response body poisoned").take();
        self.sending.waits_since.store(IN_USE, Ordering::Relaxed);
        drop(body);
    }
}

impl Tracked {
    /// `body`, the response to the request `busy` stands for, of which the
    /// client may take nothing for as long as `patience`.
    pub fn new(body: ResponseBody, busy: Busy, http2: bool, patience: Duration) -> Self {
        let activity = Arc::clone(&busy.activity);

        if !http2 {
            activity.patience.store(nanos(patience), Ordering::Relaxed);
            return Self(Kept::Own { body, _busy: busy });
        }

        let held = Arc::new(Held {
            sending: Arc::new(Sending {
                activity: Arc::clone(&activity),
                patience,
                waits_since: AtomicU64::new(IN_USE),
            }),
            body: Mutex::new(Some((body, busy))),
        });

        let stream: Weak<Held> = Arc::downgrade(&held);
        activity
            .streams
            .lock()
            .expect("streams poisoned")
            .push(stream);
        Self(Kept::Shared(held))
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        if let Kept::Shared(held) = &self.0 {
            let activity = &held.sending.activity;
            let gone = Arc::as_ptr(held).cast::<()>();
            let mut streams = activity.streams.lock().expect("streams poisoned");
            streams.retain(|stream| stream.as_ptr().cast::<()>() != gone);
        }
    }
}

impl Body for Tracked {
    type Data = Piece;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let held = match &mut self.0 {
            Kept::Own { body, .. } => {
                let frame = ready!(Pin::new(body).poll_frame(context));
                return Poll::Ready(frame.map(|frame| {
                    frame.map(|frame| frame.map_data(|bytes| Piece { bytes, sent: None }))
                }));
            }
            Kept::Shared(held) => held,
        };

        // Whoever asks for more has sent what it had.

        held.sending.waits_since.store(IN_USE, Ordering::Relaxed);
        let mut kept = held.body.lock().expect("response body poisoned");

        let Some((body, _)) = kept.as_mut() else {
            let error = BoxError::from("the client took nothing of the response");
            return Poll::Ready(Some(Err(error)));
        };

        let frame = ready!(Pin::new(body).poll_frame(context));

        Poll::Ready(frame.map(|frame| {
            frame.map(|frame| {
                frame.map_data(|bytes| {
                    held.sending.waits();
                    let sent = Some(Unsent::new(&held.sending));
                    Piece { bytes, sent }
                })
            })
        }))
    }

    fn is_end_stream(&self) -> bool {
        match &self.0 {
            Kept::Own { body, .. } => body.is_end_stream(),
            Kept::Shared(held) => {
                let kept = held.body.lock().expect("response body poisoned");
                kept.as_ref().is_some_and(|(body, _)| body.is_end_stream())
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.0 {
            Kept::Own { body, .. } => body.size_hint(),
            Kept::Shared(held) => {
                let kept = held.body.lock().expect("response body poisoned");
                kept.as_ref()
                    .map_or_else(SizeHint::default, |(body, _)| body.size_hint())
            }
        }
    }
}

/// A piece of a response body, counted until it has been sent where it
/// may have to wait for that.
#[derive(Debug)]
pub struct Piece {
    bytes: Bytes,
    sent: Option<Unsent>,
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

        if let Some(sent) = &self.sent {
            sent.taken();
        }
    }

    fn copy_to_bytes(&mut self, length: usize) -> Bytes {
        if let Some(sent) = &self.sent {
            sent.taken();
        }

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
        let watch = Watch::new(Arc::clone(&activity), IDLE, HEAD, -1);
        let epoch = activity.epoch;
        (activity, watch, epoch)
    }

    /// A body of one piece.
    fn hello() -> ResponseBody {
        Full::new(Bytes::from_static(b"hello"))
            .map_err(|never| match never {})
            .boxed_unsync()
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
        assert_eq!(watch.due(end + PATIENCE), Due::Close);
    }

    /// Issue 1560: a full socket is not written to again until a good part of
    /// it is free, and the client can take long over that.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn what_the_client_takes_from_a_full_socket_gives_it_more_time() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut edge, _) = listener.accept().await.unwrap();

        // Filled until nothing more is taken for a while.

        let full = Duration::from_millis(200);
        let piece = vec![0; 1 << 20];

        while tokio::time::timeout(full, edge.write_all(&piece))
            .await
            .is_ok()
        {}

        let activity = Activity::new();
        let socket = std::os::fd::AsRawFd::as_raw_fd(&edge);
        let mut watch = Watch::new(Arc::clone(&activity), IDLE, HEAD, socket);
        activity.mark.blocked_at_write(true);

        let first = activity.epoch + IDLE;
        assert_eq!(watch.due(first), Due::At(first + IDLE));

        // It reads some of it, and the edge writes nothing.

        let mut taken = vec![0; 1 << 20];
        client.read_exact(&mut taken).await.unwrap();
        tokio::time::sleep(full).await;
        let second = first + PATIENCE - Duration::from_secs(1);
        assert_eq!(watch.due(second), Due::At(second + IDLE));

        // The same once the connection was told to close.

        watch.close(second);
        let third = second + PATIENCE - Duration::from_secs(1);
        watch.due(third - CLOSING);
        assert_eq!(watch.due(third), Due::At(third + CLOSING));
        assert_eq!(watch.due(third + CLOSING), Due::Cut);
    }

    #[tokio::test]
    async fn a_response_is_in_progress_until_its_body_is_dropped() {
        for http2 in [false, true] {
            let activity = Activity::new();
            let mut body = Tracked::new(hello(), activity.begin(), http2, PATIENCE);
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

    /// Issue 1555: over HTTP/1.x the connection goes with the response.
    #[test]
    fn a_response_the_client_takes_nothing_of_is_given_up_on_after_its_patience() {
        let (activity, mut watch, start) = watched();
        let patience = Duration::from_secs(15);
        let _body = Tracked::new(hello(), activity.begin(), false, patience);

        // While it is the application that is waited for, for ever.

        let first = start + IDLE * 10;
        assert_eq!(watch.due(first), Due::At(first + IDLE));

        // From when the client was first seen to hold it back, and again
        // from when it took something.

        activity.mark.blocked_at_write(true);
        assert_eq!(watch.due(first), Due::At(first + patience));
        activity.mark.wrote();
        let second = first + Duration::from_secs(10);
        assert_eq!(watch.due(second), Due::At(second + patience));
        let end = second + patience;
        assert_eq!(watch.due(end - Duration::from_secs(1)), Due::At(end));
        assert_eq!(watch.stalled(), 0);
        assert_eq!(watch.due(end), Due::Cut);
        assert_eq!(watch.stalled(), 1);
    }

    /// Over HTTP/2 the other responses go on, and what made this one is
    /// dropped though the client never asks for more of it.
    #[tokio::test]
    async fn one_response_over_http2_is_given_up_on_without_the_others() {
        let (activity, mut watch, _) = watched();
        activity.mark.speaks_http2();
        let patience = Duration::from_secs(15);
        let mut held = Tracked::new(hello(), activity.begin(), true, patience);
        let other = Tracked::new(hello(), activity.begin(), true, patience);

        let mut piece = held.frame().await.unwrap().unwrap().into_data().unwrap();
        let handed = Instant::now();
        assert!(matches!(watch.due(handed), Due::At(at) if at <= handed + patience));
        assert_eq!(activity.requests.load(Ordering::Acquire), 2);

        // A part of the piece was sent, so its time begins again.

        tokio::time::sleep(Duration::from_millis(20)).await;
        piece.advance(2);
        assert!(matches!(watch.due(handed + patience), Due::At(_)));
        assert_eq!(watch.stalled(), 0);

        watch.due(Instant::now() + patience);
        assert_eq!(watch.stalled(), 1);
        assert_eq!(activity.requests.load(Ordering::Acquire), 1);
        assert!(held.frame().await.unwrap().is_err());

        drop((held, other));
        assert!(activity.streams.lock().unwrap().is_empty());
        assert_eq!(activity.requests.load(Ordering::Acquire), 0);
    }
}
