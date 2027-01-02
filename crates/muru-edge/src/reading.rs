//! What the edge takes from reading a request's head: when its first
//! byte arrived on its connection (section 11.1, ADR 0140), and whether
//! it is larger than the listener accepts (section 4.6).
//!
//! hyper hands a request over once it has parsed its head, and does not
//! say when the head began to arrive. The connection's stream is wrapped
//! here to note it: the first read that returns bytes after the edge
//! last wrote to the client, or the first on the connection, is taken to
//! be the start of the next request. That holds for HTTP/1.x, where a
//! connection carries one request at a time and the edge writes the
//! response to one before it reads the next. It does not hold for
//! HTTP/2, whose requests share the connection's reads, so the service
//! asks only for a request of HTTP/1.x.
//!
//! A request pipelined behind another was read with it, before the
//! edge wrote the first one's response: no read follows that write, and
//! it has no first byte time. A read while a request's body arrives,
//! after a 100 Continue, sets the mark too, and the response's writes
//! clear it again, so it is never taken for the next request's.

use std::os::fd::RawFd;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::header::{CONNECTION, HeaderValue};
use http::{Request, Response, StatusCode, Version};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The bytes of a request's head as HTTP/1.x writes it: the request
/// line, a line for each header and the empty line. What the parser drops,
/// such as spaces around a value, is not counted.
fn head_size<B>(request: &Request<B>) -> usize {
    let uri = request.uri();
    let origin = uri.scheme_str().map_or(0, |scheme| scheme.len() + 3)
        + uri
            .authority()
            .map_or(0, |authority| authority.as_str().len());
    let target = origin
        + uri
            .path_and_query()
            .map_or(0, |target| target.as_str().len());
    let headers: usize = request
        .headers()
        .iter()
        .map(|(name, value)| name.as_str().len() + value.len() + ": \r\n".len())
        .sum();

    request.method().as_str().len() + target + "  HTTP/1.1\r\n".len() + headers + "\r\n".len()
}

/// Whether a request of HTTP/1.x has a head larger than `max_header_bytes`
/// (issue 1470).
///
/// hyper is given the limit too, and refuses a head that is still
/// incomplete when that much of it has been read. It does not measure a
/// head that one read completes, which can be larger by as much as its
/// buffer has room for, so the edge measures every head it is handed.
/// HTTP/2 holds its header lists to the limit itself.
pub fn head_too_large<B>(request: &Request<B>, max_header_bytes: usize) -> bool {
    request.version() < Version::HTTP_2 && head_size(request) > max_header_bytes
}

/// The answer to a head that is too large, the same as the parser's own:
/// a 431 with no body, after which the connection closes.
pub fn refuse_head<B: Default>() -> Response<B> {
    let mut response = Response::new(B::default());
    *response.status_mut() = StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE;
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response
}

/// When the bytes of a connection's next request began to arrive.
#[derive(Debug)]
pub struct Mark {
    /// What the times are counted from.
    epoch: Instant,
    /// Nanoseconds from the epoch to the read, plus one; 0 for none.
    read_at: AtomicU64,
    /// The edge has written to the client since the last read that was
    /// marked, or nothing was read yet: the next read starts a request.
    wrote: AtomicBool,
    /// The connection speaks HTTP/2.
    http2: AtomicBool,
    /// The last write had to wait for the client.
    blocked: AtomicBool,
    /// How many writes there have been, to tell whether there are more.
    writes: AtomicU64,
}

impl Mark {
    /// The mark of a connection ready for its first request.
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            read_at: AtomicU64::new(0),
            wrote: AtomicBool::new(true),
            http2: AtomicBool::new(false),
            blocked: AtomicBool::new(false),
            writes: AtomicU64::new(0),
        }
    }

    /// Bytes were read from the client.
    pub(crate) fn read(&self) {
        if self.wrote.swap(false, Ordering::Relaxed) {
            let nanos = u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX - 1);
            self.read_at.store(nanos + 1, Ordering::Relaxed);
        }
    }

    /// Bytes were written to the client: what was read before them was
    /// not the next request's.
    pub(crate) fn wrote(&self) {
        // The connection's own task is the only one that writes.

        let writes = self.writes.load(Ordering::Relaxed);
        self.writes.store(writes.wrapping_add(1), Ordering::Relaxed);

        if !self.wrote.load(Ordering::Relaxed) {
            self.wrote.store(true, Ordering::Relaxed);
            self.read_at.store(0, Ordering::Relaxed);
        }
    }

    /// A write had to wait for the client to take what it was sent, or
    /// no longer does.
    pub(crate) fn blocked_at_write(&self, blocked: bool) {
        if self.blocked.load(Ordering::Relaxed) != blocked {
            self.blocked.store(blocked, Ordering::Relaxed);
        }
    }

    /// Whether there is something to send that the client has not taken.
    pub fn blocked(&self) -> bool {
        self.blocked.load(Ordering::Relaxed)
    }

    /// How many writes there have been.
    pub fn writes(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }

    /// The connection opened with the preface of HTTP/2.
    pub(crate) fn speaks_http2(&self) {
        self.http2.store(true, Ordering::Relaxed);
    }

    /// Whether the connection speaks HTTP/2.
    pub fn is_http2(&self) -> bool {
        self.http2.load(Ordering::Relaxed)
    }

    /// When the head that is now arriving began to, over HTTP/1.x. Over
    /// HTTP/2 a read need not belong to a request.
    pub fn arriving(&self) -> Option<Instant> {
        if self.is_http2() {
            return None;
        }

        let read_at = self.read_at.load(Ordering::Relaxed);
        (read_at > 0).then(|| self.epoch + Duration::from_nanos(read_at - 1))
    }

    /// How long ago the request whose head has just been parsed began to
    /// arrive, when that is known. It is taken once.
    pub fn take(&self) -> Option<Duration> {
        let read_at = self.read_at.swap(0, Ordering::Relaxed);

        (read_at > 0).then(|| {
            self.epoch
                .elapsed()
                .saturating_sub(Duration::from_nanos(read_at - 1))
        })
    }
}

impl Default for Mark {
    fn default() -> Self {
        Self::new()
    }
}

/// How many bytes written to a connected socket the other end has not
/// taken yet: not acknowledged over TCP, not read on a Unix socket. The
/// kernel makes room for more only once a good part of a long queue is
/// gone, so that a slow client goes on taking what it was sent for
/// minutes without one more write. Nothing where that cannot be told.
pub(crate) fn untaken(socket: RawFd) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut count: libc::c_int = 0;

        // SAFETY: TIOCOUTQ, which is SIOCOUTQ for a socket, writes one int
        // to the address it is given, which is that of a local. A
        // descriptor that is none of these gives an error.

        let result = unsafe { libc::ioctl(socket, libc::TIOCOUTQ, &raw mut count) };
        (result == 0).then(|| u32::try_from(count).unwrap_or_default())
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = socket;
        None
    }
}

/// A client's connection whose reads and writes are noted in a mark.
pub struct Marked<S> {
    inner: S,
    mark: Arc<Mark>,
    /// How much of the HTTP/2 preface the connection has opened with,
    /// until it is known whether it does.
    preface: Option<usize>,
}

impl<S> Marked<S> {
    /// `inner`, with what is read from it and written to it noted in
    /// `mark`.
    pub fn new(inner: S, mark: Arc<Mark>) -> Self {
        Self {
            inner,
            mark,
            preface: Some(0),
        }
    }

    /// Look for the HTTP/2 preface in what the connection opens with.
    fn open(&mut self, matched: usize, read: &[u8]) {
        let rest = &crate::HTTP2_PREFACE[matched..];
        let length = read.len().min(rest.len());

        self.preface = if read[..length] != rest[..length] {
            None
        } else if length == rest.len() {
            self.mark.speaks_http2();
            None
        } else {
            Some(matched + length)
        };
    }

    /// Note what came of a write.
    fn note(&self, wrote: &Poll<std::io::Result<usize>>) {
        self.mark.blocked_at_write(wrote.is_pending());

        if matches!(wrote, Poll::Ready(Ok(count)) if *count > 0) {
            self.mark.wrote();
        }
    }
}

impl<S> AsyncRead for Marked<S>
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

        if matches!(read, Poll::Ready(Ok(()))) && buffer.filled().len() > before {
            if let Some(matched) = this.preface {
                this.open(matched, &buffer.filled()[before..]);
            }

            this.mark.read();
        }

        read
    }
}

impl<S> AsyncWrite for Marked<S>
where
    S: AsyncWrite + Unpin,
{
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = &mut *self;
        let wrote = Pin::new(&mut this.inner).poll_write(context, data);

        this.note(&wrote);

        wrote
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        let this = &mut *self;
        let wrote = Pin::new(&mut this.inner).poll_write_vectored(context, data);

        this.note(&wrote);

        wrote
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        let flushed = Pin::new(&mut self.inner).poll_flush(context);
        self.mark.blocked_at_write(flushed.is_pending());
        flushed
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// A head is measured as it is written, whatever the form of its
    /// target, and is refused from one byte over the limit.
    #[test]
    fn a_head_is_measured_as_it_is_written() {
        for (target, host) in [
            ("/a/path?with=query", "example.com"),
            ("http://example.com:8080/a/path", "example.com:8080"),
            ("*", "example.com"),
        ] {
            let written = format!(
                "OPTIONS {target} HTTP/1.1\r\nhost: {host}\r\nx-one: 1\r\nx-one: 22\r\n\r\n"
            );
            let request = Request::builder()
                .method("OPTIONS")
                .uri(target)
                .header("host", host)
                .header("x-one", "1")
                .header("x-one", "22")
                .body(())
                .unwrap();
            assert_eq!(head_size(&request), written.len(), "{target}");
            assert!(!head_too_large(&request, written.len()));
            assert!(head_too_large(&request, written.len() - 1));
        }

        // HTTP/2 has no such head, and a limit of its own.

        let request = Request::builder()
            .version(Version::HTTP_2)
            .uri("https://example.com/")
            .body(())
            .unwrap();
        assert!(!head_too_large(&request, 1));
    }

    /// The first read of a connection, and the first after each write,
    /// starts a request; a read that follows another does not, and a
    /// write clears a mark nobody took.
    #[tokio::test]
    async fn the_first_read_after_a_write_marks_the_start_of_a_request() {
        let (client, server) = tokio::io::duplex(1024);
        let mut client = client;
        let mark = Arc::new(Mark::new());
        let mut server = Marked::new(server, Arc::clone(&mark));
        let mut buffer = [0u8; 4];
        assert_eq!(mark.take(), None, "nothing was read yet");

        // The head arrives in two pieces 30 ms apart: the first marks.

        client.write_all(b"GET ").await.unwrap();
        server.read_exact(&mut buffer).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        client.write_all(b"/ HT").await.unwrap();
        server.read_exact(&mut buffer).await.unwrap();
        let read = mark.take().expect("the first read is marked");
        assert!(read >= Duration::from_millis(30), "{read:?}");
        assert_eq!(mark.take(), None, "it is taken once");

        // A request read with the one before it, ahead of that one's
        // response, has no time of its own.

        server.write_all(b"HTTP").await.unwrap();
        assert_eq!(mark.take(), None);

        // The next read after the response is the next request's.

        client.write_all(b"GET ").await.unwrap();
        server.read_exact(&mut buffer).await.unwrap();
        assert!(mark.take().is_some());

        // A read of a body after a 100 Continue is marked, and the
        // response's write clears it.

        server.write_all(b"100 ").await.unwrap();
        client.write_all(b"body").await.unwrap();
        server.read_exact(&mut buffer).await.unwrap();
        server.write_all(b"HTTP").await.unwrap();
        assert_eq!(mark.take(), None);
    }
}
