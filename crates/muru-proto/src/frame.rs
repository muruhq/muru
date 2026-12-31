//! Framing for the framed worker link: one request per connection.
//!
//! Every frame is a 4 byte little-endian payload length, a type byte, a
//! flags byte and the payload. Structured payloads are protobuf messages
//! from the worker protocol; BODY payloads are raw bytes.

use std::io;

use bytes::{BufMut, Bytes, BytesMut};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
};

/// Size of a frame header.
pub const HEADER_LEN: usize = 6;

/// Largest payload accepted, to bound memory on a corrupt stream.
pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;

/// Frame types.
pub mod kind {
    /// Protocol version and capabilities, once per connection in each direction.
    pub const HELLO: u8 = 1;
    /// A request head (protobuf `RequestHead`), edge to worker.
    pub const REQUEST: u8 = 2;
    /// One chunk of request or response body, raw bytes.
    pub const BODY: u8 = 3;
    /// A response head (protobuf `ResponseHead`), worker to edge.
    pub const RESPONSE: u8 = 4;
    /// End of the body in that direction (protobuf `End`).
    pub const END: u8 = 5;
    /// The edge has no more use for the request: the client has gone, or
    /// the response ended first (protobuf `Abort`), edge to worker.
    pub const ABORT: u8 = 6;
    /// The application has started reading the request body, so the edge
    /// may tell a client waiting on Expect: 100-continue to send it
    /// (empty payload), worker to edge.
    pub const CONTINUE: u8 = 7;
    /// One whole WebSocket message, raw bytes, in either direction; the
    /// TEXT flag says which kind (section 5.6). On a gRPC call it is one
    /// whole gRPC message (section 6.13).
    pub const MESSAGE: u8 = 8;
    /// Closes a WebSocket with a code and reason (protobuf `Close`), in
    /// either direction; each side sends exactly one (section 5.6).
    pub const CLOSE: u8 = 9;
    /// The response body, or the next piece of it, is a range of the file
    /// whose descriptor is attached to the frame (protobuf `FileHint`),
    /// worker to edge (section 5.7). The END flag ends the body with it.
    pub const FILE: u8 = 11;
    /// The request was handed to the other side of the worker (protobuf
    /// `Detach`), worker to edge, before any of the response (section
    /// 6.14).
    pub const DETACH: u8 = 12;
    /// The worker's part of a development run's request record (protobuf
    /// `WorkerRecord`), worker to edge, after the response's end when the
    /// request head asked for it (section 11.7).
    pub const RECORD: u8 = 13;
    /// The worker is stopping and takes no more requests on the
    /// connection, which it closes (empty payload), worker to edge. A
    /// request the edge wrote that has had no frame of a response
    /// before this one was not started, so the edge may send it to
    /// another connection (section 5.3, issue 986).
    pub const STOPPING: u8 = 14;
    /// A debugger holds the request at a breakpoint, or has let it go
    /// (protobuf `Hold`), worker to edge: the edge stops the request
    /// deadline's clock, and after the response head the response idle
    /// timeout's, while it is held (section 5.5). Sent only to an edge
    /// whose HELLO says it takes them.
    pub const HOLD: u8 = 15;
    /// What the request waited for where its worker measures a wait (protobuf
    /// `End`, its totals alone), worker to edge, before the frame whose
    /// END flag ends the response; a response that ends with an END
    /// frame carries them there (section 5.3). Sent only to an edge
    /// whose HELLO says it takes them.
    pub const TOTALS: u8 = 16;
    /// How far a request has got in its worker (protobuf `Progress`),
    /// worker to edge, once it has had no response head for a while, and
    /// again as that changes (section 5.5). Sent only to an edge whose
    /// HELLO says it takes them.
    pub const PROGRESS: u8 = 17;
    // Kind 10 is reserved for INFORMATIONAL (design specification
    // section 5.2).
}

/// Frame flags.
pub mod flag {
    /// Set on a REQUEST, RESPONSE or BODY frame that is the last frame of its
    /// direction, so no END frame follows.
    pub const END: u8 = 0x01;
    /// Set on a MESSAGE frame that carries a text message rather than a
    /// binary one.
    pub const TEXT: u8 = 0x02;
    /// Set on a FILE frame whose descriptor the worker opened for a path
    /// hint (section 4.9): the edge serves the file with static-file
    /// behavior rather than sending a range the application chose.
    pub const PATH_HINT: u8 = 0x04;
    /// Set on a MESSAGE frame of a WebSocket that is a piece of a
    /// message and not its last: the frames that follow, up to the
    /// first without the flag, are the rest of it (section 5.6). A
    /// message larger than one frame may be crosses the link this way.
    pub const MORE: u8 = 0x04;
}

/// A decoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    /// One of the `kind` constants.
    pub kind: u8,
    /// A set of `flag` bits.
    pub flags: u8,
    /// The payload, raw bytes or an encoded protobuf message.
    pub payload: Bytes,
}

impl Frame {
    /// Whether the END flag is set.
    pub fn is_end(&self) -> bool {
        self.flags & flag::END != 0
    }
}

/// A frame's header: its type, its flags and the length of the payload
/// that follows.
#[derive(Debug, Clone, Copy)]
pub struct Header {
    /// One of the `kind` constants.
    pub kind: u8,
    /// A set of `flag` bits.
    pub flags: u8,
    /// The payload's length.
    pub len: usize,
}

impl Header {
    /// Whether the END flag is set.
    pub fn is_end(&self) -> bool {
        self.flags & flag::END != 0
    }
}

/// Append a frame header to a buffer.
pub fn put_header(buffer: &mut BytesMut, kind: u8, flags: u8, payload_len: usize) {
    buffer.put_u32_le(payload_len as u32);
    buffer.put_u8(kind);
    buffer.put_u8(flags);
}

/// Encode a frame into one contiguous buffer.
pub fn encode(kind: u8, flags: u8, payload: &[u8]) -> BytesMut {
    let mut buffer = BytesMut::with_capacity(HEADER_LEN + payload.len());
    put_header(&mut buffer, kind, flags, payload.len());
    buffer.put_slice(payload);
    buffer
}

/// Encode a frame whose payload is a protobuf message, straight into the
/// frame's buffer.
pub fn encode_message(kind: u8, flags: u8, message: &impl prost::Message) -> BytesMut {
    let len = message.encoded_len();
    let mut buffer = BytesMut::with_capacity(HEADER_LEN + len);
    put_header(&mut buffer, kind, flags, len);
    message
        .encode(&mut buffer)
        .expect("a buffer that grows has room");
    buffer
}

/// Write one frame. Small payloads go out in one write with the header;
/// large ones are written after it, without being copied.
pub async fn write<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    flags: u8,
    payload: Bytes,
) -> io::Result<()> {
    const COPY_LIMIT: usize = 16 * 1024;

    if payload.len() <= COPY_LIMIT {
        let buffer = encode(kind, flags, &payload);
        writer.write_all(&buffer).await
    } else {
        let mut header = BytesMut::with_capacity(HEADER_LEN);
        put_header(&mut header, kind, flags, payload.len());
        writer.write_all(&header).await?;
        writer.write_all(&payload).await
    }
}

/// The most of a WebSocket message one MESSAGE frame carries; a larger
/// message crosses the link in pieces (section 5.6).
pub const MESSAGE_PIECE: usize = 4 * 1024 * 1024;

/// Write one WebSocket message as its MESSAGE frames: one frame, or for
/// a message larger than a piece, frames with the MORE flag and a last
/// one without it. `flags` are the message's own, on every frame.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    flags: u8,
    mut payload: Bytes,
) -> io::Result<()> {
    while payload.len() > MESSAGE_PIECE {
        let piece = payload.split_to(MESSAGE_PIECE);
        write(writer, kind::MESSAGE, flags | flag::MORE, piece).await?;
    }

    write(writer, kind::MESSAGE, flags, payload).await
}

/// The pieces of a WebSocket message that has not all arrived.
#[derive(Debug, Default)]
pub struct Pieces {
    held: BytesMut,
}

impl Pieces {
    /// Take one MESSAGE frame: the whole message when the frame ends
    /// one, with the frame's flags less MORE, and nothing when more of
    /// it is to come. A message of one frame is passed on as it is.
    pub fn take(&mut self, frame: Frame) -> Option<(u8, Bytes)> {
        if frame.flags & flag::MORE != 0 {
            self.held.extend_from_slice(&frame.payload);
            return None;
        }

        if self.held.is_empty() {
            return Some((frame.flags, frame.payload));
        }

        self.held.extend_from_slice(&frame.payload);
        Some((frame.flags, std::mem::take(&mut self.held).freeze()))
    }
}

/// The size of the buffer a link connection is read through (section
/// 5.2, issue 1359). Each connection has one for as long as it is open,
/// in use or idle in a pool, so its size is paid for every request in
/// flight and every event stream held. 8 KB takes a whole frame header
/// and nearly every request and response head in one read, a head with
/// large cookies or a long security policy included, where 4 KB would
/// not; and a payload longer than the buffer does not pass through it at
/// all, being read straight into the memory it is kept in, so a small
/// buffer costs a large body nothing. It was 32 KB, which measured 3 KB
/// more resident memory in the edge for each open event stream.
pub const READ_BUFFER: usize = 8 * 1024;

/// Read one frame. Returns `None` on a clean end of stream at a frame boundary.
pub async fn read<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Frame>> {
    let Some(header) = read_header(reader).await? else {
        return Ok(None);
    };

    read_payload(reader, header).await.map(Some)
}

/// A frame being read, kept apart from the wait for its bytes, so that a
/// wait that is given up part way loses nothing: the next call goes on
/// from what has arrived.
#[derive(Debug, Default)]
pub struct Reading {
    start: [u8; HEADER_LEN],
    /// How many bytes of the header have arrived.
    filled: usize,
    payload: BytesMut,
}

impl Reading {
    /// The header of the frame, read if it has not been. Returns `None` on
    /// an end of stream before the whole of it.
    pub async fn header<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> io::Result<Option<Header>> {
        while self.filled < HEADER_LEN {
            let read = reader.read(&mut self.start[self.filled..]).await?;

            if read == 0 {
                return Ok(None);
            }

            self.filled += read;
        }

        parse_header(&self.start).map(Some)
    }

    /// Take the header as all that is wanted of the frame here: the caller
    /// reads its payload, and the next call is for the next frame.
    pub fn leave_payload(&mut self) {
        self.filled = 0;
    }

    /// The rest of the frame, once its header is read, or the whole of the
    /// next. Returns `None` on an end of stream before its header is whole.
    pub async fn frame<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> io::Result<Option<Frame>> {
        let Some(header) = self.header(reader).await? else {
            return Ok(None);
        };

        if self.payload.capacity() < header.len {
            self.payload.reserve(header.len);
        }

        while self.payload.len() < header.len {
            let wanted = header.len - self.payload.len();

            if reader
                .read_buf(&mut (&mut self.payload).limit(wanted))
                .await?
                == 0
            {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }

        self.filled = 0;

        Ok(Some(Frame {
            kind: header.kind,
            flags: header.flags,
            payload: std::mem::take(&mut self.payload).freeze(),
        }))
    }

    /// Whether part of a frame has been read and not the whole.
    pub fn is_partial(&self) -> bool {
        self.filled > 0
    }
}

/// Read one frame's header, leaving its payload to be read. Returns `None`
/// on a clean end of stream at a frame boundary.
pub async fn read_header<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Header>> {
    let mut header = [0u8; HEADER_LEN];

    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }

    parse_header(&header).map(Some)
}

fn parse_header(header: &[u8; HEADER_LEN]) -> io::Result<Header> {
    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;

    if len > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame payload of {len} bytes exceeds the limit"),
        ));
    }

    Ok(Header {
        kind: header[4],
        flags: header[5],
        len,
    })
}

/// Read the whole payload of the frame whose header was just read.
pub async fn read_payload<R: AsyncRead + Unpin>(
    reader: &mut R,
    header: Header,
) -> io::Result<Frame> {
    // The payload is read into memory that is not zeroed first, which for
    // a large BODY frame was a second pass over every byte.

    let mut payload = BytesMut::with_capacity(header.len);

    while payload.len() < header.len {
        let wanted = header.len - payload.len();

        if reader.read_buf(&mut (&mut payload).limit(wanted)).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }

    Ok(Frame {
        kind: header.kind,
        flags: header.flags,
        payload: payload.freeze(),
    })
}

/// Read what has arrived of a payload being read in pieces, at least one
/// byte and at most `most`.
pub async fn read_piece<R: AsyncRead + Unpin>(reader: &mut R, most: usize) -> io::Result<Bytes> {
    let mut piece = BytesMut::with_capacity(most);

    if reader.read_buf(&mut (&mut piece).limit(most)).await? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }

    Ok(piece.freeze())
}

/// Read and discard `len` bytes of a payload.
pub async fn skip<R: AsyncBufRead + Unpin>(reader: &mut R, mut len: usize) -> io::Result<()> {
    while len > 0 {
        let available = reader.fill_buf().await?;

        if available.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }

        let used = available.len().min(len);
        reader.consume(used);
        len -= used;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use tokio::io::BufReader;
    use tokio::net::UnixStream;

    use super::*;
    use crate::socket;

    #[tokio::test]
    async fn a_read_given_up_part_way_goes_on_from_there() {
        use tokio::io::AsyncWriteExt;

        let (near, far) = UnixStream::pair().unwrap();
        let mut reader = BufReader::new(near);
        let mut far = far;
        let mut reading = Reading::default();
        let mut sent = encode(kind::BODY, 0, b"payload").to_vec();
        sent.extend_from_slice(&encode(kind::END, flag::END, b""));

        // A byte at a time, with the wait for the rest given up after each.

        for (index, byte) in sent.iter().enumerate() {
            far.write_all(&[*byte]).await.unwrap();
            let read = tokio::time::timeout(
                std::time::Duration::from_millis(5),
                reading.frame(&mut reader),
            )
            .await;

            match read {
                Ok(read) => {
                    let frame = read.unwrap().unwrap();
                    assert!(!reading.is_partial());

                    if index + 1 == sent.len() {
                        assert_eq!(frame.kind, kind::END);
                    } else {
                        assert_eq!(
                            (frame.kind, &frame.payload[..]),
                            (kind::BODY, &b"payload"[..])
                        );
                        assert_eq!(index + 1, HEADER_LEN + 7);
                    }
                }
                Err(_) => assert!(reading.is_partial()),
            }
        }

        drop(far);
        assert!(reading.frame(&mut reader).await.unwrap().is_none());
    }

    #[test]
    fn a_message_encoded_into_its_frame_is_the_frame_of_the_encoded_message() {
        use prost::Message;

        let mut head = crate::worker::v1::RequestHead {
            method: "GET".to_owned(),
            raw_path: Bytes::from_static(b"/orders"),
            ..Default::default()
        };

        // One of a few bytes, and one longer than the buffer starts with
        // for a frame that `write` sends in one piece.

        for size in [0, 20 * 1024] {
            head.query = vec![b'q'; size].into();
            assert_eq!(
                encode_message(kind::REQUEST, flag::END, &head),
                encode(kind::REQUEST, flag::END, &head.encode_to_vec())
            );
        }
    }

    #[tokio::test]
    async fn a_message_larger_than_a_piece_crosses_in_frames_and_is_put_together() {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let large: Bytes = (0..2 * MESSAGE_PIECE + 5)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<u8>>()
            .into();
        let sent = large.clone();

        let writer = tokio::spawn(async move {
            write_message(&mut client, flag::TEXT, Bytes::from_static(b"small"))
                .await
                .unwrap();
            write_message(&mut client, 0, sent).await.unwrap();
        });

        let mut reader = BufReader::new(server);
        let mut pieces = Pieces::default();
        let mut frames = 0;
        let mut messages = Vec::new();

        while messages.len() < 2 {
            let next = read(&mut reader).await.unwrap().unwrap();
            assert_eq!(next.kind, kind::MESSAGE);
            assert!(next.payload.len() <= MESSAGE_PIECE);
            frames += 1;
            messages.extend(pieces.take(next));
        }

        writer.await.unwrap();

        // One frame for the small message and three for the large, the
        // message's own flag kept and MORE taken off.

        assert_eq!(frames, 4);
        assert_eq!(messages[0], (flag::TEXT, Bytes::from_static(b"small")));
        assert_eq!(messages[1], (0, large));
    }

    #[tokio::test]
    async fn a_payload_read_whole_in_pieces_or_skipped_arrives_intact_and_a_short_one_fails() {
        let (left, right) = UnixStream::pair().unwrap();
        let (_, mut writer) = socket::split(left).unwrap();
        let (reader, _writer) = socket::split(right).unwrap();
        let mut reader = BufReader::with_capacity(1024, reader);
        let payload: Bytes = (0..1_000_000u32)
            .map(|n| n as u8)
            .collect::<Vec<_>>()
            .into();

        let sent = payload.clone();
        let writing = tokio::spawn(async move {
            write(&mut writer, kind::BODY, flag::END, sent.clone())
                .await
                .unwrap();
            write(&mut writer, kind::BODY, 0, sent.clone())
                .await
                .unwrap();
            write(&mut writer, kind::BODY, 0, sent).await.unwrap();
            write(&mut writer, kind::BODY, 0, "after".into())
                .await
                .unwrap();
            writer
                .write_all(&[9, 0, 0, 0, kind::BODY, 0, 1, 2])
                .await
                .unwrap();
        });

        let frame = read(&mut reader).await.unwrap().expect("a frame");
        assert_eq!((frame.kind, frame.flags), (kind::BODY, flag::END));
        assert_eq!(frame.payload, payload);

        // A payload read in pieces, and one skipped, leave the reader at
        // the next frame.

        let header = read_header(&mut reader).await.unwrap().expect("a header");
        assert_eq!(header.len, 1_000_000);
        let mut pieces = BytesMut::new();

        while pieces.len() < header.len {
            let piece = read_piece(&mut reader, (header.len - pieces.len()).min(65536))
                .await
                .unwrap();
            assert!(!piece.is_empty() && piece.len() <= 65536);
            pieces.extend_from_slice(&piece);
        }

        assert_eq!(pieces, payload);
        let header = read_header(&mut reader).await.unwrap().expect("a header");
        skip(&mut reader, header.len).await.unwrap();
        assert_eq!(read(&mut reader).await.unwrap().unwrap().payload, "after");
        writing.await.unwrap();

        let short = read(&mut reader).await.unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::UnexpectedEof);
        assert!(read(&mut reader).await.unwrap().is_none());
    }
}
