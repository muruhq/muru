# ASGI applications

Muru serves ASGI applications over HTTP and WebSockets, in development
mode and under the daemon, with the `pathsend` and `zerocopysend`
extensions for sending files ([file hints](file-hints.md)). Response
trailers are not sent, except on [gRPC](grpc.md) calls.

Point `muructl run` at the ASGI callable, exactly as for WSGI:

```
muructl run app:application
```

Muru detects an ASGI application from its callable: a coroutine function,
or an object whose `__call__` is one. When detection cannot see it, for
example a class whose synchronous `__call__` returns a coroutine, declare
it with `--interface asgi`, or with `interface = "asgi"` in the project's
`[tool.muru]` table. A callable that is a coroutine function but is
declared `wsgi` is refused at start-up.

Either way, the callable must take the arguments the interface passes:
two for WSGI (`environ` and `start_response`), three for ASGI (`scope`,
`receive` and `send`). One that takes no required arguments is refused as
a likely application factory, naming the `factory` setting; a plain
function that takes three is refused rather than guessed at, naming
`interface = "asgi"`; and one declared `asgi` that takes two, or `wsgi`
that takes three, is refused as declared wrongly. A callable whose
arguments cannot be read, such as one taking `*args` or some written in
C, is taken as it is.

The start-up output says which interface the application is served with,
and the serving line reports the loop's concurrency instead of a thread
count:

```
muru.host[4242]: app:application is served as ASGI
muru: serving app:application on http://127.0.0.1:8080 with 1 worker of concurrency 1000
```

## One event loop per worker

Each worker runs one event loop on a thread of its own, started after the
fork: asyncio's, or [uvloop's](#running-on-uvloop) if the project asks
for it. Every request runs as a task on that loop, inside its own
`contextvars` context, so a context variable set during one request is
not seen by another. Up to `--concurrency` requests (default 1000) are in
flight on the loop at once; the edge queues beyond that, as it does for
threads, and answers 503 when the queue timeout passes.

`--sync-threads` (default 8) bounds the synchronous code a worker runs
for its loop at once. Both settings can also be given as `concurrency`
and `sync_threads` in `[tool.muru]`. Which threads run the code depends
on how it is called:

| Called through | Runs on | At once |
| --- | --- | --- |
| `asyncio.to_thread`, `loop.run_in_executor(None, ...)`, asgiref's `sync_to_async(..., thread_sensitive=False)`, the calls of a [WebSocket handler](handoff.md#websockets-as-callbacks) | the loop's own pool, threads named `muru-sync` | `sync_threads` |
| anyio's `to_thread.run_sync`, which Starlette and FastAPI use for `def` endpoints and dependencies | anyio's worker threads | `sync_threads`, which Muru sets as anyio's thread limit in place of its 40 |
| asgiref's `sync_to_async`, thread sensitive as it is by default | one thread shared by every such call, named `muru-sync-asgiref` | 1 |
| the same inside Django's ASGI handler, which is where a Django view's ORM calls run | a thread of the request's own | one for each request, so up to `concurrency` |

An application that sets anyio's thread limit itself, in its lifespan
startup, keeps its own figure. When every thread of a pool is busy, a
new call there waits for one while its request stays on the loop:
`muructl debug status` shows the fullest of the first three pools as
SYNC, and `muru_worker_sync_threads_busy` in the [metrics](metrics.md)
counts the busy threads of each. The per-request threads of Django's
handler are counted by neither.

## Running on uvloop

[uvloop](https://github.com/MagicStack/uvloop) is an event loop that takes
the place of asyncio's own. The `loop` setting chooses it. Muru does not
bring uvloop with it, so add it to the project's dependencies as well:

```toml
[project]
dependencies = ["starlette", "uvloop"]

[tool.muru]
loop = "uvloop"
```

The setting is `asyncio` or `uvloop`, and `asyncio` unless set. `--loop`
gives it to `muructl run`, `muructl serve` and `muructl deploy`, `muructl
app set` sets it [on the application](daemon.md#settings-on-the-application),
and a [worker group](worker-groups.md) can have its own. It is a setting of
a worker, so everything a worker serves runs on the one loop: ASGI
applications, [gRPC services](grpc.md) and the [handlers a WSGI application
hands requests to](handoff.md). A worker that serves only WSGI has no event
loop, and there the setting does nothing.

A release that asks for uvloop and cannot import it fails, and the release
before it goes on serving:

```console
$ muructl deploy shop /srv/shop --loop uvloop
muru: error: the host exited with exit status: 1 before its workers were ready: loop = "uvloop" needs the uvloop package in the project's environment; add it to the project's dependencies (No module named 'uvloop')
```

It never runs on asyncio's loop instead. `muructl check` finds this before a
deploy does.

uvloop takes a roughly fixed amount of CPU time off each request, whatever
the application does with it. So the gain is large for a handler that does
little but wait, and small for one that computes for a few milliseconds.
[Asyncio or uvloop](../performance/wsgi-and-asgi.md#asyncio-or-uvloop) has some
figures. Measure with your own application before you settle on it.

`muructl debug inspect` shows the loop each worker runs on. With `asyncio`
the loop comes from `asyncio.new_event_loop()`, so an event loop policy that
the application sets before its worker starts still decides what it is. A loop
that does not support `add_reader()`, which a worker needs to wake it, fails
the release with a message that names it. With `uvloop` the loop is uvloop's
own whatever the policy.

## Lifespan

The lifespan protocol runs once in each worker. Startup runs before the
worker accepts requests, after `post_fork` and the factory if there is
one, and before `on_ready`; an application that answers
`lifespan.startup.failed`, or raises after it has started handling the
lifespan, fails the worker, which is reported like any other start-up
failure. An application that raises before answering `lifespan.startup`
does not support lifespan, which is allowed, and is served without it.

Whatever the application puts in `scope["state"]` during startup is copied
into the `state` of every request's scope. Shutdown is sent when the
worker stops, after the requests in flight have finished and before the
`on_exit` hook.

## Request bodies and disconnects

The request body arrives through `receive()` as `http.request` messages,
the last with `more_body` false. A body sent without `Content-Length` is
buffered by the edge first, so the headers in the scope carry a
`content-length` for it. Once the response is complete, or the client has
gone away, `receive()` returns `http.disconnect`, and keeps returning it.

A response starts with `http.response.start` and ends with the
`http.response.body` whose `more_body` is false. Sending them out of
order, sending a second start, or sending anything after the response has
completed raises `RuntimeError` in the application. An exception before
the response has started is answered with the 500 error page, which
carries the traceback in development mode; one after output has reached
the edge ends the response short. A declared `Content-Length` is enforced:
output beyond it is dropped, and a body that ends short of it is reported
in the log. Returning from the application without completing a response
is a 500 too.

## WebSockets

A WebSocket upgrade reaches the application as a `websocket` scope, with
`websocket.connect` as the first message from `receive()`. Send
`websocket.accept`, with a `subprotocol` and `headers` if you like, and
the edge completes the handshake; from then on each `websocket.receive`
carries one whole message as `text` or `bytes`, and each `websocket.send`
goes out as one. The edge owns the wire protocol: pings, pongs, masking
and fragments never reach the application.

Closing works in both directions. `websocket.close` with a `code` and
`reason` closes the client's socket with them; a client that closes, or
goes away, shows up as `websocket.disconnect` with its `code` (1006 for a
client that vanished without closing). Returning from the application
closes an open socket with 1000, and an exception closes it with 1011.
Sending `websocket.close` before accepting declines the handshake with
403, as does returning without accepting; to decline with a response of
your own, send `websocket.http.response.start` and
`websocket.http.response.body` instead.

A message from the client larger than 1MB closes the socket with 1009.
A project asks for another size with `websocket_max_message_size`, in
its `[tool.muru]` table for every socket, or in a
[`[[tool.muru.requests]]` rule](request-settings.md) for the paths that
need it:

```toml
[tool.muru]
entrypoint = "chat.asgi:application"

[[tool.muru.requests]]
paths = ["/collab"]
websocket_max_message_size = "16MB"
```

A socket opened under `/collab` takes messages of up to 16MB, and every
other socket 1MB. The size holds under `muructl run`, `muructl serve`
and the daemon. The operator caps what a project may ask, as for the
[other limits on a request](timeouts.md#the-operators-caps): 64MB
unless a `limits` table, `--websocket-max-message-size` or
`MURU_SERVE_WEBSOCKET_MAX_MESSAGE_SIZE` sets another cap, and a size
that a cap lowers is reported as the application starts. Each message
is held whole in memory, at the edge and in the worker, so a transfer
larger than a few megabytes belongs on an [upload](uploads.md). The
limit is on what the client sends: a message the application sends is
not bounded by it.

The edge pings a client that has been quiet for 30 seconds and closes a
socket that stays silent for five minutes, answering no ping, with 1001.
A client that takes nothing of what it is sent for five minutes is given
up on, and the application gets `websocket.disconnect` with 1006. Open
sockets count against the worker's `--concurrency`, not against any
thread count.

A worker that stops, because its release is drained or replaced or the
worker itself is recycled, closes its open sockets with 1001 ("the server
is going away") after the `websocket_drain_grace` timeout, none by
default: the application gets `websocket.disconnect` with 1001 and the
client the same close, after which it can reconnect to the release that
serves. [Stopping a worker](timeouts.md#stopping-a-worker) has the
sequence.

## Watching WebSockets

A WebSocket's handshake is logged and counted as a request when the
application accepts it, and the open socket is then counted on its own
until it closes, when the [access log](logging.md#the-access-log) gets a
second line saying who closed it, with what code, and what passed each
way. The [metrics](metrics.md) have the open sockets as
`muru_websocket_connections`, the closes by outcome and how long sockets
stayed open, and the [dashboard](dashboard.md) shows them beside the
requests.

Under the daemon, `muructl websockets` counts the open sockets by
endpoint. Path segments that look like identifiers (numbers, UUIDs,
ULIDs, long hex or long tokens of letters and digits) are counted as
`{id}`, and a segment with more than twenty distinct values under the
same parent as `*`, so a socket per chat room is one row:

```console
$ muructl websockets
APP              ENDPOINT                                   OPEN
chat             /ws/rooms/{id}                              480
chat             /ws/notify                                   20
$ muructl websockets chat --list --limit 2
OPENED                 FOR       RELEASE   ROUTE   PATH             CLIENT         RECEIVED   LAST-RECEIVED   SENT   LAST-SENT   WORKER   REQUEST-ID
2026-10-27T05:42:23Z   12m 4s    chat@r3   /ws     /ws/rooms/1844   203.0.113.9    12         4.2s            40     0.3s        0        01M5P6WZD3740HFT2N80MAV4YV
2026-10-27T05:42:31Z   11m 56s   chat@r3   /ws     /ws/rooms/2013   198.51.100.4   3          11m02s          9      11m01s      1        01M5P6WZE1740HFT2N80MAV4YV
(2 of 500 open shown; --limit shows more)
```

`LAST-RECEIVED` and `LAST-SENT` are how long ago the last message went
each way, and `-` before the first. `--detail` with `--list` adds the
threads that run synchronous code for each socket, by their Python
identifiers, which its worker is asked for.

`muructl status` and `muructl release show` give how many are open, which
is what keeps a [draining](daemon.md#releases) release's workers busy.

## Frameworks

Starlette, FastAPI and Django's ASGI handler run unchanged; the
[Starlette and FastAPI](starlette-and-fastapi.md) page has the details.

## What the scope contains

The [ASGI scope reference](../reference/asgi-scope.md) lists every key,
including Muru's own under `scope["extensions"]["muru"]`.
