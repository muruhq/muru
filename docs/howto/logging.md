# Logging

```{tip}
`muructl logging level APP NAME=LEVEL --for 10m` changes a logger's level
in a release's workers for a period, without a restart; the
[inspecting workers guide](debugging.md) has the details.
```

A development run writes two kinds of lines to the terminal: what your
application and Muru's own processes print, and one access log line per
request. The daemon writes the same lines to files, one per release and
one access log, which `muructl logs` reads.

## Application output

Everything a worker writes to standard output or standard error goes
through the release's log relay, a small process beside its host, which
adds the worker's index within its group, with the group's name in
front for a worker of a named group, so output from different workers
can be told apart:

```
muru.worker[0]: Traceback (most recent call last):
muru.worker[1].stdout: starting import of catalog
muru.worker[reports/0]: report for 2026-11-02 written
```

Lines from the host itself carry `muru.host[PID]:`, lines from the relay
`muru.relay[PID]:`, and lines from muructl start with `muru:`. What the
application's Python code writes in the host, such as a `print()` or a
warning while it is imported under preload, or the output of an
`on_load` or `pre_fork` hook, is tagged as the host's in the same way
as a worker's: `muru.host[PID]:` for standard error and
`muru.host[PID].stdout:` for standard output. Output written to the
descriptors directly, by C code or a child process the host starts,
has no tag. A line
longer than 64 KiB is cut there, with a marker at the end saying so.
Python's `logging` goes to standard error by default
and so arrives tagged; nothing needs configuring. On the terminal these
lines have no time in front; [times on log lines](#times-on-log-lines)
says where they do and how to ask for one.

### Output during a reload

When a development run reloads, the new release starts with a relay of
its own beside the release still serving. Before muructl prints
`muru: switched to release rN`, it has the new release's relay write
everything the release's host and workers have written so far, and
writes that itself, so the lines the new workers write while they
start, such as those of their `post_fork` and `on_ready` hooks, come
before the switch. The old release's lines as it stops, such as those
of its `on_drain` and `on_exit` hooks, come after the switch, when they
happen. A relay that cannot write what it holds within a second, as
behind a paused terminal under `on_overflow = 'block'`, does not hold
up the switch: muructl prints the line anyway.

### When the output cannot keep up

The relay reads each worker's output as it is written and holds it in a
queue for that worker, up to 1 MB, while it is written out. A log file
on a slow disk, a paused terminal or a container runtime that stops
reading holds up the relay alone. The host goes on serving, and requests
are not held up.

When a worker's queue is full, the relay drops that queue's oldest lines
to make room. Where they were it writes a line saying how many went:

```
2026-11-02T05:42:30.101Z muru.relay[4243]: dropped 120 lines of worker 0's output here: the log was not keeping up
```

The `muru_app_output_dropped_total` [metric](metrics.md) counts the
lines dropped. A warning event, `output.dropping`, says when dropping
starts, and an `output.caught_up` event says how many lines went once
the log has caught up.

Under the daemon, the `[logs]` table says what a full queue does and how
much a queue holds, for every application:

```toml
[logs]
on_overflow = 'drop_oldest'  # or 'block'
output_queue = '1MB'         # at least 64KB
```

With `on_overflow = 'block'` no lines are dropped. The relay stops
reading a worker whose queue is full, so that worker waits when it next
writes, and only that worker. An `output.held` warning event says when
that starts, and `output.caught_up` when it ends. The settings apply
to a release when its host next starts. `muructl run` and `muructl
serve` use the defaults.

If a relay exits while its host is running, another is started, after
an `output.relay_restarting` warning event, and takes over the same
output. A worker writes on until its pipe is full, then waits for the
new relay. Nothing else is affected.

### Managed HTTP servers

Each instance of a [managed HTTP server](managed-servers.md) has a log
relay of its own, which starts the instance and reads its standard
output and standard error. Its lines are tagged with the instance's
number, its `MURU_SERVER_INDEX`, and the stream:

```
2026-11-02T05:42:22.840Z muru.instance[0]: [INFO] Booting worker with pid: 48230
2026-11-02T05:42:23.102Z muru.instance[1].stdout: request served
```

These relays queue, cut and drop lines as a release's relay does, under
the same `[logs]` settings, with the same events and the same
`muru_app_output_dropped_total`. A relay that exits takes its instance
with it: the instance is stopped and started again, with a new relay,
as an instance that exits is.

## Python logging

Before the application is imported, the host sets the root logger's level
and replaces `logging.lastResort`, the handler Python falls back on for a
logger with no handler of its own, with one that writes to standard error
in the platform format. Nothing else is touched: `basicConfig` and
`dictConfig` behave exactly as they do without Muru, because the
last-resort handler is used only where no handler exists.

The settings come from a `[tool.muru.logging.python]` table in
pyproject.toml or muru.toml, and from the `logging.python` table of a
declared release:

```toml
[tool.muru.logging.python]
level = "INFO"
format = "json"
capture_warnings = true
loggers = { urllib3 = "WARNING" }
warnings = ["ignore::DeprecationWarning"]
```

| Key | Default | Effect |
| --- | --- | --- |
| `level` | `WARNING`, Python's own | the root logger's level: `DEBUG`, `INFO`, `WARNING`, `ERROR` or `CRITICAL` |
| `format` | `standard` | `standard` writes `LEVEL logger: message`, with no time since Muru adds one where the output wants it; `json` writes one object per record with the time, level, logger, message, application, release, group and worker, the request id during a request, and the exception when there is one; anything else is a `logging` format string |
| `capture_warnings` | `false` | route `warnings.warn` through the `py.warnings` logger |
| `loggers` | none | levels for named loggers |
| `warnings` | none | warnings filters in the syntax of Python's `-W` option, `action:message:category:module:lineno`, applied in order, so a later one takes precedence |

Under the daemon, a `[logging.python]` table in the daemon's own
configuration file sets the same keys for every application:

```toml
[logging.python]
format = "json"
loggers = { urllib3 = "WARNING" }
warnings = ["ignore::DeprecationWarning"]
```

The tables merge key by key. A key an application's table sets wins over
the daemon's, and a key a declared release's table sets wins over both.
`loggers` merge by logger name, so the daemon's `urllib3` and an
application's `myapp` both apply, and where two tables name the same
logger the more specific one's level is used. `warnings` add up: the
daemon's filters come first, then the application's, then the
release's, so the more specific ones take precedence.

The daemon's table is read when a host starts. After `muructl daemon
reload`, each application takes the new defaults at its next restart or
deploy. `muructl deployment show --effective` lists each key in force for
each release with where it comes from: `daemon configuration`,
`[tool.muru]` or `the release table`:

```text
$ muructl deployment show --app shop --effective
...
#   shop@r3: logging.python.format = json (daemon configuration)
#   shop@r3: logging.python.level = INFO ([tool.muru])
#   shop@r3: logging.python.loggers.urllib3 = WARNING (daemon configuration)
#   shop@r3: logging.python.warnings.0 = ignore::DeprecationWarning (daemon configuration)
```

A filter whose syntax is wrong is refused when the configuration is
read. A filter naming a category that cannot be imported is left out
when the host starts, with a host line saying so. An application that
calls `warnings.simplefilter` or `filterwarnings` itself still has the
last word. `muructl run` and `muructl serve` take the application's
table alone.

[`muructl debug logging`](debugging.md#logging-setup) shows what a
release's workers have in force once the application has configured
logging and warnings itself: each logger's level and where it came
from, the handlers and the warnings filters.

A worker's records arrive tagged like the rest of its output, so a
standard record reads `muru.worker[0]: WARNING demo: warned`. The host
sets `MURU_LOG_LEVEL` and `MURU_LOG_FORMAT` to what was chosen, and
`muru.logging.default_config()` returns the same defaults as a
`dictConfig` dictionary, for an application that configures logging
itself and wants to start from them:

```python
import logging.config

import muru

logging.config.dictConfig(muru.logging.default_config())
```

Every record carries the request it was logged in and where it was
logged, as attributes an application's own format can use:

| Attribute | Value |
| --- | --- |
| `muru_request_id` | the request's id, as in the [access log](#the-access-log), or `None` outside a request |
| `muru_app` | the application |
| `muru_release` | the release |
| `muru_group` | the worker group |
| `muru_worker` | the worker's index in its group, or `None` in the host |

```python
handler.setFormatter(
    logging.Formatter("%(levelname)s [%(muru_request_id)s] %(name)s: %(message)s")
)
```

The `muru_` prefix keeps them apart from what an application passes in
`extra`, so a middleware that logs with `extra={"request_id": ...}` keeps
working.

An exception the application does not catch, and one raised by an
`on_drain`, `on_exit` or `on_reopen_logs` hook, or by `on_load` or
`pre_fork` in a preloading host, is logged on the `muru` logger at
`ERROR` with its traceback, during a request with the request's id. It reaches the application's own handlers when it has
configured some, and is written in the platform format when it has
not:

```
muru.worker[0]: ERROR muru: the application raised an exception
muru.worker[0]: Traceback (most recent call last):
muru.worker[0]:   ...
muru.worker[0]: RuntimeError: deliberate failure
```

When the application's logging would show nothing at `ERROR` on that
logger, because it disabled the logger, set a level above `ERROR` on
it or on the root logger, or gave it only handlers that take no
`ERROR`, the traceback is written to standard error instead, after a
`muru:` line saying what raised it. A filter that drops the record is
honored.

A hook that fails a worker's start, `post_fork` or `on_ready` (and
`on_load`, `pre_fork` or a factory when each worker imports the
application itself), stops that worker before the application's
logging serves it, so the failure is written to the worker's standard
error rather than through the `muru` logger: a line naming the hook,
then its traceback.

```
muru.worker[0]: worker 0 failed to start: the post_fork hook failed: RuntimeError: no database
```

## The access log

```
05:42:22.836 200 GET /hello 18B 0.7ms queue=0.2ms app=0.3ms worker=0 id=01M5P6WZBK740HFT2N80MAV4YV
05:42:22.849 500 GET /error 334B 7.8ms queue=0.0ms app=7.1ms reason=app_error worker=0 id=01M5P6WZC1740HFT2N80MAV4YV
```

The time the request arrived, status, method, target, response size,
total time, time spent waiting for a worker thread, time in the
application (until its response began, or until it failed or was
interrupted), the reason when Muru generated the response, the worker,
and the request id that the `X-Request-ID` response header and the error
page carry too. On a terminal the time is your local clock; when the
output goes to a pipe or a file, or with `--timestamps`, it is the full
UTC time, as in `2026-11-02T05:42:22.836Z 200 GET /hello ...`.

A request that was held up inside its worker has `delay=` after
`app=`. The delay is how long the request waited inside its worker
before the application was called: for a thread to pick it up, for the
GIL, and under ASGI for the event loop to run it.

```
05:42:24.117 200 GET /report 2.1KB 212ms queue=0.0ms app=211ms delay=186ms worker=0 id=01M5P6X1QK740HFT2N80MAV4YV
```

It is shown from a tenth of a millisecond. The delay is inside the
`app=` time, not in addition to it, and it does not include the wait
for a worker, which is `queue=`. The [JSON line](#the-json-line) has
each part on its own, as `pickup_ms`, `gil_ms` and `loop_ms`.

A request that never reached a worker, such as one answered 503 because it
waited for the whole queue timeout, shows the time it waited and no
application time:

```
05:42:27.903 503 GET /report 158B 5.00s queue=5.00s reason=queue_timeout id=01M5P6X4HQ740HFT2N80MAV4YV
```

### Clients that leave before the response

A client that closes its connection before the response has begun, such as
a browser whose visitor gave up or a proxy whose own timeout ran out, is
sent nothing. Its request gets a line all the same, with the status 499
and the reason `client_gone`:

```
05:42:30.120 499 GET /report 0B 2.00s queue=2.00s reason=client_gone id=01M5P6X6PG740HFT2N80MAV4YV
05:42:31.480 499 GET /report 0B 2.00s queue=1.31s app=690ms reason=client_gone worker=0 id=01M5P6X81R740HFT2N80MAV4YV
```

The first was still waiting for a worker, so the application never saw
it. The second had been given to worker 0, 690 ms before its client left.
The total time is how long the client waited before it gave up. Many of
these with a long `queue=` say that the application is overloaded, and
many with a long `app=` that it is slow.

A client that leaves once the response has begun has the line it would
have had, with the application's status and the bytes sent by then.

### The lines of a WebSocket

A WebSocket has two lines with the same request id. The first is written
when the application accepts it, with the 101 and the handshake's time;
the second when it closes, with how long it was open, the bytes sent to
the client, the side that closed first, the close code, and the messages
received from the client and sent to it:

```
05:42:23.010 101 GET /ws/chat/42 0B 0.8ms queue=0.0ms app=0.7ms worker=0 id=01M5P6WZD3740HFT2N80MAV4YV
05:47:26.402 101 GET /ws/chat/42 12kB 5m03s websocket=closed by=client code=1000 received=12 sent=40 worker=0 id=01M5P6WZD3740HFT2N80MAV4YV
```

### Which requests get a line

`--access-log` chooses which requests get a line, as a list of [request
filters](request-filters.md) separated by commas. A request that matches
one of them gets its line:

| Value | Effect |
| --- | --- |
| `all` (default) | every request |
| `errors` | 4xx and 5xx responses except 404 and [499](#clients-that-leave-before-the-response), and WebSockets that closed other than normally or going away |
| `http-errors` | every 4xx and 5xx response |
| `http-errors:5xx`, `http-errors:404` | the responses with a status of that class, or with that one status |
| `slow` | requests that took a second or more |
| `errors,slow:200ms` | the errors, and requests that took 200 milliseconds or more |
| `none` | nothing |

`--access-log-file PATH` writes the lines to that file in place of the
terminal, as JSON lines appended one object per request. The two go
together, so `--access-log errors --access-log-file errors.jsonl` keeps
only the requests that failed, in a file you can read after a long
session or a load test.

`--access-log-exclude FILTERS` leaves out the requests that match any of
its filters, whatever `--access-log` says, so
`--access-log-exclude path:/static,path:/healthz` keeps assets and
probes out of the terminal. Under the daemon the `[logs]` table makes the
same choices, as [what the daemon's access log
writes](#what-the-daemons-access-log-writes) describes.

`--access-log-query WHAT`, or `access_log_query` in the run table,
chooses what each line keeps of the request's query string: `keep` (the
default), `mask` or `drop`, as [the query
string](#the-query-string) describes.

Whatever is shown, the last thousand records are kept in memory and the
per-second counts for the last minute, which is what the dashboard
displays.

Lines are written by a thread of the edge's own, so a slow disk, or a
terminal or log collector that stops reading, never holds up a request.
When the writer falls behind by more than sixteen thousand lines, the
lines beyond that are dropped rather than waited for: the
`muru_access_log_dropped_total` [metric](metrics.md) counts them, and
once writing catches up the edge says how many were dropped.

### The JSON line

A JSON line has these fields:

```json
{"time": "2026-10-24T05:42:22.836Z", "request_id": "01M5P6WZBK740HFT2N80MAV4YV",
 "client": "127.0.0.1", "app": "shop", "release": "r1", "host": "shop.example.com",
 "virtual_host": "shop", "group": "default", "mount": "default", "method": "GET", "target": "/hello",
 "version": "HTTP/1.1", "listener": "0.0.0.0:443", "status": 200, "reason": "", "bytes": 18,
 "worker": 0, "worker_pid": 48188,
 "retried": false, "queue_ms": 0.2, "app_ms": 0.3, "total_ms": 0.7, "snapshot": 3,
 "redirects": [],
 "client_class": "default", "websocket": null, "handoff": null,
 "connection": "01M5P6WZBK740HFT2N80MAV4YT", "connection_requests": 1,
 "edge_ms": 0.011, "transit_ms": 0.024, "pickup_ms": 0.031, "gil_ms": 0.002,
 "prepare_ms": 0.014, "loop_ms": null, "handler_ms": 0.212, "return_ms": 0.027,
 "body_ms": 0.180, "gil_wait_ms": 0.002, "gil_waits": 1, "gc_pause_ms": 0.000,
 "loop_held_ms": null, "cpu_ms": 0.183, "read_ms": 0.041, "send_blocked_ms": null, "thread": 1}
```

`reason` is empty for responses the application produced and names the
cause for ones Muru generated, and is `client_gone` for a [client that
left before the response](#clients-that-leave-before-the-response); the [error responses](../reference/errors.md)
page lists them. `app` and `release` name what served the request, `host`
is the name the request matched its virtual host with, or else the host
the client asked for, `virtual_host` is that host's name in the
configuration, empty when none took the request,
`group` and `mount` are `default` or the named [worker
group](worker-groups.md) and [mount](mounts.md), and `snapshot` is the
version of the routing the edge used (0 in development mode).
`listener` names the listener the request arrived on: its address, as
`0.0.0.0:443`, `unix:` and the socket's path for a [Unix socket
listener](behind-a-proxy.md#a-proxy-on-a-unix-socket), as
`unix:/run/muru/l/http.sock`, or `tunnel` for a request that came
through a run's [tunnel](tunnel.md). It is not on the compact line,
which marks a tunnel's request with `tunnel=`.
The fields from `edge_ms` to `body_ms` say where the request's time
went, in milliseconds to the microsecond. They are the
[phases the metrics count](metrics.md#where-a-requests-time-goes):

| Field | The time spent |
| --- | --- |
| `edge_ms` | at the edge, before the request waited for a worker |
| `transit_ms` | sending the request to the worker |
| `pickup_ms` | waiting for a thread of the worker to start the request |
| `gil_ms` | that thread waiting for the GIL |
| `prepare_ms` | building the environ or scope |
| `loop_ms` | waiting for the event loop to run the request; ASGI, and a request a WSGI view handed to ASGI |
| `handler_ms` | in the application, until it produced the response head |
| `return_ms` | sending the response head back to the edge |
| `body_ms` | from the response head reaching the edge to the end of the response |

Each is null where it does not apply: `loop_ms` for a WSGI request
that was not handed to ASGI, and every
field from `transit_ms` to `return_ms` for a response Muru made itself
or a request whose application failed before any response.
`transit_ms` to `return_ms` add up to `app_ms`, and `queue_ms`,
`app_ms` and `total_ms` are as they have always been.

Four more say what the worker measured the request waiting for up to
its end, not only before the application was called: `gil_wait_ms` is
its wait for the GIL as the worker hands the request to Python, and
`gil_waits` how many such waits there were, which is one. What an ASGI
task waits each time it is to run again is in `loop_held_ms`. A thread
that loses the GIL while the application runs waits too, and that is
not in the figure: it is a sign of contention, not the time lost to it. `gc_pause_ms` is
the time of the garbage collections that ran while it was in the
worker, and `loop_held_ms` is its waits for an ASGI worker's event
loop. `gil_wait_ms` and `gil_waits` are null on an interpreter without
a GIL, and `loop_held_ms` for a request that did not run on an event
loop.

`cpu_ms` is the CPU time, user and system, that the application thread
used for the request, from taking it until the end of the response.
Beside `handler_ms` and `body_ms` it says whether a slow request was
computing or waiting. A request that was
[handed](handoff.md) between a thread and an event loop has the time it
used on threads. For a request whose worker was killed, or whose client
left before the response had ended, it is the last the worker said while
the request ran, if anything. It is null for a request that ran on an
event loop alone, for one no worker ran, and where the [CPU time of
requests](metrics.md#the-cpu-time-of-requests) is not measured. The CPU time of threads and
processes the application starts is not in it, and neither is what the
response's `close()` uses after a response with a `Content-Length` has
been sent.

Two are [the client's part](metrics.md#the-clients-part). `read_ms` is
how long the request took to arrive, from its first byte on the
connection to its head having been read, with the time receiving an
upload; it is before `total_ms` starts. It is null for a request over
HTTP/2 and for one pipelined behind another. `send_blocked_ms` is how
long the client kept the edge from sending the response, added up
between the pieces of its body, and is part of `body_ms`; it is null
for a response sent in one piece and for one no worker served.

`worker` is the index within its group of the worker that served the
request, and `worker_pid` the process ID of that worker, which tells it
from the worker that had the index before it. The operating system can use
a process ID again, so read it together with the line's time, release,
group and index. Both are null for a response Muru made itself. The compact
line has the index alone.

`thread` is the application thread of the worker that ran the request. A worker numbers its application
threads from 0 as it starts them, those reserved for a
[mount](mounts.md) among them, and a thread keeps its number for as long
as the worker lives. A WSGI request has the thread that ran it, and so
has a request an ASGI application [handed](handoff.md) to WSGI. It is
null for a request that ran on a worker's event loop alone, as an ASGI
request does, and for a response Muru made itself.

`connect_ms`, present only on the line of a request that opened a
connection to its worker rather than using one kept open, is how long
that took, and is part of `queue_ms`.
`redirects` lists the targets of [internal redirects](internal-redirects.md)
the request went through, `rewrites`, present only when a [rewrite
rule](rewrite-rules.md) was used, lists each as its level, its `from`
and the path it gave (`rewrites=` on the compact line), and `client_class` is its [client
class](client-classes.md). `retried` is true (`retried=1` on the compact
line) when the first worker chosen closed its connection before reading
the request, as a worker that is stopping does, and the request was sent
to another. `handoff` is `asgi` or `wsgi` (`handoff=` on the compact
line) when the worker [handed the request](handoff.md) to that interface,
and null otherwise. `websocket` is null except on a WebSocket's
closing line, where it holds `event` (`closed`), `by`, `code`, `close`
(the outcome the [metrics](metrics.md) name), `received`, `sent` and
`received_bytes`; that line's `total_ms` is how long the socket was open
and its `bytes` what was sent to the client. `connection` names the
connection the request arrived on, by an ID made as the request IDs are
when the connection was accepted, and `connection_requests` is the
request's position on it, 1 for the first, so the requests a keep-alive
connection or an HTTP/2 connection carried can be picked out. Neither is
on the compact line. The compact line shows the group, the mount and
the class (as `class=`) only when they are not `default`.

## Times on log lines

Every line gets a time when it is written, and where the line goes
decides whether the time is shown:

| Where lines go | Application and Muru lines | Access log lines |
| --- | --- | --- |
| A terminal | no time | your local clock, `05:42:22.836` |
| A pipe, such as a container runtime or a supervisor collecting the output | no time, since the collector stamps each line itself | the full UTC time |
| A file: the daemon's log directory, or output redirected with `>` | the full UTC time | the `time` field of each JSON line |

The full time is RFC 3339 in UTC with milliseconds,
`2026-11-02T05:42:22.836Z`, which sorts as text and reads the same on
every machine. A JSON record carries it in its `time` field, never in
front of the line.

`--timestamps` on `muructl run` or `muructl daemon run` puts the full time
in front of every line on the terminal or the pipe too, for a supervisor
that adds none:

```
$ muructl run app:application --timestamps
2026-11-02T05:42:22.410Z muru: serving app:application on http://127.0.0.1:8080 with 1 worker of 4 threads
2026-11-02T05:42:22.836Z muru.worker[0]: WARNING demo: warned
2026-11-02T05:42:22.840Z 200 GET /hello 18B 0.7ms queue=0.2ms app=0.3ms worker=0 id=01M5P6WZBK740HFT2N80MAV4YV
```

`timestamps = true` in the project's [run table](run-settings.md) does the
same for every run of a checkout, and `--no-timestamps` turns it off for
one. For the daemon, `timestamps = true` in its `[logs]` table does it,
read when the daemon starts. Files carry the time whatever is set.

An access line's time is when the request arrived, and any other line's
is when Muru received it, so the access line of a slow request can carry
an earlier time than lines written before it. An application that puts
`%(asctime)s` in its own logging format gets two times in a file.

## Under the daemon

The daemon writes everything to its log directory (`~/.local/state/muru/logs`
on Linux, `~/Library/Logs/muru` on macOS, `/var/log/muru` in system mode,
or `--log-dir`):

| File | Holds |
| --- | --- |
| `apps/APP/RELEASE.log` | the release's host output and its workers' lines, or the output of the instances of a [managed HTTP server](managed-servers.md), tagged as above |
| `access.log` | the access log as JSON lines |
| `edge.log` | the edge process's own output |
| `daemon.log` | the daemon's output when started with `muructl daemon start` |

Every line in these files starts with the full UTC time. A panic in
the daemon or the edge is written as `muru: panic:` lines with the time
in front too, one for each frame of its backtrace when `RUST_BACKTRACE`
is set.

`muructl logs APP` shows the last hundred lines of the application's
current release, `muructl logs APP@RELEASE` a particular release's, and
`muructl logs --access` the access log as compact lines (`--json` for the
records as written). `--lines N` changes how many lines come first and
`--follow` keeps printing as lines arrive, through a rotation of the file:

```
$ muructl logs shop --follow
2026-11-02T05:42:22.840Z muru.host[4242]: release ready: 2 workers listening
2026-11-02T05:42:23.102Z muru.worker[0].stdout: shop: served /catalog
$ muructl logs --access --lines 1
2026-11-02T05:42:23.101Z 200 GET /catalog 118B 1.2ms release=shop@r1 host=127.0.0.1 queue=0.1ms app=0.9ms worker=1 id=01M5P6WZBK740HFT2N80MAV4YV
```

A follower reads the file as fast as its lines are taken. When lines are
written faster than they are read, and the follower is more than 16 MiB
behind the end of the file, it moves ahead to the file's last lines so
that what it prints is current, and says on standard error how many
bytes it skipped:

```
muru: lines were written faster than they were read: 18874368 bytes of the log were skipped to catch up
```

The file itself holds every line.

`--no-timestamps` leaves the times off. The same command against a
development run shows the run's lines with their times as well, and
there the application can be left out, as `muructl logs` alone, since a
run serves one; the daemon needs it named unless `--access`, `--edge` or
`--daemon` is given.

`muructl logs --edge` shows `edge.log` and `muructl logs --daemon`
`daemon.log`, with the same `--follow`, `--lines`, `--no-timestamps` and
`--json`.

With the daemon stopped, `muructl logs` reads the file in the log
directory, or the one named by `--log-dir`. A release named as
`APP@RELEASE`, the access log, `edge.log` and `daemon.log` need nothing
else. An application named alone needs the daemon's state store to find
its current release, and `--access --host HOST` needs it to find where
the host's records are; `--state-dir` names the store when it is not in
the default place. So `muructl logs --daemon` shows why a daemon started
with `muructl daemon start` did not stay up:

```console
$ muructl logs --daemon --lines 2
2026-11-02T05:40:11.204Z muru: cache: /var/cache/muru (default)
2026-11-02T05:40:11.209Z muru: error: cannot listen on 0.0.0.0:80: port 80 on 0.0.0.0 is in use by nginx (pid 812); choose another listener, or stop it
```

`muructl daemon status` names the log directory, with the daemon
running or stopped.

### What the daemon's access log writes

The daemon's access log writes a line for every request unless its
`[logs]` table says otherwise, with the keys `muructl serve` takes:

```toml
[logs]
access_log = ['errors', 'slow:500ms']
access_log_exclude = ['path:/healthz', 'path:/static']
```

Both are lists of [request filters](request-filters.md). A request is
written when it matches an entry of `access_log`, which is `all` when not
given, and no entry of `access_log_exclude`. A list can also name filters
you [define](request-filters.md#defining-a-filter) with
`[[request_filter]]`. `access_log = 'none'` writes nothing. A request that is not written is still counted in the
[metrics](metrics.md) and shown among the dashboard's recent requests;
`muructl logs --access` reads the file, so it shows only what was
written.

An application's table in an applied file can choose for that
application's requests alone, for example to keep one noisy application
quiet while the rest are logged:

```toml
[app.shop]
access_log = 'none'
```

A [virtual host](virtual-hosts.md#settings-for-a-hosts-routes) takes the
same two keys for the requests it serves, whatever application
answers them:

```toml
[host.intranet]
names = ["intranet.example.com"]
access_log = ["errors", "slow:2s"]
access_log_exclude = ["path:/healthz"]
```

For a request, `access_log` is the application's when it sets one, else
the host's, else the `[logs]` table's, and what any of the three
`access_log_exclude` lists matches is left out. A request the edge answers before an
application is chosen, such as a 404 for a path with no route, is
written by its host's choice.

`muructl daemon reload` applies a changed `[logs]` table, and `muructl
apply` a changed application or host table, to the running edge without
restarting anything: every request completed from then on is written by
the new choice.

### The format, and a file for a host

The daemon's access log is JSON lines, which `muructl logs --access` and
the dashboard read. A log analyzer that reads the combined log format of
Apache and nginx is given it with `access_log_format`, for the node or
for one virtual host, and a virtual host's records go to a file of their
own with `access_log_file`:

```toml
[logs]
access_log_format = 'json'            # json (the default) or combined

[host.shop]
names = ['shop.example.com']
access_log_file = 'shop.log'
access_log_format = 'combined'

[host.blog]
names = ['blog.example.com']
access_log_file = 'blog.log'
```

| Key | Where | Meaning |
| --- | --- | --- |
| `access_log_format` | `[logs]`, a host | `json`, or `combined`; a host's replaces the `[logs]` table's for its records |
| `access_log_file` | a host | a file in the log directory that takes the host's records in place of `access.log` |

Here the shop's requests are written to `shop.log` in the log directory,
one line each:

```
203.0.113.9 - - [02/Nov/2026:05:42:22 +0000] "GET /catalog HTTP/1.1" 200 118 "https://shop.example.com/" "Mozilla/5.0"
```

The blog's are written to `blog.log` as JSON, and every other request to
`access.log`. A combined line has the client's address, the time in UTC,
the request line, the status, the bytes sent, and the request's
`Referer` and `User-Agent`, with `-` for what is absent; a WebSocket has
one line, for its handshake. The file name is a plain name, not a path.
Hosts may share a file when they give the same format. Which records
are written is chosen as before, by `access_log` and
`access_log_exclude`. A host's files are
[rotated](#rotation) and reopened with `access.log`.

`muructl logs --access --host shop` shows a host's records: from its own
file, printed as written when the file is in the combined format, or
else the records in `access.log` whose `virtual_host` is the host. While
the daemon runs, the records of an application's
[automatic name](virtual-hosts.md#automatic-names) that reaches the
host's site are shown with them, under their own `virtual_host`.
`muructl logs --access` alone shows `access.log`.

### The query string

The access log writes each request's target as it came, query string
included, so a token passed as `?token=abc` is in the log.
`access_log_query` chooses what the records keep of it, for the node in
the `[logs]` table or for one virtual host, a host's replacing the
table's for its records:

```toml
[logs]
access_log_query = 'mask'             # keep (the default), mask or drop

[host.intranet]
names = ['intranet.example.com']
access_log_query = 'keep'
```

| Value | A request for `/books?token=abc&page=2` is written as |
| --- | --- |
| `keep` (default) | `/books?token=abc&page=2` |
| `mask` | `/books?token=***&page=2` |
| `drop` | `/books` |

`mask` writes the value of each parameter whose name marks it as a
secret as `***`, by the rule the development request record uses, which
[what is kept](toolbar.md#what-is-kept) lists: names such as `token`,
`access_token`, `password`, `api_key`, `code` and `signature`, compared
without their case, `-`, `_` and `.`, and any name ending in `token`,
`secret`, `password` or `passwd`. The other parameters, and the order of
all of them, are kept as they came.

The choice applies to the target in both formats, the JSON record's
`target` and the combined line's request line, and to the targets in
the JSON record's `redirects`. The records kept in memory, which
`muructl logs --access` follows and the dashboard shows, are the same.
`muructl run` takes it as `--access-log-query` or `access_log_query` in
the run table, and `muructl serve` as `--access-log-query`, `access_log_query`
in its serve table or `MURU_SERVE_ACCESS_LOG_QUERY`.

### Watching some requests for a while

`muructl requests --follow` prints the requests you ask for as they
finish, whatever the access log writes, and changes nothing for anyone
who reads the log. [Requests as they
finish](debugging.md#requests-as-they-finish) has its options:

```
muructl requests --follow --for 10m                         # every request, for every application
muructl requests shop --follow --any-of path:/api --for 5m  # every request to shop's API
```

## Rotation

The daemon rotates its log files itself: the access log and the files
virtual hosts name for their own records, the edge's own log, each
release's log and, when it was started in the background, its own. A
file is rotated when the period changes (daily, at midnight UTC, by
default) or when it reaches `size`, if one is set: the daemon renames
it, has every writer open its file again by name, compresses the archive
in the background (`.zst` by default) and removes the archives it no
longer [keeps](#how-many-archives-are-kept). A `logs.rotated` event
names what was rotated.

An archive's name is the log's with the UTC time of the rotation, as
`access.log.20261025-000000`, and `.zst` or `.gz` once it is compressed.
A file with one of those endings is complete, so it can be copied
elsewhere as soon as it appears: while it is being written its name ends
in `.partial`, which is not an archive to take. An archive has the log's
mode and owner.
A rotation in a second that already has an archive of the log takes the
next second's time. The names are the same whether the size, the clock
or `muructl logs rotate` rotated the file, and are not configurable.

The daemon records the period each file was last seen in, in its state
store, and compares against that record whenever it checks the file, so
a period that ends while the daemon is stopped still rotates the file,
once, when the daemon next runs. An empty file is not rotated. A file
the daemon has no record of, such as one it sees for the first time,
waits for its period to end. The record keeps a file from being
rotated again by a later restart in the same period.

```toml
[logs]
every = 'daily'          # off, hourly, daily or weekly, at the period's start in UTC
size = '100MB'           # also rotate a file that reaches this
keep = 14                # the most archives kept per log
max_age = '7d'           # remove archives older than this
compress = 'zstd'        # zstd, gzip or off
reopen_on_rename = true  # reopen a file something else renamed away
```

The table is read when the daemon starts and again on `muructl daemon
reload` (or SIGHUP): the daemon rotates on the new policy from its next
check, and a changed period rotates each file once, as a period's end
does. The [daemon guide](daemon.md#reloading-the-configuration) lists
what else a reload applies.

### How many archives are kept

`keep` is a count and `max_age` an age, and either or both may be set:

| `keep` | `max_age` | Archives kept of each log |
| --- | --- | --- |
| not set | not set | the newest 14 |
| `keep = 30` | not set | the newest 30 |
| not set | `max_age = '7d'` | every one of the last 7 days, however many |
| `keep = 30` | `max_age = '7d'` | those of the last 7 days, and never more than the newest 30 |

- `keep` counts every archive of a log, whatever rotated it. With `size`
  set, a busy day can make several archives, so the archives kept can
  cover fewer days than `keep` is.

- `max_age` is a duration such as `36h`, `7d` or `30d`. An archive's age
  is the time since it was last written, its modification time, which
  is when the log was rotated and the archive compressed. `muructl logs
  prune --older-than` judges an archive the same way.

The daemon removes archives after each rotation, when it starts and once
an hour, so the archives of a log that is no longer written to age out
too. A `logs.pruned` event says how many it removed, the bytes given
back and why:

```
  812 00:00:02 info     logs.pruned          logs                     pruned 3 archives, freeing 41.2MB: 1 beyond keep = 30, 2 older than max_age = 7d
```

Both settings cover the archives of the logs the daemon rotates. The
files of a command's runs are kept by
[`keep_command_runs`](commands.md), and a live log is never removed.
`muructl deployment show --effective` lists the rotation settings in
force, with where each comes from:

```
#   node: [logs] rotate = built-in (default)
#   node: [logs] size = 100MB (daemon configuration)
#   node: [logs] every = daily (default)
#   node: [logs] keep = no limit (max_age is set)
#   node: [logs] max_age = 7d (daemon configuration)
#   node: [logs] compress = zstd (default)
```

### Rotation by logrotate

`rotate = 'external'` turns the built-in rotation off for logrotate, or
anything else that renames the files. The daemon then rotates nothing
and removes no archive, and `size`, `every`, `keep`, `max_age` and
`compress` in the same table are refused, since what rotates the files
decides those:

```toml
[logs]
rotate = 'external'
```

Every log the daemon writes
follows the same rule: once a file is renamed away, its writer opens it
again by name, so lines go to a new file and the renamed one is
complete. The edge reopens the access log, the files virtual hosts name
and its own `edge.log`, each release's log relay its release's file,
each [detached command run](commands.md#running-a-long-command-detached)'s
relay its release's file and its own output file,
and a background daemon its own log. Lines written between the rename
and the reopen
land in the renamed file, and none are lost.

The daemon notices a rename by itself. Every few seconds, and once when
it starts, it checks that each path still leads to the file it saw
there, and when one does not, it has every writer reopen its file, as
`muructl logs reopen` does, with a `logs.reopened` event naming what was
renamed. `reopen_on_rename = false` in `[logs]` turns the check off, and
then a rename needs `muructl logs reopen`, or SIGUSR1 to the daemon,
after it.

One logrotate entry covers every log, with no `postrotate` and no
`copytruncate`. A user-mode daemon's:

```
/home/app/.local/state/muru/logs/*.log /home/app/.local/state/muru/logs/apps/*/*.log {
    daily
    rotate 14
    compress
    delaycompress
    missingok
    notifempty
}
```

`delaycompress` is required. The writers reopen their files a few
seconds after the rename, and without it logrotate compresses the
renamed file at once and deletes it, so the lines written in those
seconds are lost. A `postrotate` that runs `muructl logs reopen` makes
the reopen immediate, and then `delaycompress` can go: the command
returns once the edge and every release's and detached run's log relay have opened their
files again, so the renamed files are complete when logrotate
compresses them. A writer that has not answered within five seconds no
longer holds the command up.

Log files the application opens itself are not Muru's to know. Their
logrotate entry runs `muructl logs reopen --workers` in its
`postrotate`, which runs the `on_reopen_logs` hook in every worker,
where a `logging` file handler is reopened. A release's workers run the
hook once its release log has been opened again, so what the hook
prints goes to the new file:

```
/srv/shop/logs/*.log {
    daily
    rotate 14
    compress
    missingok
    sharedscripts
    postrotate
        muructl logs reopen --workers
    endscript
}
```

In development mode only the access log can go to a file, with
`--access-log-file`. `muructl logs reopen` against the run, or SIGUSR1
to its `muructl` process, opens that file again by name, and the run
does not notice a rename by itself. SIGUSR1 to a worker runs its
`on_reopen_logs` hook.

## Reclaiming disk space

`muructl logs` has subcommands that show and reclaim the space logs take.
They work on the log files of a daemon, through the daemon when one is
running. With none running they work on the files themselves, in the
daemon's log directory, or the one named by `--log-dir`. `--state-dir`
names where the daemon's state store is, which is how they know what
still exists. `muructl serve` writes its logs to standard output, so
these commands have nothing to do for it.

When the disk holding the log directory is full, a release's log relay
drops the lines it cannot write and the release goes on serving. Once it
can write again it adds a line saying how many it dropped:

```
2026-11-02T05:42:30.101Z muru.relay[4243]: dropped 120 lines that could not be written (No space left on device)
```

The lines count towards `muru_app_output_dropped_total`, and an
`output.failing` warning event says when writing starts to fail.

`muructl logs list` shows each log, its size, its archives and the total
it takes, and flags as `orphaned` a log whose release or virtual host no
longer exists. `--json` prints the same for scripts:

```console
$ muructl logs list
LOG                                           SIZE           ARCHIVES     TOTAL
access.log                                  5.2GB          3 (61.0MB)     5.3GB
apps/shop/commands/backup/                      -     20 runs (1.2GB)     1.2GB
apps/shop/r3.log                           12.0MB                   -    12.0MB
apps/shop/r1.log                          570.0MB           1 (9.0MB)   579.0MB  orphaned
edge.log                                    4.0KB                   -     4.0KB
total 7.1GB, in /var/log/muru
```

The output of each [command run](commands.md#what-is-recorded) is a file
of its own, and a command's files are listed together on one line, by
the command's directory, with how many runs they are and what they take.
They are the run's records: the daemon keeps the last
`keep_command_runs` runs of each command with their files, so `muructl
logs truncate` and `muructl logs rotate` leave them alone.

`--archives` lists each archive on a line of its own under its log,
oldest first, with its size and when it was last written, in UTC, and
each run's file under its command, the oldest run first. A log whose
file is gone and only has archives shows `-` for its size and time:

```console
$ muructl logs list --archives
LOG                                           SIZE  MODIFIED                 TOTAL
access.log                                   5.2GB  2026-11-10T05:42:23Z     5.3GB
  access.log.20261108-000000.zst            20.1MB  2026-11-09T00:00:01Z
  access.log.20261109-000000.zst            20.4MB  2026-11-10T00:00:01Z
  access.log.20261110-000000.zst            20.5MB  2026-11-10T00:00:02Z
apps/shop/r3.log                            12.0MB  2026-11-10T05:42:23Z    12.0MB
apps/shop/r1.log                                 -  -                        9.0MB  orphaned
  apps/shop/r1.log.20261101-000000.zst       9.0MB  2026-11-01T00:00:01Z
edge.log                                     4.0KB  2026-11-10T05:40:12Z     4.0KB
total 5.9GB, in /var/log/muru
```

An application, `APP@RELEASE`, `--access` or `--host HOST` narrows the
list to those logs, with the total of those alone: an application
lists the logs of all its releases and its commands' runs' files, and
`--host HOST` the file the host names for its records. A target with no log is refused. The same
targets narrow the `--json` output.

```console
$ muructl logs list shop --archives
LOG                                           SIZE  MODIFIED                 TOTAL
apps/shop/r3.log                            12.0MB  2026-11-10T05:42:23Z    12.0MB
apps/shop/r1.log                                 -  -                        9.0MB  orphaned
  apps/shop/r1.log.20261101-000000.zst       9.0MB  2026-11-01T00:00:01Z
total 21.0MB, in /var/log/muru
```

`muructl logs truncate` cuts a live log down. It needs a target
(`APP@RELEASE`, `--access`, `--host HOST` or `--all`) and `--keep SIZE`,
and leaves archives alone:

```console
$ muructl logs truncate --access --keep 100MB
  access.log from 5.2GB to 99.8MB, freeing 5.1GB
Truncate, freeing 5.1GB? [y/N]
```

It shows the space it will free and asks. `--yes` skips the question,
and without a terminal the command refuses unless given `--yes`.

- `--keep 0` empties the file in place. It needs no free disk space, so
  it is the option for a full disk. The next line goes at the new end.

- Any other size keeps that much of the newest content, cut at a line
  boundary so JSON lines stay valid, and needs room for what is kept. The
  kept part is written to a new file and swapped in, the writers open
  the new file by name, and the lines that arrived during the swap are
  added afterwards. No lines are lost, and those few lines can land
  slightly out of order.

When no daemon is running, a log is cut in place: the kept part is
written aside, the file truncated and the kept part put back, and lines
written while it is copied are lost.

`muructl logs rotate` rotates now, with the compression and `keep` of the
policy in force, for when there is disk to spare and the history is
worth having. With `APP@RELEASE`, `--access`, `--host HOST` or `--all` it
rotates that log; with none it rotates every log with content except
those flagged `orphaned`. A log with no content is left alone. It writes a
`logs.rotated` event like any other rotation.

With `rotate = 'external'`, `muructl logs rotate` refuses, since something
else owns the rotation of those files.

As with truncating, every log is rotated in place when no daemon is
running: lines written while the file is copied are lost.

`muructl logs prune` removes archives, by `--keep N` (the newest N of each
log) or `--older-than DURATION`, and with `--orphaned` the logs and
archives of releases and hosts that no longer exist. It lists what it
would remove and asks, as `truncate` does; `--yes` skips the question
and without a terminal the command refuses unless given `--yes`.
`--dry-run` only lists.

```console
$ muructl logs prune --keep 3 --orphaned
  access.log.20260101-000000.zst (61.0MB)
  apps/shop/r1.log (570.0MB)
  apps/shop/r1.log.20260101-000000.zst (9.0MB)
Remove 3 files, freeing 640.0MB? [y/N]
```

`--orphaned` needs the state store, which `--state-dir` names when no
daemon is running. A release or virtual host that still exists keeps
its log.

A command's runs' files are left alone by `--keep` and `--older-than`,
since the daemon keeps its runs by `keep_command_runs`. `--orphaned`
removes those of an application that no longer exists, and any run's
file the daemon no longer keeps a record of, which `--archives` marks
`orphaned`; a command's directory goes with its last file.
