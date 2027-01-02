//! What the application has sent and the link has not taken yet (design
//! specification section 5.4): a queue from a request's application to
//! the task that writes its frames, bounded by what it holds in bytes.
//!
//! A piece takes as much of the room as it is long, and a small one a
//! least share of it, so that one measure bounds the bytes and the number
//! of pieces. A piece larger than all of the room goes in once there is
//! nothing else.

use std::sync::Arc;

use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Semaphore, TryAcquireError, mpsc};

use crate::wsgi::Outgoing;

/// How much of a request's output waits for the link at most, in bytes.
/// What a client that is slow to take its response costs the worker is
/// this, the piece being written and the one the application waits with.
const ROOM: u32 = 256 * 1024;

/// What a small item takes of the room at least, so that no more than 32
/// items wait.
const LEAST: u32 = ROOM / 32;

/// How much of the room has to be free before one that found too little
/// goes on. The application is then woken for several pieces at a time
/// and not for each, which is most of what a small piece costs.
const REFILL: u32 = ROOM / 2;

/// How much of the room an item takes.
fn share(item: &Outgoing) -> u32 {
    let length = match item {
        Outgoing::Body(data) | Outgoing::Message { data, .. } => data.len(),
        _ => 0,
    };

    u32::try_from(length).unwrap_or(u32::MAX).clamp(LEAST, ROOM)
}

/// A queue for one request's output.
pub fn channel() -> (Sender, Receiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    let room = Arc::new(Semaphore::new(ROOM as usize));
    let sender = Sender {
        tx,
        room: Arc::clone(&room),
    };
    (sender, Receiver { rx, room })
}

/// The application's end, of which there can be several.
#[derive(Clone, Debug)]
pub struct Sender {
    tx: mpsc::UnboundedSender<(u32, Outgoing)>,
    room: Arc<Semaphore>,
}

impl Sender {
    /// Queue an item if there is room for it now.
    pub fn try_send(&self, item: Outgoing) -> Result<(), TrySendError<Outgoing>> {
        let share = share(&item);

        match self.room.try_acquire_many(share) {
            Ok(room) => room.forget(),
            Err(TryAcquireError::NoPermits) => return Err(TrySendError::Full(item)),
            Err(TryAcquireError::Closed) => return Err(TrySendError::Closed(item)),
        }

        self.tx
            .send((share, item))
            .map_err(|unsent| TrySendError::Closed(unsent.0.1))
    }

    /// Queue an item that there was no room for, once there is room for
    /// more than it, after those that wait already. Fails once the request
    /// is over.
    pub async fn send(&self, item: Outgoing) -> Result<(), Closed> {
        let share = share(&item);
        let wanted = share.max(REFILL);
        let room = self.room.acquire_many(wanted).await.map_err(|_| Closed)?;
        room.forget();

        self.room.add_permits((wanted - share) as usize);

        self.tx.send((share, item)).map_err(|_| Closed)
    }

    /// Queue something the worker itself has to say of the request, room
    /// or not: a client that is slow to take its response must not keep
    /// the edge from hearing it. Fails once the request is over.
    pub fn tell(&self, item: Outgoing) -> Result<(), Closed> {
        self.tx.send((0, item)).map_err(|_| Closed)
    }
}

/// The request is over, and nothing takes its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

/// The link's end.
#[derive(Debug)]
pub struct Receiver {
    rx: mpsc::UnboundedReceiver<(u32, Outgoing)>,
    room: Arc<Semaphore>,
}

impl Receiver {
    /// The next item, whose room is free from now on; none once every
    /// sender is gone. Nothing is lost when this is given up on.
    pub async fn recv(&mut self) -> Option<Outgoing> {
        let (share, item) = self.rx.recv().await?;

        if share > 0 {
            self.room.add_permits(share as usize);
        }

        Some(item)
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.room.close();
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::{Context, Waker};

    use bytes::Bytes;

    use super::*;

    fn piece(length: u32) -> Outgoing {
        Outgoing::Body(Bytes::from(vec![0; length as usize]))
    }

    /// How many pieces of a length go in before one does not.
    fn filled(sender: &Sender, length: u32) -> usize {
        std::iter::repeat_with(|| sender.try_send(piece(length)))
            .take_while(Result::is_ok)
            .count()
    }

    /// Issue 1554: pieces were counted, whatever their size.
    #[tokio::test]
    async fn what_waits_is_bounded_in_bytes_and_in_number() {
        for (length, most) in [
            (0, 32),
            (100, 32),
            (LEAST, 32),
            (64 * 1024, 4),
            (ROOM * 2, 1),
        ] {
            let (sender, mut receiver) = channel();
            assert_eq!(filled(&sender, length), most, "pieces of {length}");

            for _ in 0..most {
                receiver.recv().await.unwrap();
            }

            assert_eq!(filled(&sender, length), most, "pieces of {length} again");
        }
    }

    #[tokio::test]
    async fn one_that_waits_goes_on_once_half_the_room_is_free() {
        let (sender, mut receiver) = channel();
        assert_eq!(filled(&sender, LEAST), 32);

        let mut context = Context::from_waker(Waker::noop());
        let mut waits = pin!(sender.send(piece(LEAST)));
        assert!(waits.as_mut().poll(&mut context).is_pending());

        for _ in 0..15 {
            receiver.recv().await.unwrap();
            assert!(waits.as_mut().poll(&mut context).is_pending());
        }

        // None that comes later overtakes it.

        assert!(sender.try_send(piece(LEAST)).is_err());
        receiver.recv().await.unwrap();
        assert!(waits.as_mut().poll(&mut context).is_ready());

        // It took no more than its own share.

        assert_eq!(filled(&sender, LEAST), 15);
    }

    #[tokio::test]
    async fn what_the_worker_says_itself_needs_no_room() {
        let (sender, mut receiver) = channel();
        assert_eq!(filled(&sender, ROOM), 1);
        assert_eq!(sender.tell(Outgoing::Hold { held: true }), Ok(()));
        assert!(matches!(receiver.recv().await, Some(Outgoing::Body(_))));
        assert!(matches!(
            receiver.recv().await,
            Some(Outgoing::Hold { held: true })
        ));
        assert_eq!(filled(&sender, ROOM), 1);
    }

    #[tokio::test]
    async fn one_that_waits_learns_that_the_request_is_over() {
        let (sender, receiver) = channel();
        assert_eq!(filled(&sender, ROOM), 1);
        let mut context = Context::from_waker(Waker::noop());
        let mut waits = pin!(sender.send(piece(1)));
        assert!(waits.as_mut().poll(&mut context).is_pending());
        drop(receiver);
        assert_eq!(waits.await, Err(Closed));
        assert!(matches!(
            sender.try_send(piece(1)),
            Err(TrySendError::Closed(_))
        ));
        assert_eq!(sender.tell(Outgoing::Finished), Err(Closed));
    }
}
