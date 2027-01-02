//! The buffered reader of a link connection (design specification section
//! 5.2): one with a buffer only while there is something in it.

use std::cell::RefCell;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncBufRead, AsyncRead, ReadBuf};

use crate::descriptors::FdReader;
use crate::frame::READ_BUFFER;

/// The buffers a thread keeps to hand. A connection has one from a read to
/// the use of what was read, which seldom spans a wait, so that a thread
/// seldom needs more than one.
const SPARES: usize = 4;

thread_local! {
    static SPARE: RefCell<Vec<Box<[u8]>>> = const { RefCell::new(Vec::new()) };
}

/// A buffer to read into.
fn take() -> Box<[u8]> {
    SPARE
        .try_with(|spares| spares.borrow_mut().pop())
        .ok()
        .flatten()
        .unwrap_or_else(|| vec![0; READ_BUFFER].into_boxed_slice())
}

/// Give a buffer back, for whatever this thread reads next.
fn give_back(buffer: Box<[u8]>) {
    // A thread that is ending has no spares, and the buffer is freed.

    let _ = SPARE.try_with(|spares| {
        let mut spares = spares.borrow_mut();

        if spares.len() < SPARES {
            spares.push(buffer);
        }
    });
}

/// Reads a link connection through a buffer of [`READ_BUFFER`] bytes, as
/// tokio's `BufReader` does, which it takes as it reads and gives back once
/// all of it has been used (issue 1561). A connection is quiet for most of
/// its life: idle in a pool, waiting for an application, or an event
/// stream or a WebSocket between two messages.
#[derive(Debug)]
pub struct LinkReader<R = FdReader> {
    inner: R,
    /// Held while some of it is still to be used.
    buffer: Option<Box<[u8]>>,
    /// What of the buffer is still to be used.
    from: usize,
    to: usize,
}

impl<R> LinkReader<R> {
    /// Read from `inner`.
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            buffer: None,
            from: 0,
            to: 0,
        }
    }

    /// What is read from.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }
}

impl<R> Drop for LinkReader<R> {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            give_back(buffer);
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncBufRead for LinkReader<R> {
    fn poll_fill_buf(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();

        if this.buffer.is_none() {
            let mut buffer = take();
            let mut space = ReadBuf::new(&mut buffer);
            let read = Pin::new(&mut this.inner).poll_read(context, &mut space);
            let length = space.filled().len();

            if length == 0 {
                give_back(buffer);
                ready!(read)?;
                return Poll::Ready(Ok(&[]));
            }

            this.buffer = Some(buffer);
            this.from = 0;
            this.to = length;
        }

        let buffer = this.buffer.as_deref().unwrap_or_default();
        Poll::Ready(Ok(&buffer[this.from..this.to]))
    }

    fn consume(self: Pin<&mut Self>, amount: usize) {
        let this = self.get_mut();
        this.from = this.to.min(this.from + amount);

        if this.from == this.to
            && let Some(buffer) = this.buffer.take()
        {
            give_back(buffer);
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for LinkReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        into: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // What asks for more than the buffer holds is read straight into
        // where it is wanted.

        if self.buffer.is_none() && into.remaining() >= READ_BUFFER {
            return Pin::new(&mut self.inner).poll_read(context, into);
        }

        let available = ready!(self.as_mut().poll_fill_buf(context))?;
        let count = available.len().min(into.remaining());
        into.put_slice(&available[..count]);
        self.consume(count);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    fn spares() -> usize {
        SPARE.with_borrow(Vec::len)
    }

    #[tokio::test]
    async fn a_reader_has_a_buffer_only_while_there_is_something_in_it() {
        let (mut far, near) = tokio::io::duplex(64 * 1024);
        let mut reader = LinkReader::new(near);
        assert!(reader.buffer.is_none());

        // A wait for something to arrive needs none.

        {
            let mut waiting = std::pin::pin!(reader.fill_buf());
            let waker = std::task::Waker::noop();
            let mut context = Context::from_waker(waker);
            assert!(waiting.as_mut().poll(&mut context).is_pending());
        }

        assert!(reader.buffer.is_none());
        assert_eq!(spares(), 1);

        far.write_all(b"a header and the rest").await.unwrap();
        let mut header = [0; 8];
        reader.read_exact(&mut header).await.unwrap();
        assert_eq!(&header, b"a header");
        assert!(reader.buffer.is_some());
        assert_eq!(spares(), 0);

        let mut rest = [0; 13];
        reader.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b" and the rest");
        assert!(reader.buffer.is_none());
        assert_eq!(spares(), 1);

        // One dropped with something in it gives its buffer back as well.

        far.write_all(b"unread").await.unwrap();
        assert_eq!(reader.fill_buf().await.unwrap(), b"unread");
        drop(reader);
        assert_eq!(spares(), 1);
    }

    #[tokio::test]
    async fn what_is_read_is_what_was_written_however_it_is_divided() {
        let sent: Vec<u8> = (0..200_000_u32).map(|at| (at % 251) as u8).collect();
        let (mut far, near) = tokio::io::duplex(3 * READ_BUFFER);
        let mut reader = LinkReader::new(near);
        let written = sent.clone();

        let writer = tokio::spawn(async move {
            for piece in written.chunks(5_003) {
                far.write_all(piece).await.unwrap();
            }
        });

        let mut received = Vec::new();

        for size in [1, 6, 700, READ_BUFFER - 1, READ_BUFFER, 40_000]
            .into_iter()
            .cycle()
        {
            let mut piece = vec![0; size];
            let count = reader.read(&mut piece).await.unwrap();

            if count == 0 {
                break;
            }

            received.extend_from_slice(&piece[..count]);

            let available = reader.fill_buf().await.unwrap();
            let used = available.len().min(3);
            received.extend_from_slice(&available[..used]);
            reader.consume(used);
        }

        writer.await.unwrap();
        assert_eq!(received, sent);
        assert!(reader.fill_buf().await.unwrap().is_empty());
        assert!(reader.buffer.is_none());
    }
}
