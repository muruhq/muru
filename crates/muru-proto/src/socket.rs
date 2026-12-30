//! The worker link's socket (design specification section 5.1), watched
//! for no more than each half waits for.
//!
//! A Unix stream socket says that it can be written to each time the
//! other side has read from it, not only when a write has had to wait. A
//! socket watched for both would so wake each side of the link once for
//! every message it has sent, with nothing to do. So the link's is
//! watched for what arrives, and for room to write only once a write has
//! found none, which a small request or response never does.

use std::io::{self, IoSlice, Write as _};
use std::net::Shutdown;
use std::os::fd::{AsFd as _, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncWrite, Interest};
use tokio::task::coop;

use crate::descriptors::FdReader;

/// How many writes in a row go without a wait before the socket is no
/// longer watched for room. A large body's writer waits again and again,
/// and is not made to start watching anew each time; and a connection
/// kept open for small requests after one is soon quiet again.
const UNWATCH_AFTER: u8 = 8;

/// Take the two halves of a connected link apart. As with tokio's own,
/// the socket is closed once both are gone, and the other side reads the
/// end of the stream once the writer is.
pub fn split(stream: tokio::net::UnixStream) -> io::Result<(FdReader, LinkWriter)> {
    let stream = Arc::new(watch(stream.into_std()?, Interest::READABLE)?);

    Ok((
        FdReader::new(Arc::clone(&stream)),
        LinkWriter {
            stream,
            room: None,
            unwaited: 0,
            ended: false,
        },
    ))
}

/// Watch a socket for one thing.
fn watch<S: Socket>(socket: S, interest: Interest) -> io::Result<AsyncFd<S>> {
    // SAFETY: the socket is one of the types that own their descriptor and
    // give the same one until they are dropped, which is with the AsyncFd
    // it is moved into here.

    unsafe { AsyncFd::register_with_interest(socket, interest) }.map_err(io::Error::from)
}

/// What owns the descriptor it gives, and gives no other.
trait Socket: AsRawFd {}

impl Socket for UnixStream {}
impl Socket for OwnedFd {}

/// The write half of a link.
#[derive(Debug)]
pub struct LinkWriter {
    stream: Arc<AsyncFd<UnixStream>>,
    /// The socket watched for room to write, under a descriptor of its
    /// own, while writes have had to wait.
    room: Option<AsyncFd<OwnedFd>>,
    unwaited: u8,
    ended: bool,
}

impl LinkWriter {
    /// Write with `send`, which is given the socket and tried again once
    /// there is room for as long as it says there is none.
    pub(crate) fn poll_send(
        &mut self,
        cx: &mut Context<'_>,
        mut send: impl FnMut(&UnixStream) -> io::Result<usize>,
    ) -> Poll<io::Result<usize>> {
        // A write that does not wait still takes its turn, so that a task
        // which writes to a quick reader lets others run.

        let turn = ready!(coop::poll_proceed(cx));

        loop {
            match send(self.stream.get_ref()) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.unwaited = 0;

                    if self.room.is_none() {
                        let socket = self.stream.get_ref().as_fd().try_clone_to_owned()?;
                        self.room = Some(watch(socket, Interest::WRITABLE)?);
                    }

                    let Some(room) = &self.room else { continue };

                    // What it was last told may be out of date, and is
                    // tried once more before it is waited on: only a
                    // write that finds no room after it says otherwise.

                    let mut told = ready!(room.poll_write_ready(cx))?;

                    match send(self.stream.get_ref()) {
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            told.clear_ready();
                        }
                        sent => {
                            turn.made_progress();
                            return Poll::Ready(sent);
                        }
                    }
                }
                sent => {
                    turn.made_progress();

                    if self.room.is_some() {
                        self.unwaited += 1;

                        if self.unwaited >= UNWATCH_AFTER {
                            self.room = None;
                            self.unwaited = 0;
                        }
                    }

                    return Poll::Ready(sent);
                }
            }
        }
    }
}

impl AsyncWrite for LinkWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut()
            .poll_send(cx, |mut stream| stream.write(data))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.get_mut()
            .poll_send(cx, |mut stream| stream.write_vectored(data))
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let ended = self.stream.get_ref().shutdown(Shutdown::Write);

        if ended.is_ok() {
            self.ended = true;
        }

        Poll::Ready(ended)
    }
}

impl Drop for LinkWriter {
    fn drop(&mut self) {
        if !self.ended {
            let _ = self.stream.get_ref().shutdown(Shutdown::Write);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// Two links joined to each other, taken apart.
    fn pair() -> ((FdReader, LinkWriter), (FdReader, LinkWriter)) {
        let (left, right) = tokio::net::UnixStream::pair().unwrap();
        (split(left).unwrap(), split(right).unwrap())
    }

    #[tokio::test]
    async fn a_small_write_never_watches_for_room() {
        let ((_near, mut writer), (mut reader, _far)) = pair();

        for _ in 0..100 {
            writer.write_all(b"a request").await.unwrap();
            let mut read = [0u8; 9];
            reader.read_exact(&mut read).await.unwrap();
            assert_eq!(&read, b"a request");
            assert!(writer.room.is_none());
        }
    }

    #[tokio::test]
    async fn a_write_that_finds_no_room_waits_for_it_and_then_stops_watching() {
        let ((_near, mut writer), (mut reader, _far)) = pair();
        let body: Vec<u8> = (0..4_000_000u32).map(|index| index as u8).collect();
        let sent = body.clone();

        let writing = tokio::spawn(async move {
            writer.write_all(&sent).await.unwrap();
            writer
        });

        let mut read = vec![0u8; body.len()];
        reader.read_exact(&mut read).await.unwrap();
        assert!(read == body);
        let mut writer = writing.await.unwrap();
        assert!(writer.room.is_some());

        for _ in 0..UNWATCH_AFTER {
            writer.write_all(b"small").await.unwrap();
        }

        assert!(writer.room.is_none());
    }

    #[tokio::test]
    async fn a_writer_that_waits_is_told_when_the_reader_has_gone() {
        let ((_near, mut writer), far) = pair();
        let writing = tokio::spawn(async move { writer.write_all(&vec![0u8; 4_000_000]).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(far);
        let error = writing.await.unwrap().unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
        ));
    }

    #[tokio::test]
    async fn the_other_side_reads_the_end_once_the_writer_is_gone_or_shut_down() {
        for shut_down in [false, true] {
            let ((mut near, mut writer), (mut reader, mut far)) = pair();
            writer.write_all(b"last").await.unwrap();

            if shut_down {
                writer.shutdown().await.unwrap();
            }

            drop(writer);
            let mut text = String::new();
            reader.read_to_string(&mut text).await.unwrap();
            assert_eq!(text, "last");

            // The other direction is still open.

            far.write_all(b"answer").await.unwrap();
            drop(far);
            text.clear();
            near.read_to_string(&mut text).await.unwrap();
            assert_eq!(text, "answer");
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_read_that_took_all_there_was_leaves_the_next_to_wait() {
        let ((_near, mut writer), (mut reader, _far)) = pair();
        writer.write_all(b"one").await.unwrap();
        let mut read = [0u8; 64];
        assert_eq!(reader.read(&mut read).await.unwrap(), 3);
        let mut context = Context::from_waker(Waker::noop());
        assert!(reader.watched().poll_read_ready(&mut context).is_pending());

        writer.write_all(b"three").await.unwrap();
        assert_eq!(reader.read(&mut read).await.unwrap(), 5);
    }
}
