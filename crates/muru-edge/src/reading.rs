//! When a request's first byte arrived on its connection (section 11.1,
//! ADR 0140).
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

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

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
}

impl Mark {
    /// The mark of a connection ready for its first request.
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            read_at: AtomicU64::new(0),
            wrote: AtomicBool::new(true),
        }
    }

    /// Bytes were read from the client.
    fn read(&self) {
        if self.wrote.swap(false, Ordering::Relaxed) {
            let nanos = u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX - 1);
            self.read_at.store(nanos + 1, Ordering::Relaxed);
        }
    }

    /// Bytes were written to the client: what was read before them was
    /// not the next request's.
    fn wrote(&self) {
        if !self.wrote.load(Ordering::Relaxed) {
            self.wrote.store(true, Ordering::Relaxed);
            self.read_at.store(0, Ordering::Relaxed);
        }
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

/// A client's connection whose reads and writes are noted in a mark.
pub struct Marked<S> {
    inner: S,
    mark: Arc<Mark>,
}

impl<S> Marked<S> {
    /// `inner`, with what is read from it and written to it noted in
    /// `mark`.
    pub fn new(inner: S, mark: Arc<Mark>) -> Self {
        Self { inner, mark }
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

        if matches!(wrote, Poll::Ready(Ok(count)) if count > 0) {
            this.mark.wrote();
        }

        wrote
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        let this = &mut *self;
        let wrote = Pin::new(&mut this.inner).poll_write_vectored(context, data);

        if matches!(wrote, Poll::Ready(Ok(count)) if count > 0) {
            this.mark.wrote();
        }

        wrote
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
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

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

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
