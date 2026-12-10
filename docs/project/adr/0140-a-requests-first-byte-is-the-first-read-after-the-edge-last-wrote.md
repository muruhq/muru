---
status: accepted
date: 2026-12-10
---

# ADR 0140: A request's first byte is the first read after the edge last wrote, and a held response is the time between pieces

## Context and problem statement

Two stretches of a request belong to its client: the request arriving,
and the response going out to a client that takes it slowly. Neither
was measured. A request's time began once hyper had parsed its head,
and a response the client held back read as `body` time, which is also
what a slowly produced body is. Issue 1293 asks for both, as histograms
by group and on the access log's JSON line.

hyper hands a request to the service when its head is parsed and does
not say when the head began to arrive. It writes a response body as it
is given pieces of it, and does not say how long a piece waited for the
client. So both had to be measured around hyper: the first at the
connection's stream, the second at the body.

The issue also counts, in the time reading a request, a body read in
full before dispatch. Since issue 1231 the edge reads no body whole
except an upload's (section 4.11), which it receives into the spool
before the request goes to a worker.

## Decision drivers

- No clock read for every read and write of a connection.

- A figure that is never another request's: one that is absent where
  it cannot be known is better than one that is sometimes wrong.

- No change to how hyper is driven.

## Considered options

For the first byte:

- The time the connection became readable after it was idle, from a
  wrapper of the connection's stream.

- Only the time receiving a body the edge reads before dispatch.

For the response:

- The time between handing hyper a piece of the body and hyper asking
  for the next.

- The time the connection's writes were pending, from the same wrapper
  of the stream.

## Decision outcome

- **The first byte is the first read that returns bytes after the edge
  last wrote to the client, or the first on the connection.** The
  stream each connection is served on is wrapped (`reading::Marked`).
  A write to the client sets a flag and clears the mark; a read that
  returns bytes with the flag set stores the time and clears the flag.
  The service takes the mark as hyper hands it a request, and the time
  from the mark to then is how long the head took to arrive. The clock
  is read once a request, on its first read, and a write costs a load
  of one flag.

- **It is taken for HTTP/1.x only.** A connection of HTTP/1.x carries
  one request at a time, and the edge writes one's response before it
  reads the next, so the first read after a write is the next
  request's. The requests of an HTTP/2 connection share its reads, so
  no read is one request's: a request over HTTP/2 has no figure.

- **A request that cannot be told apart has none.** A request
  pipelined behind another was read with it, before the first one's
  response was written: no read follows that write, the mark is
  empty, and the request has no figure. A read of a request's body
  after a 100 Continue sets the mark, and the response's writes clear
  it before the next request could take it.

- **An upload's reception is added.** The time `uploads::receive` took
  is added to the request's figure, or is the figure where there is no
  first byte time. It is the only body the edge reads before a request
  is sent on.

- **A held response is the time from handing hyper a piece of the body
  to hyper asking for the next, added up over the response.** The body
  of a worker's response is a stream hyper polls when it has room to
  write. The edge passes a BODY frame on in pieces of at most 64 KiB,
  so a large response is many pieces, and while the client does not
  read, hyper does not ask. The time is taken in the stream itself:
  set as a piece is yielded, added up as the next is asked for. When
  the client keeps up it is some microseconds a piece.

- **It is on the stream's side of compression and the toolbar.** Those
  wrap the body and ask for the next piece as hyper asks them, so the
  figure is the same; a compressor that holds input for a while asks
  sooner than hyper wrote, which shortens the figure and never
  lengthens it.

- **A response of one piece has none.** hyper may drop a body once its
  declared length is written, without asking again, so the wait to
  send the last piece is not always seen and is never counted. A
  response that went out in one piece has nothing between pieces, and
  has no figure: the histogram counts the responses that could be
  held, not every response at zero.

- **Only what a worker served.** A response from an HTTP upstream, a
  static file and a response the edge made have no figure for the
  response. The time reading the request is on every record of a
  client's own request, and not on a request the edge made itself or
  sent on by an internal redirect.

The second option for the response, timing pending writes at the
stream, would see the last piece's wait as well. It needs a clock read
for each write that returns pending and each that follows, on every
connection, and cannot say which request of an HTTP/2 connection was
held. It was not taken.

### Consequences

- Good: a slow upload, a head that trickles in and a client that
  takes a response slowly are each told apart from the application.

- Good: one clock read a request for the first, two a piece of the
  body after the first for the second, and nothing for a response of
  one piece.

- Bad: no time reading the request over HTTP/2, or for a pipelined
  request.

- Bad: the wait to send a response's last piece, or its only one, is
  not counted, so a response under 64 KiB that a client is slow to
  take shows nothing. The kernel's send buffer takes such a response
  whole in any case, and the edge is not held by it.

- Bad: the time reading a request is before the request's `total`
  starts, so it is not part of the total or of any phase, except an
  upload's reception, which is in `edge` as well.

## More information

Issues 1293, 518 and 507. Sections 4.11, 5.5, 11.1 and 11.2 of the
specification. ADR 0138 for the phases.
