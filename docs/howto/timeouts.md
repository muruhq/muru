# Timeouts

Every timeout has a name, a default, and a response the client sees when
it fires. Change one with `--timeout NAME=DURATION`, repeatable, where a
duration is `250ms`, `2s` or a bare number of seconds:

```
muructl run app:application --timeout deadline=30s --timeout queue=2s
```

| Name | Default | Measured | When it fires |
| --- | --- | --- | --- |
| `header_read` | 30s | from the connection's first byte to a complete request head | the connection is closed |
| `queue` | 5s | from arrival to a worker thread picking the request up | 503 `queue_full` with `Retry-After: 1`, or `cold_start_timeout` when the group had no worker and none started |
| `deadline` | 300s | from arrival to the response head | 504 `deadline`; the worker is told to abandon the request |
| `body_idle` | 60s | between two chunks of a streamed request body | 408 `client_timeout` if no response has started |
| `response_idle` | 60s | between two chunks of a streamed response | the response is cut off and the connection closed |
| `keep_alive` | 20s | an idle keep-alive connection waiting for its next request | the connection is closed (see the [connections guide](connections.md)) |
| `keep_alive_proxy` | 75s | the same, for a trusted proxy's connection | the connection is closed |

`queue` is the one to tune when the application is overloaded: a short
queue timeout turns a backlog into fast 503s with a `Retry-After`, which
load balancers and clients handle better than slow successes. `deadline`
bounds the slowest acceptable request; the access log shows `app=` time per
request, so the right value is the slowest legitimate one plus margin.

## Under the daemon

The daemon's configuration file sets the timeouts for the node in its
`[limits]` table, where the first five are `header_read_timeout`,
`queue_timeout`, `request_deadline`, `body_idle_timeout` and
`response_idle_timeout`:

```toml
[limits]
request_deadline = "60s"
queue_timeout = "5s"
```

A [virtual host](virtual-hosts.md#settings-for-a-hosts-routes) and a
route each take a `timeouts` table with the last four of those, for the
requests they serve. A key set on the route is used, else the host's, else the
`[limits]` table's, else the default, unless [the application sets its
own](#with-the-application):

```toml
[host.api]
names = ["api.example.com"]
timeouts = { request_deadline = "30s", queue_timeout = "2s" }

[[route]]
host = "api"
app = "api"

[[route]]
host = "api"
path = "/reports"
app = "api"
timeouts = { request_deadline = "120s" }
```

A request for `/reports/monthly` has 120 seconds and waits at most 2
seconds for a worker; every other request for the host has 30 seconds.
The limits are those of the route the client's request matched: an
[internal redirect](internal-redirects.md) to another route keeps them.
`header_read_timeout` is read before the request names its host, so it
is set for the node, or for a
[listener](connections.md#a-listeners-own-limits). `muructl deployment show --effective` lists each
route's timeouts with where each came from.

## With the application

Timeouts are of two kinds. Those about a request say how long it may
wait, run and pause: `queue_timeout`, `request_deadline`,
`body_idle_timeout` and `response_idle_timeout`, with its largest body,
`max_body_size`. Those about a worker say when it is interrupted,
replaced, started and stopped, and are the rest of this page.

An application sets the ones about a request in the `[tool.muru]` table
of its project, for every request, and in
[`[[tool.muru.requests]]` rules](request-settings.md) for some of them:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
max_body_size = "5MB"
timeouts = { request_deadline = "20s" }

[[tool.muru.requests]]
paths = ["/reports"]
timeouts = { request_deadline = "300s" }

[[tool.muru.requests]]
paths = ["/uploads"]
max_body_size = "500MB"

[tool.muru.groups.reports]
paths = ["/reports"]
processes = 2
timeouts = { queue_timeout = "30s" }
```

| Where | Keys | For |
| --- | --- | --- |
| `[tool.muru]`, or a release's table in an applied file | `max_body_size`, and `queue_timeout`, `request_deadline`, `body_idle_timeout` and `response_idle_timeout` in `timeouts` | every request no rule covers |
| a [`[[tool.muru.requests]]` rule](request-settings.md) | the same | the requests the rule covers |
| a [worker group](worker-groups.md) | `queue_timeout` in `timeouts` | how long a request waits for one of the group's workers |

A request's limit is the first of these that sets it:

1. its route;
2. the rules that cover it, in [their order of rank](request-settings.md#which-rule-wins);
3. for `queue_timeout`, the worker group that serves it;
4. the release;
5. its virtual host;
6. the daemon's `[limits]` table;
7. the default.

Here a request under `/reports` has 300 seconds wherever it is routed
from, unless its route sets a deadline of its own, and waits up to 30
seconds for one of the group's two workers. A host's `request_deadline`
applies only to applications that set none. `muructl deployment show
--effective` lists what each release, rule and group sets beside the
routes:

```
#   shop@r7: max_body_size = 5MB (the release)
#   shop@r7 requests /reports: timeouts.request_deadline = 300s (the requests rule)
#   shop@r7 group reports: timeouts.queue_timeout = 30s (the worker group)
#   route shop /: timeouts.request_deadline = 20s (release shop@r7)
```

`muructl run` and `muructl serve` read the same keys from the project,
beneath their own flags: `--max-body-size` and `--timeout deadline=30s`
replace the table's values for the release, and a rule's own still apply
to the requests it covers. `muructl deploy` takes them from the source's
table, and they are part of the release, as its other settings are.

## Past the deadline

A request past its deadline keeps running in the worker after the client
has been answered, unless a soft timeout interrupts it or a hard timeout
replaces its worker. Both are off by default.

The host raises the event `request.past_deadline` (warning) once for
each such request, within a second or two of its deadline, naming the
worker, the request and where its thread was, when the worker answers
for its stacks within a second:

```
request.past_deadline: worker 0 (pid 41213): request 01J9Z3 GET /report is past its deadline, 300.0 s after the worker took it at report.py line 88 in totals, called from report.py line 40 in report; the client was answered 504 and the request goes on in the worker
```

`muructl requests --list` no longer lists a request the client has been
answered for, but its thread is still held: `muructl debug status`
counts it under THREADS and THREAD-OLDEST, and `muructl debug stacks`
shows where it is. A streaming response or a WebSocket, which the
deadline stops bounding once the response starts, raises no event.

The application can see
the deadline coming: `environ["muru.deadline"]`, or `deadline` in an
ASGI scope's `extensions["muru"]`, is when the edge gives up, in seconds
since the epoch, so a handler can skip work it has no time left for:

```python
import time

def application(environ, start_response):
    if environ["muru.deadline"] - time.time() < 2:
        ...  # answer from the cache instead
```

## The soft timeout

The soft timeout interrupts a request where it is. A watchdog in each
worker checks its requests in flight every 100 ms and, when one has run
past the timeout, raises `muru.RequestTimeout` in the thread serving it,
or cancels the task of an ASGI request. The exception is raised at the
next line of Python the thread runs: a thread waiting in `wsgi.input`
for the request body is woken at once, and one inside a C call, such as
a database driver waiting for a row, sees it when the call returns. The
worker writes the traceback to its log, which shows where the request
was when it was interrupted, and answers 504 `soft_timeout` unless the
response had already started, in which case the response is cut off.
The worker goes on serving.

`muru.RequestTimeout` is a `BaseException`, not an `Exception`, so a
handler that catches `Exception` to log and carry on does not swallow
it. An application that wants to answer for itself catches it by name:

```python
import muru

def application(environ, start_response):
    try:
        rows = run_report()
    except muru.RequestTimeout:
        start_response("503 Service Unavailable", [("Content-Type", "text/plain")])
        return [b"the report took too long; try a narrower date range\n"]
    ...
```

For an ASGI application the task is cancelled, so the application sees
`asyncio.CancelledError` at its next `await`, and its `finally` blocks
and context managers run as they do for any cancellation.

| Name | Default | Measured | When it fires |
| --- | --- | --- | --- |
| `soft` | off | from the request reaching the worker | the request is interrupted and answered 504 `soft_timeout` |

```
muructl run app:application --timeout soft=30s
muructl deploy shop /srv/shop --timeout soft=30s --timeout hard=60s
```

Streaming responses and WebSockets are exempt: once a response head goes
out with `Content-Type: text/event-stream` or `X-Accel-Buffering: no`,
or a WebSocket is accepted, the request runs as long as it needs to and
counts toward neither the soft nor the hard timeout. A streamed
response is bounded instead by `response_idle`, in the table above, and a
WebSocket by its pings and idle close, which the
[ASGI guide](asgi.md#websockets) describes.

## The hard timeout

The host watches its workers, each of which reports once a second how
long its oldest request has been running. A request past the hard
timeout is treated as stuck: the worker is taken out of routing at once,
every thread's stack is written to the log (with `faulthandler`, which
needs no cooperation from the stuck thread), a fresh worker is forked on
a new socket and the edge routes to it as soon as it listens. The stuck
worker gets `hard_drain_grace` to finish its other requests, is then told
to stop, and is killed `shutdown_timeout` later if it has not. The stuck
request cannot finish, so its client is answered at once, `504` with the
reason `hard_timeout`, rather than when the worker is finally killed, and
a `worker.timeout_killed` event records what happened.

In a development run, the record of a request that ran past the soft
timeout or its deadline, or whose worker was killed, holds the stacks
captured then, in the [toolbar's Errors panel](toolbar.md#evidence-of-a-timeout-or-a-killed-worker).

| Name | Default | Measured | When it fires |
| --- | --- | --- | --- |
| `hard` | off | from the request reaching the worker | the worker is replaced |
| `hard_drain_grace` | 10s | from the worker leaving routing | the worker is told to stop |
| `websocket_drain_grace` | 0s | from the worker being told to stop | its open WebSockets are closed with 1001 |
| `shutdown` | 5s | from the worker's WebSockets being closed | the worker stops waiting for its requests |
| `exit_grace` | 2s | from the worker no longer waiting for its requests | the worker is killed |

```
muructl run app:application --timeout hard=60s
muructl deploy shop /srv/shop --timeout hard=60s --timeout hard_drain_grace=5s
```

In a project's `[tool.muru]` table or a declared release they are the
`timeouts` table, written as durations:

```toml
[tool.muru.timeouts]
soft_timeout = "30s"
hard_timeout = "60s"
hard_drain_grace = "10s"
websocket_drain_grace = "0s"
shutdown_timeout = "5s"
exit_grace = "2s"
loop_stall_timeout = "10s"
gil_stall_timeout = "30s"
start_timeout = "120s"
```

A [worker group](worker-groups.md#timeouts-memory-and-recycling-per-group) can
set the soft, hard, hard drain grace, loop stall, GIL stall and start
timeouts for itself, so that a group of slow paths has long ones while
the rest of the application keeps short ones. A group sets no deadline:
`request_deadline` and the idle timeouts are a request's, set in a
[rule](request-settings.md) with the group's `paths`.

Set the hard timeout above the edge's `deadline`, so that a slow request
is answered 504 by the edge first and only a request that never returns
costs a worker, and at least 5 seconds above the soft timeout, which
`muructl` and `muructl apply` check: the hard timeout is the backstop for
a request the soft timeout could not interrupt, such as one stuck in a C
call that never returns. The [worker recycling guide](recycling.md)
describes the replacement itself, which is the same path a recycled
worker takes.

## Starting a worker

A worker takes requests once it has said it is ready, which it does as
soon as it serves: after the `post_fork` and `on_ready` hooks, the
application's factory and lifespan startup. A worker started in place of
one that crashed, a replacement and a worker a scale-out adds each
listen on a socket of their own, and the edge is given that socket only
then, so no request waits on a worker that is still starting.

A worker that has not said it is ready within the start timeout,
counted from its fork, has its threads' stacks written to the log and is
killed, with a
`worker.exited` event whose reason is `start_failed`. It is started
again, and counts as a failed start, as a worker that exits as it starts
does: three in a row stop the release, or give up a worker of an
[optional group](worker-groups.md).

The start timeout also bounds a release's start. `muructl run`,
`muructl serve` and the daemon wait for a release's workers to be ready
for the longest start timeout of the release and of its groups that are
not optional, from its host's start, and the release fails to start if
they are not. A release with `before_fork` commands is given its start
timeout to load the application before the commands run, and the same
again for its workers once the commands have passed.

| Name | Default | Measured | When it fires |
| --- | --- | --- | --- |
| `start` | 120s | from the worker's fork to its first report | the worker is killed as a failed start |

```
muructl run app:application --timeout start=5m
muructl serve --timeout start=5m
muructl deploy shop /srv/shop --timeout start=5m
```

It is `start_timeout` in a `timeouts` table, at least 1 second. A group
whose application imports slowly can have a longer one than the rest:

```toml
[tool.muru.timeouts]
start_timeout = "5m"

[tool.muru.groups.reports]
paths = ["/reports"]
timeouts = { start_timeout = "10m" }
```

A `before_fork` command has its own timeout, and a managed server's
instances have their readiness timeout.

## Stopping a worker

Every worker stops the same way, whether its release is drained, rolled
back from or stopped, or the worker is recycled, scaled in or replaced
after a hard timeout. Told to stop, it takes no new requests and runs
the `on_drain` hook. Its open WebSockets keep running for
`websocket_drain_grace`, then the worker closes each with 1001 ("the
server is going away"): the application's handler gets
`websocket.disconnect` with 1001, the client gets the same code and can
reconnect to the release that serves, and the close is counted as
`drained`. What is still running then gets `shutdown_timeout`. When that
is up, the worker stops waiting for its requests and does its shutdown
work: lifespan shutdown, the `on_exit` hook and the callbacks registered
with `atexit`. `exit_grace` is the time for that work. It is added to the other two and it always applies, so a
worker is gone at most `websocket_drain_grace` plus `shutdown_timeout`
plus `exit_grace` after it was told to stop, and the host kills it if it
is still there then. A worker that finishes sooner exits sooner, and
time its requests did not use is there for its shutdown work too.

`shutdown_timeout` covers the worker's threads as it does its event
loop. A thread still running a request when it is up is left behind and
ends with the worker.

Stopping as part of a whole shutdown, a worker can be told to stop with
less than its budget left: the edge has already waited for the requests,
inside the shutdown's own budget. The host tells it how long it has, and
the worker stops waiting for its requests in time to leave `exit_grace`
for its shutdown work, so that work still runs.

An application whose lifespan shutdown does not finish before the worker
would be killed gets a line in the log saying that it did not complete
lifespan shutdown in time, and its task is cancelled. The `on_exit` hook
then still runs.

A grace longer than nothing lets a socket finish what it is doing, such
as a message being sent; most clients reconnect on 1001 at once, so the
default closes sockets as soon as the worker is told to stop.

## The loop stall timeout

An ASGI application's requests share one event loop in each worker, so
code that blocks without awaiting, a `time.sleep` or a synchronous
database call in an `async def`, holds every request in the worker. The
loop beats twice a second, and a watchdog outside Python notices when it
has not beaten for the loop stall timeout. The worker is then replaced
as for the hard timeout, stacks and all, with a `worker.loop_stalled`
event before the `worker.timeout_killed` one, and every request it held
is answered at once, `502` with the reason `worker_stalled`, since none
of them can finish. The GIL stall timeout below answers them the same
way.

| Name | Default | Measured | When it fires |
| --- | --- | --- | --- |
| `loop_stall` | 10s | since the event loop last ran | the worker is replaced |

```
muructl run app:application --timeout loop_stall=5s
```

A worker being debugged is pinned, so a `breakpoint()` in a coroutine,
which holds the loop while it waits, does not cost the worker.

## The GIL stall timeout

A worker can stop running Python altogether while every request to it
waits: a C extension call that never returns while it holds the GIL, a
deadlock between threads, or a process stopped by a signal. No request
need be in flight, so the hard timeout does not see it, and a WSGI
worker has no event loop to go quiet. Every worker therefore runs a
thread outside Python that takes the interpreter lock every half second
and lets it go again, which is what a worker running Python in slices
allows at once and a wedged one never does. A watchdog outside Python
notices when that thread has not managed it for the GIL stall timeout,
and the worker is replaced as for the hard timeout, its stacks written
to the log by `faulthandler`, with a `worker.gil_stalled` event before
the `worker.timeout_killed` one.

The host also times each worker's reports, which the worker sends from
outside Python once a second, and replaces a worker whose next report
is the same period late: one stopped by a signal, or frozen whole. Its
requests are answered `502 worker_stalled` as well. A stall found on a
worker the hard timeout has already condemned ends its drain grace: the
requests it still holds are given up, and it is killed a moment later
rather than after the grace and the shutdown timeout.

| Name | Default | Measured | When it fires |
| --- | --- | --- | --- |
| `gil_stall` | 30s | since a thread last took the interpreter lock, or the worker last reported | the worker is replaced |

```
muructl run app:application --timeout gil_stall=10s
```

On a free-threaded build there is no lock to hold, so the heartbeat
there stops only with the process, and the timeout fires for a worker
that is stopped or frozen. A worker being debugged with `muructl debug
attach` is pinned; one stopped under a native debugger for longer than
the timeout is replaced, so raise the timeout for such a session.

To replace a worker the watchdogs do not catch, such as one with a
broken connection pool, see [restarting a worker](recycling.md#restarting-a-worker-by-hand).

The body size limit is a limit rather than a timeout, but lives beside
them: `--max-body-size 100MB` (the development default; 10 MB with
`--allow-public`), with 413 `body_too_large` when it is passed. Under
the daemon it is `max_body_size` in the `[limits]` table, on a virtual
host and on a route, the route's replacing the host's and the host's
the table's. An application sets it in its `[tool.muru]` table and, for
some of its paths, in a [rule](request-settings.md).
