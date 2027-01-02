//! WebSockets at the edge (design specification sections 4.18 and 5.6).
//!
//! The edge owns the wire protocol: it recognizes the upgrade, completes
//! the handshake once the worker has accepted with a 101, and then relays
//! whole messages between the client's socket and the link, where each
//! message is one MESSAGE frame and each end of the socket one CLOSE frame.
//! Masking, fragment reassembly, pings and pongs never reach the worker.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use http::header::{CONNECTION, SEC_WEBSOCKET_ACCEPT, UPGRADE};
use http::{HeaderValue, Response, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use muru_proto::frame::{self, flag, kind};
use muru_proto::worker::v1 as pb;
use prost::Message as _;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, ReadBuf};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::Limits;
use crate::access::WebSocket;
use crate::activity::Upgraded;
use crate::link::{Reader, Return, Writer};

/// What the WebSocket library reads from the client at a time, in a buffer
/// it has for as long as the WebSocket is open (issue 1553). Its default,
/// 128 KB, was most of what a quiet WebSocket cost the edge. With 16 KB a
/// message takes no more CPU than with that, small or large; with 4 KB one
/// of 64 KB takes up to a fifth more, and one of 1 MB over half more.
const READ_BUFFER: usize = 16 * 1024;

/// How long after its last large message a WebSocket gives back the
/// buffers that the message grew (issue 1557). Messages that follow each
/// other sooner go on using them.
const SETTLE: Duration = Duration::from_secs(1);

/// A request that asks to become a WebSocket.
pub(crate) struct Upgrade {
    /// The client's Sec-WebSocket-Key, for HTTP/1.1; HTTP/2 has none.
    key: Option<String>,
    /// How the client will see the upgrade: a 101 over HTTP/1.1, or a 200
    /// to its extended CONNECT over HTTP/2.
    http2: bool,
    /// Where hyper hands over the connection once the response is sent.
    on_upgrade: OnUpgrade,
    /// Keeps the client's connection in use, and counted, for as long as
    /// the WebSocket is open (section 4.18).
    held: Option<Upgraded>,
}

impl Upgrade {
    /// Where hyper hands over the client's connection, for a relay of raw
    /// bytes to an upstream (section 4.13), and what keeps the connection
    /// in use and counted until the relay ends.
    pub(crate) fn into_parts(self) -> (OnUpgrade, Option<Upgraded>) {
        (self.on_upgrade, self.held)
    }

    /// Whether the client opened the WebSocket over HTTP/2, by extended
    /// CONNECT, and so sent no handshake an HTTP/1.1 server would take.
    pub(crate) fn over_http2(&self) -> bool {
        self.http2
    }
}

/// Turn the request of a WebSocket opened over HTTP/2 into the HTTP/1.1
/// handshake for an upstream (section 4.13): `Upgrade: websocket`,
/// `Connection: Upgrade` and a key of the edge's own, since HTTP/2 carries
/// none. The client's version, protocols and extensions are already among
/// the headers. Returns the Sec-WebSocket-Accept the upstream's 101 must
/// carry.
pub(crate) fn http1_handshake(headers: &mut http::HeaderMap) -> String {
    let key = tokio_tungstenite::tungstenite::handshake::client::generate_key();
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));

    if let Ok(value) = HeaderValue::from_str(&key) {
        headers.insert(http::header::SEC_WEBSOCKET_KEY, value);
    }

    tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes())
}

/// Recognize a WebSocket upgrade: the HTTP/1.1 Upgrade dance, or the
/// extended CONNECT of RFC 8441 over HTTP/2. Takes the upgrade handle out
/// of the request so the relay can use it.
pub(crate) fn detect(parts: &mut http::request::Parts) -> Option<Upgrade> {
    let header = |name: http::HeaderName| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
    };

    if header(http::header::SEC_WEBSOCKET_VERSION) != Some("13") {
        return None;
    }

    // HTTP/2: CONNECT with :protocol = websocket. HTTP/1.1: GET with
    // Upgrade: websocket named in the Connection header and a key.

    let http2 = parts.method == http::Method::CONNECT
        && parts
            .extensions
            .get::<hyper::ext::Protocol>()
            .is_some_and(|protocol| protocol.as_str().eq_ignore_ascii_case("websocket"));
    let http1 = parts.method == http::Method::GET
        && header(UPGRADE).is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
        && header(CONNECTION).is_some_and(|value| {
            value
                .split(',')
                .any(|option| option.trim().eq_ignore_ascii_case("upgrade"))
        });
    let key = header(http::header::SEC_WEBSOCKET_KEY).map(str::to_owned);

    if !(http2 || (http1 && key.is_some())) {
        return None;
    }

    let on_upgrade = parts.extensions.remove::<OnUpgrade>()?;
    Some(Upgrade {
        key: if http2 { None } else { key },
        http2,
        on_upgrade,
        held: parts.extensions.remove::<Upgraded>(),
    })
}

/// The response that completes the handshake, once the worker has
/// answered 101: the headers the application chose (its subprotocol, for
/// one) plus what the protocol requires.
pub(crate) fn accepted_response(
    upgrade: &Upgrade,
    worker_headers: Vec<pb::Header>,
) -> Response<crate::ResponseBody> {
    let status = if upgrade.http2 {
        StatusCode::OK
    } else {
        StatusCode::SWITCHING_PROTOCOLS
    };
    let mut builder = Response::builder().status(status);

    if let Some(headers) = builder.headers_mut() {
        crate::copy_headers(headers, worker_headers);

        if let Some(key) = &upgrade.key {
            let accept =
                tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
            headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
            headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));

            if let Ok(value) = HeaderValue::from_str(&accept) {
                headers.insert(SEC_WEBSOCKET_ACCEPT, value);
            }
        }
    }

    let empty = Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync();
    builder.body(empty).unwrap_or_else(|_| {
        Response::new(Empty::new().map_err(|never| match never {}).boxed_unsync())
    })
}

/// What the relay owns for the life of one socket.
pub(crate) struct Relay {
    pub upgrade: Upgrade,
    pub reader: Reader,
    pub writer: Writer,
    pub back: Arc<Return>,
    /// The open socket as the access log lists and counts it.
    pub socket: Option<WebSocket>,
    pub limits: Arc<Limits>,
}

/// Where the socket stands on its way to its end.
#[derive(Default)]
struct Closing {
    /// The client's stream has ended: its close frame was read and the
    /// reply flushed, or it went away.
    stream_done: bool,
    /// The worker's CLOSE has arrived.
    worker_closed: bool,
    /// A CLOSE has been sent to the worker.
    told_worker: bool,
    /// A close frame has been sent to the client.
    told_client: bool,
    /// The client was cut off in the middle of a message, so the rest of
    /// it is still arriving and is read away before the socket is dropped.
    drain_client: bool,
    /// The side that closed first, its code and the outcome: client,
    /// application or edge.
    first: Option<(&'static str, u16, &'static str)>,
}

impl Closing {
    /// Note who closed and with what code, unless a side already has.
    fn ended(&mut self, by: &'static str, code: u16) {
        self.ended_as(by, code, crate::access::close_outcome(by, code));
    }

    /// As `ended`, with an outcome the code does not tell.
    fn ended_as(&mut self, by: &'static str, code: u16, close: &'static str) {
        self.first.get_or_insert((by, code, close));
    }

    /// Both sides have closed in order: the link connection can be reused.
    fn complete(&self) -> bool {
        self.stream_done && self.worker_closed && self.told_worker
    }

    /// One side has begun closing, so the other is waited for, not for ever.
    fn winding_down(&self) -> bool {
        self.stream_done || self.worker_closed || self.told_worker || self.told_client
    }
}

/// Run one WebSocket to its end: messages from the client become MESSAGE
/// frames and the worker's MESSAGE frames go to the client, until each
/// side has sent its CLOSE and the client's stream has ended. The link
/// connection goes back to the pool when both closed in order, and is
/// dropped when either side broke off instead.
pub(crate) async fn relay(relay: Relay) {
    let Relay {
        upgrade,
        mut reader,
        mut writer,
        back,
        socket: counted,
        limits,
    } = relay;

    // hyper hands the connection over once the 101 (or 200) has gone out.

    let (on_upgrade, _held) = upgrade.into_parts();

    let upgraded = match on_upgrade.await {
        Ok(upgraded) => upgraded,
        Err(error) => {
            tracing::debug!(%error, "the WebSocket upgrade failed");
            let _ = send_close(&mut writer, 1006, "the client went away").await;
            back.give_writer(None);
            back.give_reader(None);

            if let Some(counted) = counted {
                counted.close("client", 1006);
            }

            return;
        }
    };

    let config = WebSocketConfig::default()
        .read_buffer_size(READ_BUFFER)
        .max_message_size(Some(limits.websocket_max_message_size))
        .max_frame_size(Some(limits.websocket_max_message_size));
    let mut socket = WebSocketStream::from_raw_socket(
        Watched::new(TokioIo::new(upgraded)),
        Role::Server,
        Some(config),
    )
    .await;

    // Issue 1557: the library's buffers grow to the largest message each
    // way and stay so for as long as it is used. `settle` is when they are
    // due to be replaced, and `taken` counts what the library has handed
    // over, which says whether any of what it has read is still in them.

    let mut settle: Option<tokio::time::Instant> = None;
    let mut taken = 0;

    let mut closing = Closing::default();

    // A frame from the worker may be part read when the client or a timer
    // is ready first, and is gone on with at the next wait.

    let mut reading = frame::Reading::default();
    let mut pieces = frame::Pieces::default();
    let mut intact = true;
    let mut last_activity = Instant::now();
    let mut ping = tokio::time::interval(limits.websocket_ping_interval);
    ping.tick().await;

    while !closing.complete() {
        // Once a side has begun closing, only the rest of the handshake is
        // awaited, and not for ever.

        let wait = if closing.winding_down() {
            limits.response_idle_timeout
        } else {
            limits.websocket_idle_timeout
        };
        let step = tokio::time::timeout(wait, async {
            tokio::select! {
                incoming = socket.next(), if !closing.stream_done => Step::Client(incoming),
                next = reading.frame(&mut reader), if !closing.worker_closed => Step::Worker(next),
                _ = ping.tick() => Step::Ping,
                () = until(settle), if settle.is_some() => Step::Settle,
            }
        })
        .await;

        match step {
            Err(_) if closing.winding_down() => {
                // The other side never finished closing: give up on the link.

                intact = false;
                break;
            }
            Err(_) => {
                // Nothing from the client for the idle timeout.

                closing.ended("edge", 1001);
                closing.told_client |= close_client(&mut socket, 1001, "idle").await.is_ok();

                if !closing.told_worker {
                    closing.told_worker = send_close(&mut writer, 1001, "idle").await.is_ok();
                }

                last_activity = Instant::now();
            }
            Ok(Step::Ping) => {
                if last_activity.elapsed() >= limits.websocket_ping_interval
                    && !closing.winding_down()
                    && socket.send(Message::Ping(Bytes::new())).await.is_err()
                {
                    closing.ended("client", 1006);
                    closing.stream_done = true;
                }
            }
            Ok(Step::Settle) => {
                settle = None;

                if closing.winding_down() {
                    continue;
                }

                // A message still arriving is waited for. Nothing is left
                // to send once the flush is done, and a new WebSocket over
                // the same connection goes on where this one was.

                if socket.get_ref().frames.settled(taken) && socket.flush().await.is_ok() {
                    socket = WebSocketStream::from_raw_socket(
                        socket.into_inner(),
                        Role::Server,
                        Some(config),
                    )
                    .await;
                    crate::heap::give_back();
                } else {
                    settle = Some(tokio::time::Instant::now() + SETTLE);
                }
            }
            Ok(Step::Client(incoming)) => {
                last_activity = Instant::now();
                taken += u64::from(matches!(incoming, Some(Ok(_))));
                let outcome = client_step(incoming, &mut socket, &mut writer, &mut closing).await;

                match outcome {
                    Ok(Some(relayed)) => {
                        if relayed > READ_BUFFER as u64 {
                            settle = Some(tokio::time::Instant::now() + SETTLE);
                        }

                        if let Some(counted) = &counted {
                            counted.received(relayed);
                        }
                    }
                    Ok(None) => {}
                    Err(()) => {
                        intact = false;
                        break;
                    }
                }
            }
            Ok(Step::Worker(next)) => match next {
                Ok(Some(next)) if next.kind == kind::MESSAGE => {
                    // A message larger than one frame carries comes in
                    // pieces, and goes on once whole.

                    let Some((flags, payload)) = pieces.take(next) else {
                        continue;
                    };

                    let size = payload.len() as u64;

                    let message = if flags & flag::TEXT != 0 {
                        match std::str::from_utf8(&payload) {
                            Ok(text) => Message::Text(text.into()),
                            Err(_) => Message::Binary(payload),
                        }
                    } else {
                        Message::Binary(payload)
                    };

                    if closing.stream_done {
                        continue;
                    }

                    if size > READ_BUFFER as u64 {
                        settle = Some(tokio::time::Instant::now() + SETTLE);
                    }

                    if socket.send(message).await.is_ok() {
                        if let Some(counted) = &counted {
                            counted.sent(size);
                        }
                    } else {
                        // The client is gone; the worker learns by CLOSE.

                        closing.ended("client", 1006);
                        closing.stream_done = true;

                        if !closing.told_worker {
                            closing.told_worker =
                                send_close(&mut writer, 1006, "the client went away")
                                    .await
                                    .is_ok();
                        }
                    }
                }
                Ok(Some(next)) if next.kind == kind::CLOSE => {
                    // The application closed: pass it on, answer the worker
                    // with the edge's own CLOSE, and let the client's echo
                    // end its stream.

                    let close = pb::Close::decode(next.payload).unwrap_or_default();
                    let code = u16::try_from(close.code).unwrap_or(1000);

                    // A worker on its way to stopping closes its sockets
                    // itself, which is Muru's doing, not the application's.

                    if close.draining {
                        closing.ended_as("edge", code, "drained");
                    } else {
                        closing.ended("application", code);
                    }

                    closing.worker_closed = true;

                    if !closing.told_client && !closing.stream_done {
                        closing.told_client = true;
                        let _ = close_client(&mut socket, code, &close.reason).await;
                    }

                    if !closing.told_worker {
                        if send_close(&mut writer, code, &close.reason).await.is_err() {
                            intact = false;
                            break;
                        }

                        closing.told_worker = true;
                    }
                }
                Ok(Some(next)) => {
                    tracing::warn!(kind = next.kind, "unexpected frame on a WebSocket link");
                    closing.ended("edge", 1011);
                    intact = false;
                    break;
                }
                Ok(None) | Err(_) => {
                    let _ = close_client(&mut socket, 1011, "the worker went away").await;
                    closing.ended("application", 1011);
                    intact = false;
                    break;
                }
            },
        }
    }

    // A socket that ended in order leaves the link idle for the next
    // request; one that broke off takes its connection with it.

    let intact = intact && closing.complete();

    // Dropping a socket with bytes unread resets the connection, and a reset
    // discards the close frame queued before it at the client. What the
    // client is still sending is read away first, until its own close
    // frame has arrived, it hangs up or the time allowed for the handshake
    // is up.

    if closing.drain_client {
        drain(socket.get_mut(), limits.response_idle_timeout).await;
    }

    let _ = socket.close(None).await;
    back.give_writer(intact.then_some(writer));
    back.give_reader(intact.then_some(reader));

    if let Some(counted) = counted {
        let (by, code, close) = closing.first.unwrap_or(("edge", 1006, "abnormal"));
        counted.close_as(by, code, close);
    }
}

/// Handle one item from the client's stream: a message to relay, a close
/// frame, a protocol failure or the end of the stream. Returns the bytes
/// of a message relayed, or Err when the link writer failed.
async fn client_step<S>(
    incoming: Option<Result<Message, WsError>>,
    socket: &mut WebSocketStream<S>,
    writer: &mut Writer,
    closing: &mut Closing,
) -> Result<Option<u64>, ()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    // Tell the worker the client has gone, once.

    async fn tell_worker(
        writer: &mut Writer,
        closing: &mut Closing,
        code: u16,
        reason: &str,
    ) -> Result<(), ()> {
        if closing.told_worker {
            return Ok(());
        }

        closing.told_worker = true;
        send_close(writer, code, reason).await.map_err(|_| ())
    }

    match incoming {
        Some(Ok(Message::Text(text))) => {
            let payload = Bytes::from(text.as_str().to_owned());
            let size = payload.len() as u64;

            if closing.told_worker {
                return Ok(None);
            }

            frame::write_message(writer, flag::TEXT, payload)
                .await
                .map_err(|_| ())?;
            Ok(Some(size))
        }
        Some(Ok(Message::Binary(data))) => {
            let size = data.len() as u64;

            if closing.told_worker {
                return Ok(None);
            }

            frame::write_message(writer, 0, data)
                .await
                .map_err(|_| ())?;
            Ok(Some(size))
        }
        Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {
            // tungstenite queues the pong itself; flushing sends it now.

            let _ = socket.flush().await;
            Ok(None)
        }
        Some(Ok(Message::Close(close))) => {
            // tungstenite queues the reply itself; the stream ends once it
            // has been flushed and read to its end.

            let (code, reason) = close
                .map(|close| (u16::from(close.code), close.reason.to_string()))
                .unwrap_or((1005, String::new()));
            let _ = socket.flush().await;
            closing.ended("client", code);
            closing.told_client = true;
            tell_worker(writer, closing, code, &reason).await?;
            Ok(None)
        }
        Some(Err(WsError::Capacity(_))) => {
            // Section 4.18: a message over the limit is 1009. The stream has
            // ended at the frame layer with the message still arriving.

            let _ = close_client(socket, 1009, "message too large").await;
            closing.ended("edge", 1009);
            closing.told_client = true;
            closing.stream_done = true;
            closing.drain_client = true;
            tell_worker(writer, closing, 1009, "message too large").await?;
            Ok(None)
        }
        Some(Err(WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake))) => {
            // Gone without a close frame: 1006 to the application.

            closing.ended("client", 1006);
            closing.stream_done = true;
            tell_worker(writer, closing, 1006, "the client went away").await?;
            Ok(None)
        }
        Some(Err(WsError::Protocol(error))) => {
            // A protocol failure: close with 1002 and end the stream.

            let reason = error.to_string();
            let _ = close_client(socket, 1002, &reason).await;
            closing.ended("edge", 1002);
            closing.told_client = true;
            closing.stream_done = true;
            closing.drain_client = true;
            tell_worker(writer, closing, 1002, &reason).await?;
            Ok(None)
        }
        Some(Err(WsError::Utf8(_))) => {
            let _ = close_client(socket, 1007, "invalid UTF-8").await;
            closing.ended("edge", 1007);
            closing.told_client = true;
            closing.stream_done = true;
            closing.drain_client = true;
            tell_worker(writer, closing, 1007, "invalid UTF-8").await?;
            Ok(None)
        }
        Some(Err(_)) | None => {
            // The stream has ended, in order after a close or not.

            closing.ended("client", 1006);
            closing.stream_done = true;
            tell_worker(writer, closing, 1006, "the client went away").await?;
            Ok(None)
        }
    }
}

enum Step {
    Client(Option<Result<Message, WsError>>),
    Worker(std::io::Result<Option<frame::Frame>>),
    Ping,
    Settle,
}

/// Wait until `at`, or for ever without one.
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn send_close(writer: &mut Writer, code: u16, reason: &str) -> std::io::Result<()> {
    let close = pb::Close {
        code: u32::from(code),
        reason: reason.to_owned(),
        draining: false,
    };
    frame::write(writer, kind::CLOSE, 0, close.encode_to_vec().into()).await
}

async fn close_client<S>(
    socket: &mut WebSocketStream<S>,
    code: u16,
    reason: &str,
) -> Result<(), WsError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: reason.to_owned().into(),
    };
    socket.close(Some(frame)).await
}

/// Read and discard what the client still sends, until its close frame
/// has arrived, it hangs up or `wait` has passed, so that the socket can
/// be dropped without a reset.
async fn drain<S>(stream: &mut Watched<S>, wait: Duration)
where
    S: AsyncRead + Unpin,
{
    // On the heap, since an array here would be part of the relay's task for
    // as long as the WebSocket is open (issue 1553).

    let mut scratch = vec![0u8; 16 * 1024];
    let deadline = tokio::time::Instant::now() + wait;

    while !stream.frames.closed {
        match tokio::time::timeout_at(deadline, stream.read(&mut scratch)).await {
            Ok(Ok(read)) if read > 0 => {}
            _ => break,
        }
    }
}

/// The client's connection, with the frames that arrive on it followed as
/// they are read, so that the edge knows when the client's close frame has
/// arrived after the WebSocket layer has stopped reading messages.
struct Watched<S> {
    inner: S,
    frames: Frames,
}

impl<S> Watched<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            frames: Frames::default(),
        }
    }
}

impl<S> AsyncRead for Watched<S>
where
    S: AsyncRead + Unpin,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let this = &mut *self;
        let read = Pin::new(&mut this.inner).poll_read(context, buffer);

        if matches!(read, Poll::Ready(Ok(()))) {
            this.frames.follow(&buffer.filled()[before..]);
        }

        read
    }
}

impl<S> AsyncWrite for Watched<S>
where
    S: AsyncWrite + Unpin,
{
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, data)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

/// Where the bytes read from a client stand in its stream of WebSocket
/// frames (RFC 6455 section 5.2): only the headers are looked at, and a
/// payload is counted past.
#[derive(Default)]
struct Frames {
    /// The bytes of the header being read.
    header: [u8; 14],
    /// How many of them have arrived.
    have: usize,
    /// The bytes of the payload being read that are still to come.
    payload: u64,
    /// The opcode of the frame being read.
    opcode: u8,
    /// The frame being read ends its message.
    last: bool,
    /// A message has begun and its last frame has not arrived.
    unfinished: bool,
    /// How many messages have arrived whole, control frames among them.
    messages: u64,
    /// A whole close frame has arrived; nothing after it is looked at.
    closed: bool,
}

impl Frames {
    /// The opcode of a close frame.
    const CLOSE: u8 = 0x8;

    /// Whether the stream stands between two messages, with `taken` of
    /// them handed over by the WebSocket layer: then that layer holds
    /// nothing of what it has read.
    fn settled(&self, taken: u64) -> bool {
        self.have == 0 && self.payload == 0 && !self.unfinished && self.messages == taken
    }

    fn follow(&mut self, mut data: &[u8]) {
        while !self.closed && !data.is_empty() {
            if self.payload > 0 {
                let skip = usize::try_from(self.payload)
                    .unwrap_or(usize::MAX)
                    .min(data.len());
                data = &data[skip..];
                self.payload -= skip as u64;
            } else {
                self.header[self.have] = data[0];
                self.have += 1;
                data = &data[1..];

                let Some(length) = self.length() else {
                    continue;
                };

                self.opcode = self.header[0] & 0x0f;
                self.last = self.header[0] & 0x80 != 0;
                self.payload = length;
                self.have = 0;
            }

            // The frame has ended. A control frame may come between the
            // frames of a message and is a message of its own.

            if self.payload == 0 && self.have == 0 {
                self.messages += u64::from(self.last);
                self.closed = self.opcode == Self::CLOSE;

                if self.opcode < Self::CLOSE {
                    self.unfinished = !self.last;
                }
            }
        }
    }

    /// The length of the payload, once the whole header has arrived.
    fn length(&self) -> Option<u64> {
        if self.have < 2 {
            return None;
        }

        let masked = self.header[1] & 0x80 != 0;
        let short = self.header[1] & 0x7f;

        let extended = match short {
            126 => 2,
            127 => 8,
            _ => 0,
        };

        if self.have < 2 + extended + if masked { 4 } else { 0 } {
            return None;
        }

        Some(match short {
            126 => u64::from(u16::from_be_bytes([self.header[2], self.header[3]])),
            127 => {
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&self.header[2..10]);
                u64::from_be_bytes(bytes)
            }
            short => u64::from(short),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn drain_reads_to_the_end_of_the_stream() {
        // One frame of 100,000 bytes that never ends in a close frame.

        let (mut client, server) = tokio::io::duplex(1024);
        let mut server = Watched::new(server);
        let sender = tokio::spawn(async move {
            let mut data = vec![0x82, 127];
            data.extend_from_slice(&100_000u64.to_be_bytes());
            data.resize(data.len() + 100_000, 0);
            tokio::io::AsyncWriteExt::write_all(&mut client, &data)
                .await
                .unwrap();
        });

        drain(&mut server, Duration::from_secs(5)).await;
        sender.await.unwrap();
        assert!(!server.frames.closed);
    }

    #[tokio::test]
    async fn drain_gives_up_when_the_time_is_up() {
        let (_client, server) = tokio::io::duplex(1024);
        drain(&mut Watched::new(server), Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn drain_stops_at_the_close_frame_of_a_client_that_stays() {
        // Issue 1187: the rest of a masked message, a ping and then the
        // client's close frame, with the connection left open after it.

        let (mut client, server) = tokio::io::duplex(1024);
        let mut server = Watched::new(server);
        let mut data = vec![0x81, 0x80 | 126, 0x75, 0x30, 1, 2, 3, 4];
        data.resize(data.len() + 30_000, 0x88);
        data.extend_from_slice(&[0x89, 0x80, 1, 2, 3, 4]);
        data.extend_from_slice(&[0x88, 0x82, 1, 2, 3, 4, 0x03, 0xf1]);

        let sender = tokio::spawn(async move {
            tokio::io::AsyncWriteExt::write_all(&mut client, &data)
                .await
                .unwrap();
            client
        });

        let started = Instant::now();
        drain(&mut server, Duration::from_secs(30)).await;
        assert!(server.frames.closed);
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(sender.await.unwrap());
    }

    #[test]
    fn frames_are_followed_a_byte_at_a_time() {
        let mut frames = Frames::default();
        let mut data = vec![0x82, 0x80 | 127];
        data.extend_from_slice(&70_000u64.to_be_bytes());
        data.extend_from_slice(&[9, 9, 9, 9]);
        data.resize(data.len() + 70_000, 0x88);
        data.extend_from_slice(&[0x88, 0x80, 1, 2, 3, 4]);

        for (at, byte) in data.iter().enumerate() {
            assert!(!frames.closed, "closed at byte {at}");
            frames.follow(std::slice::from_ref(byte));
        }

        assert!(frames.closed);
    }

    #[test]
    fn a_stream_is_settled_between_messages_that_have_been_taken() {
        let mut frames = Frames::default();
        assert!(frames.settled(0));

        // A whole message of two bytes, before and after it is taken.

        frames.follow(&[0x82, 0x82, 1, 2, 3, 4, 9, 9]);
        assert!(!frames.settled(0));
        assert!(frames.settled(1));

        // Part of a header, and then of a payload.

        frames.follow(&[0x82]);
        assert!(!frames.settled(1));
        frames.follow(&[0x82, 1, 2, 3, 4, 9]);
        assert!(!frames.settled(1));
        frames.follow(&[9]);
        assert!(frames.settled(2));

        // A message in two fragments, with a ping between them.

        frames.follow(&[0x01, 0x81, 1, 2, 3, 4, 9]);
        assert!(!frames.settled(2));
        frames.follow(&[0x89, 0x80, 1, 2, 3, 4]);
        assert!(!frames.settled(3));
        frames.follow(&[0x80, 0x81, 1, 2, 3, 4, 9]);
        assert!(!frames.settled(3));
        assert!(frames.settled(4));
    }

    #[test]
    fn an_http2_upgrade_gets_a_fresh_key_and_the_accept_it_needs() {
        let mut headers = http::HeaderMap::new();
        headers.insert("sec-websocket-protocol", HeaderValue::from_static("chat"));
        let accept = http1_handshake(&mut headers);

        assert_eq!(headers[UPGRADE], "websocket");
        assert_eq!(headers[CONNECTION], "Upgrade");
        assert_eq!(headers["sec-websocket-protocol"], "chat");

        // The key is sixteen random bytes in base64, and the accept is the
        // one RFC 6455 derives from it; another handshake has another key.

        let key = headers[http::header::SEC_WEBSOCKET_KEY]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(key.len(), 24);
        assert_eq!(
            accept,
            tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes())
        );

        let mut again = http::HeaderMap::new();
        http1_handshake(&mut again);
        assert_ne!(again[http::header::SEC_WEBSOCKET_KEY], key.as_str());
    }
}
