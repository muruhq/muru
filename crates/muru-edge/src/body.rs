//! The request body as the edge reads it (design specification section
//! 11.1): the client's stream, whose data bytes are counted as they
//! arrive, so that the access record of each request, and with it
//! `muru_request_bytes_total`, says how much the client sent.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};

/// What becomes of a request body sent without a length (section 4.6,
/// issue 1231): a chunked one over HTTP/1.1, or one over HTTP/2 or
/// HTTP/3 with no `content-length`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Undeclared {
    /// Answered 411 before any of it is read.
    #[default]
    Reject,
    /// Passed to the application as it arrives, with no length.
    Stream,
}

/// What a rule or a route says of request bodies (section 4.6), each
/// key none where it says nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Asked {
    /// `chunked_body`.
    pub chunked: Option<Undeclared>,
}

impl Asked {
    /// The keys as a snapshot carries them, each empty when not set.
    pub fn from_keys(chunked_body: &str) -> Result<Self, String> {
        let chunked = match chunked_body {
            "" => None,
            "reject" => Some(Undeclared::Reject),
            "stream" => Some(Undeclared::Stream),
            other => return Err(format!("chunked_body {other:?}")),
        };

        Ok(Self { chunked })
    }

    /// These keys, and for each not set here, `wider`'s.
    #[must_use]
    pub fn or(self, wider: Self) -> Self {
        Self {
            chunked: self.chunked.or(wider.chunked),
        }
    }
}

/// A client's request body, counting the bytes of the data it yields.
#[derive(Debug)]
pub struct RequestBody {
    inner: Incoming,
    received: Arc<AtomicU64>,
}

impl RequestBody {
    /// The body, counting into `received`.
    pub fn new(inner: Incoming, received: Arc<AtomicU64>) -> Self {
        Self { inner, received }
    }
}

impl Body for RequestBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);

        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let Some(data) = frame.data_ref()
        {
            self.received
                .fetch_add(data.len() as u64, Ordering::Relaxed);
        }

        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Why a request body passed on as it arrived stopped before its end
/// (section 4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// A body sent without a length passed max_body_size.
    TooLarge,
    /// The client sent nothing for the body idle timeout.
    Stalled,
    /// The body could not be read: a broken chunked encoding, or a
    /// client that went away.
    Failed,
}

/// Where a `Guarded` body says why it stopped, for whoever answers the
/// client.
#[derive(Debug, Default)]
pub struct CutNote(AtomicU8);

impl CutNote {
    fn set(&self, cut: Cut) {
        let value = match cut {
            Cut::TooLarge => 1,
            Cut::Stalled => 2,
            Cut::Failed => 3,
        };

        self.0.store(value, Ordering::Relaxed);
    }

    /// Why the body stopped, when it did.
    pub fn get(&self) -> Option<Cut> {
        match self.0.load(Ordering::Relaxed) {
            1 => Some(Cut::TooLarge),
            2 => Some(Cut::Stalled),
            3 => Some(Cut::Failed),
            _ => None,
        }
    }
}

/// A client's request body on its way to an upstream (section 4.13,
/// issue 1232): counted against max_body_size when it was sent without
/// a length, and given up when the client sends nothing for the body
/// idle timeout. It ends in an error then, which abandons the request
/// to the upstream, and the note says why.
pub struct Guarded {
    inner: RequestBody,
    limit: Option<u64>,
    passed: u64,
    idle: Duration,
    sleep: Pin<Box<tokio::time::Sleep>>,
    /// Whether the idle timer runs: from the first poll that finds
    /// nothing, so that time the upstream takes to read what it was
    /// given is not the client's.
    waiting: bool,
    note: Arc<CutNote>,
}

impl Guarded {
    /// The body, bounded by `limit` when it has no declared length.
    pub fn new(inner: RequestBody, limit: Option<u64>, idle: Duration, note: Arc<CutNote>) -> Self {
        Self {
            inner,
            limit,
            passed: 0,
            idle,
            sleep: Box::pin(tokio::time::sleep(idle)),
            waiting: false,
            note,
        }
    }

    fn cut(
        &self,
        cut: Cut,
        text: &'static str,
    ) -> Poll<Option<Result<Frame<Bytes>, crate::BoxError>>> {
        self.note.set(cut);
        Poll::Ready(Some(Err(text.into())))
    }
}

impl Body for Guarded {
    type Data = Bytes;
    type Error = crate::BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                self.waiting = false;
                self.passed += frame.data_ref().map_or(0, |data| data.len() as u64);

                if self.limit.is_some_and(|limit| self.passed > limit) {
                    return self.cut(Cut::TooLarge, "the request body passed max_body_size");
                }

                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                self.note.set(Cut::Failed);
                Poll::Ready(Some(Err(error.into())))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                if !self.waiting {
                    let until = tokio::time::Instant::now() + self.idle;
                    self.sleep.as_mut().reset(until);
                    self.waiting = true;
                }

                match self.sleep.as_mut().poll(cx) {
                    Poll::Ready(()) => self.cut(Cut::Stalled, "the request body stopped arriving"),
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
