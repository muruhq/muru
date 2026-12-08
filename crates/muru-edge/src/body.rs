//! The request body as the edge reads it (design specification section
//! 11.1): the client's stream, whose data bytes are counted as they
//! arrive, so that the access record of each request, and with it
//! `muru_request_bytes_total`, says how much the client sent.

use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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
    /// `request_encoding`.
    pub encoding: Option<Encoded>,
}

impl Asked {
    /// The keys as a snapshot carries them, each empty when not set.
    pub fn from_keys(chunked_body: &str, request_encoding: &str) -> Result<Self, String> {
        let chunked = match chunked_body {
            "" => None,
            "reject" => Some(Undeclared::Reject),
            "stream" => Some(Undeclared::Stream),
            other => return Err(format!("chunked_body {other:?}")),
        };

        let encoding = match request_encoding {
            "" => None,
            "reject" => Some(Encoded::Reject),
            "decode" => Some(Encoded::Decode),
            "pass" => Some(Encoded::Pass),
            other => return Err(format!("request_encoding {other:?}")),
        };

        Ok(Self { chunked, encoding })
    }

    /// These keys, and for each not set here, `wider`'s.
    #[must_use]
    pub fn or(self, wider: Self) -> Self {
        Self {
            chunked: self.chunked.or(wider.chunked),
            encoding: self.encoding.or(wider.encoding),
        }
    }
}

/// What becomes of a request body with a content coding (section 4.6,
/// issue 153): a `Content-Encoding` other than `identity`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Encoded {
    /// Answered 415 before any of it is read.
    #[default]
    Reject,
    /// Decoded by the edge, which then bounds the decoded body.
    Decode,
    /// Given to the application as the client sent it, header and all.
    Pass,
}

/// A content coding the edge decodes a request body from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    /// `gzip`, and `x-gzip`.
    Gzip,
    /// `zstd`.
    Zstd,
    /// `br`.
    Brotli,
}

impl Coding {
    /// The coding a `Content-Encoding` token names, when the edge
    /// decodes it.
    pub fn named(token: &str) -> Option<Self> {
        match token {
            "gzip" | "x-gzip" => Some(Self::Gzip),
            "zstd" => Some(Self::Zstd),
            "br" => Some(Self::Brotli),
            _ => None,
        }
    }

    /// Its name, as the application is told it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
            Self::Brotli => "br",
        }
    }
}

/// The content codings a request's `Content-Encoding` names, lower case
/// and in order, without `identity`, which is no coding.
pub fn codings(headers: &http::HeaderMap) -> Vec<String> {
    headers
        .get_all(http::header::CONTENT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty() && token != "identity")
        .collect()
}

/// A request the edge decodes the body of (section 4.6): what the
/// request's head tells the application, kept with the request's parts
/// once its `Content-Encoding` and `Content-Length` are removed.
#[derive(Debug, Clone)]
pub struct Decoded {
    /// The coding the body is decoded from.
    pub coding: Coding,
    /// The length the client declared, of the body as sent.
    pub received_length: Option<u64>,
    /// Where the decoder says why it stopped.
    pub note: Arc<CutNote>,
}

/// The encoded bytes read from the client and not yet decoded, which a
/// decoder reads as it would a file. A read that finds none says so
/// with `WouldBlock` until the client has sent everything, so a decoder
/// stops where it is and goes on when more has arrived.
#[derive(Debug, Clone, Default)]
struct Feed(Arc<Mutex<FeedState>>);

#[derive(Debug, Default)]
struct FeedState {
    data: VecDeque<Bytes>,
    finished: bool,
}

impl Feed {
    fn push(&self, data: Bytes) {
        self.0.lock().expect("feed poisoned").data.push_back(data);
    }

    fn finish(&self) {
        self.0.lock().expect("feed poisoned").finished = true;
    }
}

impl Read for Feed {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut state = self.0.lock().expect("feed poisoned");

        loop {
            let Some(front) = state.data.front_mut() else {
                return if state.finished {
                    Ok(0)
                } else {
                    Err(io::ErrorKind::WouldBlock.into())
                };
            };

            if front.is_empty() {
                state.data.pop_front();
                continue;
            }

            let count = out.len().min(front.len());
            out[..count].copy_from_slice(&front.split_to(count));
            return Ok(count);
        }
    }
}

/// A decoder reading from the feed.
enum Decoder {
    Gzip(Box<flate2::read::MultiGzDecoder<Feed>>),
    Zstd(Box<zstd::stream::read::Decoder<'static, io::BufReader<Feed>>>),
    Brotli(Box<brotli::Decompressor<Feed>>),
}

impl Decoder {
    fn new(coding: Coding, feed: Feed) -> io::Result<Self> {
        Ok(match coding {
            Coding::Gzip => Self::Gzip(Box::new(flate2::read::MultiGzDecoder::new(feed))),
            Coding::Zstd => Self::Zstd(Box::new(zstd::stream::read::Decoder::new(feed)?)),
            Coding::Brotli => Self::Brotli(Box::new(brotli::Decompressor::new(feed, PIECE))),
        })
    }

    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Gzip(decoder) => decoder.read(out),
            Self::Zstd(decoder) => decoder.read(out),
            Self::Brotli(decoder) => decoder.read(out),
        }
    }
}

/// The most a decoder hands out at once, so that a body that expands
/// enormously is still passed on, and counted, a piece at a time.
const PIECE: usize = 64 * 1024;

/// A body being decoded as it arrives.
struct Decoding {
    decoder: Decoder,
    feed: Feed,
    /// The most encoded bytes taken: max_body_size, which bounds the
    /// decoded body where it is counted, bounds the body as sent too.
    limit: u64,
    taken: u64,
    done: bool,
    note: Arc<CutNote>,
}

/// A client's request body, counting the bytes of the data it yields
/// from the client, and decoding them when the request says so.
pub struct RequestBody {
    inner: Incoming,
    received: Arc<AtomicU64>,
    decoding: Option<Decoding>,
}

impl std::fmt::Debug for RequestBody {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestBody")
            .field("decoding", &self.decoding.is_some())
            .finish_non_exhaustive()
    }
}

impl RequestBody {
    /// The body, counting into `received`.
    pub fn new(inner: Incoming, received: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            received,
            decoding: None,
        }
    }

    /// Decode the body from `coding` as it is read (section 4.6, issue
    /// 153): what the body yields from here on is the decoded bytes, a
    /// piece at a time, and it ends in an error when the encoded body
    /// passes `limit` or cannot be decoded, the note saying which.
    pub fn decode(&mut self, coding: Coding, limit: u64) -> io::Result<Arc<CutNote>> {
        let feed = Feed::default();
        let note = Arc::new(CutNote::default());

        self.decoding = Some(Decoding {
            decoder: Decoder::new(coding, feed.clone())?,
            feed,
            limit,
            taken: 0,
            done: false,
            note: Arc::clone(&note),
        });

        Ok(note)
    }

    fn poll_decoded(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, crate::BoxError>>> {
        let Some(decoding) = self.decoding.as_mut() else {
            return Poll::Ready(None);
        };

        let mut out = vec![0u8; PIECE];

        loop {
            if decoding.done {
                return Poll::Ready(None);
            }

            match decoding.decoder.read(&mut out) {
                Ok(0) => {
                    decoding.done = true;
                    return Poll::Ready(None);
                }
                Ok(count) => {
                    out.truncate(count);
                    return Poll::Ready(Some(Ok(Frame::data(Bytes::from(out)))));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => {
                    decoding.done = true;
                    decoding.note.set(Cut::Undecodable);
                    return Poll::Ready(Some(Err(error.into())));
                }
            }

            // The decoder has used what there was: more from the client.

            match Pin::new(&mut self.inner).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => decoding.feed.finish(),
                Poll::Ready(Some(Err(error))) => {
                    decoding.done = true;
                    decoding.note.set(Cut::Failed);
                    return Poll::Ready(Some(Err(error.into())));
                }
                Poll::Ready(Some(Ok(frame))) => {
                    let Ok(data) = frame.into_data() else {
                        continue;
                    };

                    self.received
                        .fetch_add(data.len() as u64, Ordering::Relaxed);
                    decoding.taken += data.len() as u64;

                    if decoding.taken > decoding.limit {
                        decoding.done = true;
                        decoding.note.set(Cut::TooLarge);
                        return Poll::Ready(Some(Err(
                            "the encoded request body passed max_body_size".into(),
                        )));
                    }

                    decoding.feed.push(data);
                }
            }
        }
    }
}

impl Body for RequestBody {
    type Data = Bytes;
    type Error = crate::BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.decoding.is_some() {
            return self.poll_decoded(cx);
        }

        let polled = Pin::new(&mut self.inner).poll_frame(cx);

        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let Some(data) = frame.data_ref()
        {
            self.received
                .fetch_add(data.len() as u64, Ordering::Relaxed);
        }

        polled.map_err(crate::BoxError::from)
    }

    fn is_end_stream(&self) -> bool {
        match &self.decoding {
            Some(decoding) => decoding.done,
            None => self.inner.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.decoding {
            Some(_) => SizeHint::default(),
            None => self.inner.size_hint(),
        }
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
    /// The body is not what its `Content-Encoding` says.
    Undecodable,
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
            Cut::Undecodable => 4,
        };

        self.0.store(value, Ordering::Relaxed);
    }

    /// Why the body stopped, when it did.
    pub fn get(&self) -> Option<Cut> {
        match self.0.load(Ordering::Relaxed) {
            1 => Some(Cut::TooLarge),
            2 => Some(Cut::Stalled),
            3 => Some(Cut::Failed),
            4 => Some(Cut::Undecodable),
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
                Poll::Ready(Some(Err(error)))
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

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// Decode `encoded` as it would arrive, `step` bytes at a time,
    /// reading a decoder dry between pieces.
    fn decoded(coding: Coding, encoded: &[u8], step: usize) -> io::Result<Vec<u8>> {
        let feed = Feed::default();
        let mut decoder = Decoder::new(coding, feed.clone())?;
        let mut pieces = encoded.chunks(step);
        let mut out = Vec::new();
        let mut piece = vec![0u8; PIECE];

        loop {
            match decoder.read(&mut piece) {
                Ok(0) => return Ok(out),
                Ok(count) => {
                    assert!(count <= PIECE);
                    out.extend_from_slice(&piece[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => match pieces.next() {
                    Some(next) => feed.push(Bytes::copy_from_slice(next)),
                    None => feed.finish(),
                },
                Err(error) => return Err(error),
            }
        }
    }

    fn encoded(coding: Coding, plain: &[u8]) -> Vec<u8> {
        match coding {
            Coding::Gzip => {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(plain).expect("writes");
                encoder.finish().expect("finishes")
            }
            Coding::Zstd => zstd::stream::encode_all(plain, 3).expect("encodes"),
            Coding::Brotli => {
                let mut out = Vec::new();

                {
                    let mut encoder = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
                    encoder.write_all(plain).expect("writes");
                }

                out
            }
        }
    }

    #[test]
    fn each_coding_decodes_a_body_however_it_is_cut_into_pieces() {
        let plain: Vec<u8> = (0..300_000u32)
            .flat_map(|number| (number % 251).to_le_bytes())
            .collect();

        for coding in [Coding::Gzip, Coding::Zstd, Coding::Brotli] {
            let body = encoded(coding, &plain);

            for step in [1, 7, 4096, body.len()] {
                let out = decoded(coding, &body, step).expect("decodes");
                assert!(out == plain, "{coding:?} in pieces of {step}");
            }
        }
    }

    #[test]
    fn a_body_that_is_cut_short_or_is_not_the_coding_fails() {
        let plain = vec![7u8; 100_000];

        for coding in [Coding::Gzip, Coding::Zstd, Coding::Brotli] {
            let body = encoded(coding, &plain);
            assert!(
                decoded(coding, &body[..body.len() / 2], 512).is_err(),
                "{coding:?} cut short"
            );
            assert!(
                decoded(coding, b"plainly not compressed at all", 512).is_err(),
                "{coding:?} of plain text"
            );
        }
    }

    #[test]
    fn a_body_that_expands_enormously_comes_out_a_piece_at_a_time() {
        // 64 MiB of zeros is a few kilobytes encoded; the reader of the
        // decoded body counts it piece by piece and stops when it likes.

        let plain = vec![0u8; 64 * 1024 * 1024];

        for coding in [Coding::Gzip, Coding::Zstd, Coding::Brotli] {
            let body = encoded(coding, &plain);
            assert!(body.len() < plain.len() / 500, "{coding:?}");

            let feed = Feed::default();
            let mut decoder = Decoder::new(coding, feed.clone()).expect("a decoder");
            feed.push(Bytes::from(body));
            feed.finish();
            let mut piece = vec![0u8; PIECE];
            let count = decoder.read(&mut piece).expect("reads");
            assert!(count > 0 && count <= PIECE, "{coding:?}");
        }
    }

    #[test]
    fn the_codings_of_a_request_leave_identity_out() {
        let mut headers = http::HeaderMap::new();
        assert!(codings(&headers).is_empty());

        headers.insert("content-encoding", "identity".parse().expect("a value"));
        assert!(codings(&headers).is_empty());

        headers.insert("content-encoding", "GZip, br".parse().expect("a value"));
        assert_eq!(codings(&headers), ["gzip", "br"]);
        assert_eq!(Coding::named("x-gzip"), Some(Coding::Gzip));
        assert_eq!(Coding::named("deflate"), None);
    }
}
