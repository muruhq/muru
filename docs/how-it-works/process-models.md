# Process models, threads and the GIL

Your application's code runs in worker processes. How many requests a
worker serves at once depends on whether the application is WSGI or
ASGI, and on a few settings. This page says what runs your code in a
worker and how to choose the numbers.

## Host and workers

`muructl run` starts one worker unless told otherwise, and says how many
it serves with:

```
muru: serving shop.wsgi:application on http://127.0.0.1:8080 with 1 worker of 4 threads
```

`processes = 2` in the project's `[tool.muru]` table, or `--processes 2`
on the command line, gives two. `muructl status --processes` shows them
as a tree, each worker under the host it was forked from.

The host imports your application once and forks the workers from it,
so each worker starts with the application already imported. The host
never serves a request: it starts workers, and replaces one that exits,
crashes or is recycled. Before each fork it freezes Python's garbage
collector, so a worker's collections leave the memory it shares with
the others alone. When the import leaves something behind that a fork
would break, such as an open connection or a running thread, each
worker imports the application itself instead.
[Preload and fork safety](preload.md) says more.

Under the daemon, a [scaling policy](../howto/scaling.md) can change
the number of workers while the release serves.

## WSGI: a pool of threads

A WSGI worker runs up to `threads` requests at once, 4 unless set. A
request beyond that waits at the edge, not inside Python, for a thread
to free, and is answered 503 when its
[queue timeout](../howto/timeouts.md) passes. In
`muructl status --processes`, a worker's BUSY column shows how many of
its threads hold a request.

The threads are created when the worker starts and kept for its life,
and a request runs on whichever is idle. That gives three things to
rely on:

- **Thread-local storage lasts.** A connection or cache kept in a
  `threading.local` is reused by every request that lands on that
  thread.

- **Context variables do not.** Each request runs in a fresh copy of the
  thread's `contextvars` context, so a value set during one request,
  such as a request id bound into a logger, is gone when the next runs.

- **Blocking is fine.** A thread waiting on a database or a socket holds
  only itself. While it waits for the request body, or for a slow client
  to take the response, it lets go of the interpreter so other threads
  run.

## ASGI: one event loop per worker

An ASGI worker runs up to `concurrency` requests at once, 1000 unless
set, and says so when it starts:

```
muru: serving app:application on http://127.0.0.1:8080 with 1 worker of concurrency 1000
```

Each worker runs one event loop on a thread of its own, started after the
fork, and every request is a task on it with its own `contextvars`
context. The loop is asyncio's, or uvloop's with
[`loop = "uvloop"`](../howto/asgi.md#running-on-uvloop). An open WebSocket holds one of the `concurrency`
places for as long as it is open.

Synchronous code run through `asyncio.to_thread`, or as a `def`
endpoint in Starlette or FastAPI, runs on threads beside the loop, up
to `sync_threads` at once, 8 unless set;
[ASGI applications](../howto/asgi.md) lists the other ways and their
threads. Code that blocks on the loop itself holds every request in the
worker. The GIL/LAG column of `muructl status --processes` shows the
loop's lag, and a loop stalled for 10 seconds gets its worker
[replaced](../howto/timeouts.md#the-loop-stall-timeout).

## Choosing processes and threads

The table is a summary. [WSGI and ASGI under
load](../performance/wsgi-and-asgi.md) measures which model suits which load
and how the wrong fit shows, and [Free
threading](../performance/free-threading.md) covers the last row.

| Model | Settings | Suits |
| --- | --- | --- |
| Threaded WSGI | several processes, several threads each | Most WSGI applications, which spend their time waiting on databases and services |
| Process per request | many processes, `threads = 1` | Code that is not thread-safe, and CPU-bound views |
| Async ASGI | several processes | ASGI applications, many idle connections, WebSockets |
| ASGI with synchronous views | several processes, `sync_threads` for the views | ASGI frameworks running `def` views |
| Free-threaded WSGI | fewer processes, more threads | Views that compute on data of their own, on a free-threaded interpreter |

Processes keep failures apart: a crash, a leak or a stuck request takes
down one worker, and the host replaces it. Threads are cheaper and share
caches and connection pools, but on a regular interpreter they take
turns running Python, so more threads help a worker that is waiting and
not one that is computing.

Muru measures which of these holds a worker back. The GIL/LAG column of
`muructl status --processes` shows how long a WSGI worker's threads wait
for the interpreter, and under the daemon `muructl scale status` gives
each worker group a diagnosis, such as "GIL bound" or "I/O bound with
exhausted slots", with the setting to change:
[watching and overriding](../howto/scaling.md#watching-and-overriding)
lists them.

An application whose paths need different numbers can split them into
[worker groups](../howto/worker-groups.md), for example many threads for
a cheap status endpoint and single-threaded processes for a report
generator, all forked from the same host.

## The GIL switch interval

When one thread of a worker is computing in Python and another is ready
to run, the interpreter makes the first give up the GIL after the
*switch interval*, 5 ms unless something changes it. So a thread that
comes back from a short wait, such as a query or a sleep, waits about
one interval for each thread that is computing beside it, and pays that
after every wait it makes.

`switch_interval` shortens it:

```toml
[tool.muru]
switch_interval = "2ms"

[tool.muru.groups.reports]
paths = ["/reports"]
switch_interval = "5ms"
```

It is worth trying for a worker whose threads both compute and make
short waits, with 1 to 2 ms as the range to start from. It does not
raise throughput. It moves waiting from the requests that wait often to
the ones that compute for long, whose slowest responses take longer, and
well under a millisecond the switching itself costs throughput. A worker
whose requests only compute is helped by more processes with fewer
threads each, and one whose requests only wait has nothing to wait
behind.

A worker group without its own takes the application's, which comes from
`muructl deploy`, `muructl run` or `muructl serve` with
`--switch-interval`, from [the application's
settings](../howto/daemon.md#settings-on-the-application), or from the
project's `[tool.muru]` table, in that order. With none of them it is
Python's own. The shortest is a microsecond, `0.001ms`.

An application whose own code calls `sys.setswitchinterval` keeps the
value it set, over every one of these, and the log says so once for each
group whose setting it replaced. There is one case Muru cannot see: an
application that is [imported before the fork](preload.md)
and sets the very value already in force is taken to have set none, so a
worker group's own `switch_interval` applies over it. A value set in the
`post_fork` hook always holds.

`muructl debug inspect` shows the interval in force in each worker. On a
free-threaded interpreter it does nothing.

## The GIL and free-threaded Python

On a regular interpreter only one thread in a process runs Python at a
time. Threads still pay off for WSGI because most of a request is spent
waiting, and a waiting thread lets the others run. Computing in parallel
needs more processes.

On a free-threaded interpreter, 3.14t or 3.15t, threads run Python in
parallel, and one worker with many threads can use every core. Ask for
one as for any interpreter, with `--python 3.14t` or `python = "3.14t"`
in `[tool.muru]`, as [Interpreters and
environments](../howto/interpreters.md) describes; a version without
`t`, such as `3.14`, means the build with the GIL. The same application
code runs on both kinds of build. Importing an extension module that
does not declare itself safe without the GIL turns the GIL back on, and
`muructl debug inspect` says for each worker whether it runs
free-threaded.

## WSGI and ASGI in one application

One release can serve both interfaces, and a worker that does has
application threads and an event loop. [Mounts](../howto/mounts.md)
send each path to a WSGI or an ASGI application, decided at the edge.
WSGI requests count against `threads` and ASGI requests against
`concurrency`, so neither side takes the other's places.

When the choice belongs in code, a request can be handed across after it
has started. This is how a WSGI application takes WebSockets: with
`handoff = "asgi"` in its settings, a view hands the upgrade to an ASGI
application, here Muru's adapter that calls methods on an object, and
the view's thread goes back to the pool:

```python
from muru.asgi import websocket


class Chat:
    def on_connect(self, ws):
        rooms.join(ws, "lobby")

    def on_receive(self, ws, message):
        for peer in rooms.members("lobby"):
            peer.send(message)

    def on_disconnect(self, ws, code, reason):
        rooms.leave(ws)


chat = websocket.Handler(Chat(), subprotocol="chat")


def application(environ, start_response):
    bridge = environ["muru.wsgi_to_asgi"]

    if not bridge.is_websocket:
        start_response("426 Upgrade Required", [("Content-Type", "text/plain")])
        return [b"websocket required\n"]

    return bridge.handoff(chat)
```

The calls for each socket run in order on the `sync_threads` pool, and
an idle socket holds no thread. An ASGI application with
`handoff = "wsgi"` hands requests the other way.
[Handing requests between WSGI and ASGI](../howto/handoff.md) covers
both directions, framework views and how handed requests are counted.
