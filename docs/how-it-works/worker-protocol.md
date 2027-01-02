# The worker protocol

The edge and each worker talk over a private link, a Unix socket the
worker listens on. Your application never sees it: it gets an ordinary
WSGI environ or ASGI scope, and its response goes back the same way.
This page says what the link means for an application, then how it
works.

## What the application receives

The edge parses and checks the request, then sends it on in parts: the
method, path, query and headers, the client's and server's addresses,
the scheme, HTTP version and TLS details, the request id, the mount it
matched and its deadline. The worker builds the environ or scope from
them, without hop-by-hop headers such as `Transfer-Encoding`. The
[WSGI environ](../reference/wsgi-environ.md) and
[ASGI scope](../reference/asgi-scope.md) references list every key.

## Request bodies

A body with a `Content-Length` streams to the worker as it arrives, and
the application reads it when it chooses, from `wsgi.input` or
`receive()`. Little is held in between, so a slow reader slows the
upload. A body sent without a length (chunked) is answered 411 unless a
[rule](../howto/request-settings.md#bodies-sent-without-a-length) has
the application take it, and then it streams the same way, with no
length: the application reads to the end of the body.

When a body stops before its end, because the client went away or
stopped sending, a WSGI application's read of `wsgi.input` raises
`OSError`, and an ASGI application receives `http.disconnect`.

A client that sends `Expect: 100-continue` over HTTP/1.1 is told to go
ahead when the application first reads the body. On a route with
[uploads](../howto/uploads.md) set, the edge stores the files first,
and the application gets them already on disk.

## Bodies the application does not read

An application may answer without reading the body: a 401 on an upload
endpoint, a redirect, a 404. When the response ends first, the edge
stops sending the body, the worker drops what it had not read, and the
link is ready for the next request at once.

Over HTTP/1.1 the edge then reads and discards the rest of the body
from the client, up to 1 MiB within 2 seconds, so the connection stays
open. A larger or slower remainder, or a client still waiting for its
`100 Continue`, gets `Connection: close` on the response. An HTTP/2
connection is kept either way.

## Streaming and flushing

The worker gathers small pieces of a response before sending them, so
an application that yields a thousand short strings does not cost a
thousand writes. The first piece goes out at once with the response
head; after that, pieces are held until 16 KiB has gathered or 10 ms
has passed, whichever comes first, even while the application is busy.

A response with `Content-Type: text/event-stream`, or any response with
`X-Accel-Buffering: no`, is sent piece by piece instead, and
[compression](../howto/compression.md) flushes after each piece. Such a
response is exempt from the soft and hard
[timeouts](../howto/timeouts.md), though `response_idle`, 60 seconds
between pieces by default, still applies.

A slow client holds back the application. When the edge cannot write to
the client it stops reading from the link, the worker's sends wait with
the GIL released, and the application's next yield or `send()` waits.
Nothing is buffered without bound: up to 256 KiB of a response waits in
the worker, besides what the sockets hold. A client that takes nothing for the
`response_idle` timeout is
[cut off](../howto/timeouts.md#clients-that-stop-reading), and the
application is told as when a client leaves.

When the client goes away, an ASGI application's `receive()` returns
`http.disconnect`. A WSGI application finds out only through its
output: the iteration of its response stops after the next piece it
yields. One that is computing or waiting before it has a response goes on
until it does, since nothing can safely stop a thread.

The request keeps its place in the worker until the worker is done with
it, because the thread or the task is as busy as it was, and another
request sent there would only wait behind it. A request whose client
leaves before the application has started on it is never started, whether
it was waiting at the edge for a worker or in the worker for a thread or
the event loop.

## WebSockets

A WebSocket upgrade reaches an ASGI application as a `websocket` scope.
When the application accepts, the edge completes the handshake, and
from then on handles the masking, fragments, pings and pongs: the
application sends and receives whole messages. A WSGI application takes
WebSockets by [handing them to ASGI](../howto/handoff.md); without
that, an upgrade is an ordinary request.

An open WebSocket keeps a place among its worker's event loop
`concurrency` for its life, so size that for the sockets you hold open
as well as the requests. A
[mount with `max_connections`](../howto/mounts.md#limits-of-an-asgi-mounts-own)
counts its open sockets apart instead.
[ASGI applications](../howto/asgi.md#websockets) has the close codes,
message size and idle timeouts.

## Files

When an application responds with a file, through `wsgi.file_wrapper`,
the ASGI `http.response.pathsend` and `http.response.zerocopysend`
extensions, or an `X-Muru-Sendfile` header, the worker hands the open
file to the edge, which sends the bytes to the client itself. The
application's thread or task is free once the file is handed over, and
no copy of it passes through Python. [File hints](../howto/file-hints.md)
describes each form.

## What the hop costs

Every request crosses from the edge process to a worker process, which
costs one more copy of each byte and a small, fixed amount of work per
request. Files sent by the edge and stored uploads skip the copy. The
edge, a process of its own, keeps serving clients while workers are
started, recycled and replaced, and a slow request in Python never
stalls another client's connection.
[Throughput](../performance/throughput.md#what-muru-costs-a-request)
says what the hop adds to a request and when that matters.

## How the link works

The edge keeps a pool of connections to each worker. A connection
carries one request at a time, from its head to the end of its
response, and is then ready for the next. Connections are opened as
they are needed and kept open, and an idle one costs next to nothing.

In the `HELLO` frame that opens a connection, the worker states its
slots, the requests it runs at once: its `threads`, its event loop's
`concurrency`, and the slots of its mounts. The edge never has more
requests at a worker than that, so there is nothing to tune on the
edge's side. [Mounts](../howto/mounts.md#how-requests-are-counted) says
how each request is counted.

The edge sends a request that runs on a thread to the worker in its
group with the most free slots. A request that runs on an event loop
goes to the worker whose loop has the fewest requests, not counting the
WebSockets and event streams it holds open, and of workers level on
those, to the one holding the fewest of such connections. So open
connections spread over the workers, and a worker holding many idle
ones is not passed over for it. A worker with no free slot is never
chosen before one that has one.

A request that finds every slot of its group taken waits at the edge
for the first slot to free on any of the group's workers, up to the
`queue` timeout, 5 seconds by default, and is then answered 503
`queue_timeout`. While the workers are [far
behind](../howto/timeouts.md#when-the-workers-are-behind) it may wait for a
fifth of that, and one that would not be reached in time is answered 503
`queue_too_slow` at once. When as many wait as [may wait at
once](../howto/timeouts.md#how-many-requests-may-wait), it is answered 503
`queue_full` and does not wait. Requests waiting on a worker are given its slots in the
order they arrived.

Everything on the link is a frame: a 6 byte header giving its length,
kind and flags, then its content. A request uses these:

| Frame | From | Carries |
| --- | --- | --- |
| `REQUEST` | edge | The request's head |
| `BODY` | either | A piece of the request or response body |
| `CONTINUE` | worker | The application has started reading the body |
| `RESPONSE` | worker | The response's status and headers |
| `FILE` | worker | A file for the edge to send, by its descriptor |
| `END` | either | The end of the body that way, with any trailers |
| `ABORT` | edge | The client has gone, or the response ended first |
| `MESSAGE`, `CLOSE` | either | A whole WebSocket or gRPC message; a WebSocket's close |
| `STOPPING` | worker | The worker takes no more requests |
| `HOLD` | worker | A debugger holds the request at a breakpoint, or has let it go |
| `THREAD` | worker | The application thread a request has been on for a fifth of a second |
| `TOTALS` | worker | What the request waited for: the GIL, garbage collections and the event loop |

The request's head says when the edge wrote it, and the response's
head says how long each step in the worker took before the application
produced it, which is how the [metrics](../howto/metrics.md#where-a-requests-time-goes)
can say where a request's time went.

The two directions are independent: an application can start its
response before it has read the body. A request that a stopping worker
has not started goes to another worker, as
[worker recycling](../howto/recycling.md#what-happens) describes.

```mermaid
sequenceDiagram
  participant C as Client
  participant E as Edge
  participant W as Worker
  C->>E: request
  E->>E: choose a worker, take a connection
  E->>W: REQUEST
  C->>E: body
  E->>W: BODY pieces, then END
  W->>W: application runs
  W->>E: RESPONSE
  W->>E: BODY pieces, then END
  E->>C: response
  E->>E: connection back in the pool
```
