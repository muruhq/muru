# Timeouts

Every timeout has a name, a default, and a response the client sees when
it fires:

| Name | Default | Measured | When it fires |
| --- | --- | --- | --- |
| `header_read` | 30s | from the connection's first byte to a complete request head | the connection is closed |
| `queue` | 5s | from arrival to a worker thread picking the request up | 503 `queue_timeout` with `Retry-After: 1`, or `cold_start_timeout` when the group had no worker and none started; it is [shorter while the workers are behind](#when-the-workers-are-behind) |
| `deadline` | 60s | from arrival to the response head | 504 `deadline`; the worker is told to abandon the request, and its place is free for another once it has |
| `body_idle` | 60s | between two chunks of a streamed request body | 408 `client_timeout` if no response has started |
| `response_idle` | 60s | between two chunks of a streamed response, and while the client [takes nothing](#clients-that-stop-reading) of a response that is there for it | the response is cut off and the connection closed; over HTTP/2 only the response is, when it is the client that takes nothing |
| `keep_alive` | 20s | an idle keep-alive connection waiting for its next request | the connection is closed (see the [connections guide](connections.md)) |
| `keep_alive_proxy` | 75s | the same, for a trusted proxy's connection | the connection is closed |

`queue` is the one to tune when the application is overloaded: a short
queue timeout turns a backlog into fast 503s with a `Retry-After`, which
load balancers and clients handle better than slow successes. `deadline`
bounds the slowest acceptable request; the access log shows `app=` time per
request, so the right value is the slowest legitimate one plus margin.
`queue` says how long a request may wait, and
[`max_queued_requests`](#how-many-requests-may-wait) how many may wait at
once. When the workers have been behind for a while, Muru [shortens the
wait](#when-the-workers-are-behind) by itself.

Timeouts are of two kinds. Those about a request say how long it may
wait, run and pause: `queue_timeout`, `request_deadline`,
`body_idle_timeout` and `response_idle_timeout`, with its largest body,
`max_body_size`, and the largest message of a
[WebSocket](asgi.md#websockets), `websocket_max_message_size`. The
application asks for them and the operator caps
what it may ask. Those about a connection and about a worker are set
where they apply, and are the rest of this page.

## What the application asks

An application sets the limits on a request in the `[tool.muru]` table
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
max_body_size = "50MB"

[tool.muru.groups.reports]
paths = ["/reports"]
processes = 2
timeouts = { queue_timeout = "20s" }
```

| Where | Keys | For |
| --- | --- | --- |
| `[tool.muru]`, or a release's table in an applied file | `max_body_size`, and `queue_timeout`, `request_deadline`, `body_idle_timeout` and `response_idle_timeout` in `timeouts` | every request no rule covers |
| a [`[[tool.muru.requests]]` rule](request-settings.md) | the same | the requests the rule covers |
| a [worker group](worker-groups.md) | `queue_timeout` in `timeouts` | how long a request waits for one of the group's workers |

What a request asks for is the first of these that sets it:

1. the rules that cover it, in [their order of rank](request-settings.md#which-rule-wins);
2. for `queue_timeout`, the worker group that serves it;
3. the release;
4. the default.

Here a request under `/reports` has 300 seconds wherever it is routed
from and waits up to 20 seconds for one of the group's two workers, and
every other request has 20 seconds. The keys are part of the release
under `muructl run`, `muructl serve` and the daemon alike, and `muructl
deploy` takes them from the source's table.

## The operator's caps

The operator sets the most an application may have. Each of these takes
`max_body_size`, `queue_timeout`, `request_deadline`,
`body_idle_timeout`, `response_idle_timeout` and
`websocket_max_message_size`:

| Where | Caps |
| --- | --- |
| `--max-body-size`, `--websocket-max-message-size` and `--timeout` on `muructl run` and `muructl serve` | the run |
| `[run.limits]` in [`muru.local.toml`](run-settings.md#your-own-machine-murulocaltoml) | a `muructl run` on that machine |
| `[serve.limits]` in the [serve file](containers.md#the-serve-file), `MURU_SERVE_MAX_BODY_SIZE`, `MURU_SERVE_WEBSOCKET_MAX_MESSAGE_SIZE` and `MURU_SERVE_TIMEOUT` | a `muructl serve` |
| the daemon's `[limits]` table | every request of the node |
| a [virtual host's](virtual-hosts.md#settings-for-a-hosts-routes) `limits` | the host's requests |
| `[app.NAME.limits]`, or `muructl app set NAME --limit` | the application's requests |
| a route's `limits` | the route's requests |

`--timeout` names the four timeouts `queue`, `deadline`, `body_idle` and
`response_idle`:

```
muructl run app:application --max-body-size 500MB --timeout deadline=30m
```

```toml
[limits]
max_body_size = "1GB"

[host.api]
names = ["api.example.com"]
limits = { request_deadline = "30s", queue_timeout = "2s" }

[app.shop.limits]
max_body_size = "200MB"

[[route]]
host = "api"
path = "/reports"
app = "shop"
limits = { request_deadline = "10m" }
```

Where nothing sets a cap it is 100MB for the body, 30 seconds for the
queue, 10 minutes for the deadline, 5 minutes for each idle timeout and
64MB for a WebSocket message.

A request has what the application asks, or the default, lowered to the
caps over it:

1. the cap of the most specific of its route, its application and its
   virtual host that states one;
2. the node's cap: the daemon's `[limits]`, or the run's or the serve's
   own.

A cap never gives a request more than the application asked for. Here a
request for `/reports/monthly` on `api.example.com` has the 300 seconds
its rule asks for, under the route's 10 minutes, and every other request
of the host has at most 30 seconds. `[app.shop.limits]` holds for every
release of `shop` as soon as it is set, the serving one included.
[Caps and defaults](../how-it-works/configuration.md#caps-and-defaults)
has the cases one by one.

A route to an [upstream](upstreams.md) or to static files has no
application to ask, so its `limits` are the values its requests have,
lowered to its host's and the node's caps.

The limits are those of the route the client's request matched: an
[internal redirect](internal-redirects.md) to another route keeps them.
`header_read_timeout` is read before the request names its host, so it
is set for the node, in the daemon's `[limits]` table or with `--timeout
header_read=`, or for a
[listener](connections.md#a-listeners-own-limits).

## When a cap lowers what was asked

A limit the application asked for and a cap lowered is reported, with
the cap and what raises it. `muructl run` and `muructl serve` say it as
they start. `muructl deploy` says it as it deploys, `muructl apply` for
each release it adds, and both in their `--dry-run`:

```
muru: warning: /uploads asks for max_body_size 500MB; lowered to the cap of 100MB (raise it with --max-body-size, or max_body_size in [run.limits] of muru.local.toml)
```

```
muru: warning: the release asks for request_deadline 3600s; lowered to the cap of 600s (the daemon's [limits])
```

The caps are those the command leaves: a limit that a file changes along
with the release is counted as changed. An apply that lowers a cap and
adds no release gives no warning for the releases already there.

`muructl release show` lists what the caps lower now, `--print-config`
lists the caps and what they lower, and
`muructl deployment show --effective` lists every route's limits with
where each came from:

```
#   shop@r7: max_body_size = 5MB (the release)
#   shop@r7 requests /reports: timeouts.request_deadline = 300s (the requests rule)
#   shop@r7 group reports: timeouts.queue_timeout = 20s (the worker group)
#   route api /: timeouts.request_deadline = 20s (release shop@r7)
#   route api /: timeouts.queue_timeout = 2s (default 5s; lowered to the cap of host api's limits)
```

A default that a cap lowers is not reported as a warning. The 413 and
504 pages of a request a cap bounded name the cap.

## When the workers are behind

A burst of requests and an overload look alike at first: more arrive than
the workers can take, and the rest wait. A burst passes, and everyone in it
is served if the workers get to them within `queue_timeout`. In an overload
the queue never empties. With a queue timeout of 5 seconds, every request
would then wait for nearly 5 seconds, by which time many clients have given
up, and the workers would spend their time on answers no one reads.

So Muru shortens the wait while the workers are behind:

| | A request may wait for | With the default of 5s |
| --- | --- | --- |
| As a rule | `queue_timeout` | 5s |
| The workers are behind: no request has had a worker within a tenth of `queue_timeout`, for half of `queue_timeout` | a fifth of `queue_timeout`, but at least twice as long as a request holds its place in a worker | 1s, once no request has had a worker within 0.5s for 2.5s |

The wait is the whole `queue_timeout` again once every request has had a
worker within that tenth for half of `queue_timeout`, or as soon as none
waits. So it stays short through an overload in which the application is
faster at some moments than at others. Each worker group is judged by its
own requests, and so is a [mount](mounts.md) with threads or `concurrency`
of its own, so a slow group does not shorten the wait of the others.

A request is also refused at once when it would not be reached in the time
it may wait. Muru knows how many wait before it and how fast the workers
take them, once it has watched them take 32 or more. A client is so told
within a millisecond or two what it would otherwise be told after seconds.
When no request gets a worker at all, because every one is held by a request
that does not end, there is no pace to go by, and each waits for the whole
of `queue_timeout`.

Both are answered 503 `queue_too_slow` with `Retry-After: 1`. The [access
log](logging.md) has `queue=` for how long the request waited, which is next
to nothing for one refused at once. A request that waited for the whole of
`queue_timeout` is `queue_timeout` as before.

There is nothing to set but `queue_timeout` itself, which the other times
follow. A service whose requests always wait for more than a fifth of it,
because its clients are willing to, such as a batch job that keeps 50
requests open to a few threads, needs a longer one:

```toml
[tool.muru.groups.reports]
paths = ["/reports"]
timeouts = { queue_timeout = "30s" }
```

Here a request waits for 30 seconds as a rule, and for 6 while the workers
are behind.

To see whether the workers are behind:

- The log has a warning, `the workers are behind`, with the group and how
  long a request may wait, at most once a minute, and a line when they have
  caught up.

- `muructl requests` has a column `WAITS-AT-MOST` for the groups it is true
  of.

- The [metrics](metrics.md) have `muru_queue_behind`, 1 while they are, and
  `muru_queue_refused_total` with the limit `wait` for the requests
  answered `queue_too_slow`.

More workers are the cure when it happens in ordinary traffic. A group that
[scales](scaling.md) takes the requests that are refused as a reason to
grow, as it does those that wait.

An event loop takes up to `concurrency` requests at once, 1,000 by default,
and those wait inside the worker, where Muru does not see them as queued.
For an ASGI application whose requests compute, a lower
[`concurrency`](asgi.md) keeps them in the edge's queue, where they can be
told in time.

## How many requests may wait

A request that finds every worker busy waits in the edge. At most 2,500
requests wait at once, or 500 under `muructl serve`, unless
`max_queued_requests` says otherwise. One more is answered 503 `queue_full`
with `Retry-After: 1` at once, before its body is read. Requests that are
running do not count, and one that finds a worker free is never refused.

The limit is there for the memory that waiting requests take, which the
time they may wait does not bound: at 10,000 requests a second, 50,000 can
arrive within 5 seconds. Each takes about 44 KB in the edge while it waits,
or 57 KB over TLS, so 1,000 take about 44 MB or 57 MB. That is measured
with small requests, each on an HTTP/1.1 connection of its own. While
requests come and go quickly, as they do in an overload, it is up to twice
as much or more: with 2,500 waiting and more being refused, the edge of a
daemon grew from 32 MB to 213 MB, and to 239 MB over TLS. `muructl serve` has
the lower limit because a [container has little memory to spare for
it](containers.md#where-the-memory-goes).

The option limits a different set of requests at each place it is set:

| Where | Counts | Default |
| --- | --- | --- |
| `[limits]` of the daemon; `[tool.muru.serve]`, `[serve]` or `--max-queued-requests` for `muructl serve`; `--max-queued-requests` for `muructl run` | every request that waits in the edge | 2500; 500 for `muructl serve` |
| `[app.NAME.limits]`, or `muructl app set NAME --limit` | those of one application, all its worker groups together | none |
| `[tool.muru]`, or a release's table in an applied file | those of each of the release's worker groups | none |
| a [worker group](worker-groups.md) | those of that group | the release's |

A request is refused when any limit over it is reached, and 0 is no limit.

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
processes = 2
threads = 8
max_queued_requests = 200

[tool.muru.groups.reports]
paths = ["/reports"]
processes = 1
max_queued_requests = 10
timeouts = { queue_timeout = "20s" }
```

Here 10 requests may wait for the slow group, for up to 20 seconds each.
The next one for `/reports` is refused, whatever room the default group
has. On a node with several applications, an operator can keep one from
taking every place in the queue:

```
muructl app set shop --limit max_queued_requests=500
```

That holds for the release that is serving, with no new deploy, and
`muructl daemon reload` applies a changed `[limits]` table at once. The
requests that wait already stay.

Raise the limit when bursts of more requests than that are ordinary and the
workers get through them within `queue_timeout`, and lower it where the
edge has less memory to spare. How long a request waits is better left to
[`queue_timeout`](#when-the-workers-are-behind), which holds however fast
the workers are: a queue of 1,000 is a wait of a third of a second for
workers that answer 3,000 requests a second, and of 10 seconds for workers
that answer 100.

`muructl status` shows the limit of the whole edge, and the
[metrics](metrics.md) have the limits as `muru_queue_limit`, the requests
that wait as `muru_queue_depth` and those refused as
`muru_queue_refused_total`, by the limit that refused them.

A request for a group with no worker, such as one [scaled to
zero](scaling.md#scale-to-zero), waits for one to start and counts in the
same way. If it is refused, the group is started all the same. Requests
for a [managed server](managed-servers.md) are not counted.

## The caps in force

`muructl status` lists the node's caps on one line, each with what it
comes from: `daemon` for a key the daemon's `[limits]` table states and
`built-in` for one it does not.

```console
$ muructl status
...
caps     max_body_size 100MB (daemon), queue_timeout 30s (built-in), request_deadline 5m (daemon), body_idle_timeout 5m (built-in), response_idle_timeout 5m (built-in), websocket_max_message_size 64MB (built-in)
```

Under `muructl run` a cap comes from `[run.limits]` or the option that
set it. Under `muructl serve` each cap names what set it: the option,
the variable, or `[serve.limits]` with the file it is in. Each of the
four request timeouts names its own, so a variable that sets one leaves
the others with the serve file's:

```console
$ MURU_SERVE_TIMEOUT=queue=10s muructl serve --config /etc/shop/serve.toml --max-body-size 20MB
...
$ muructl status
...
caps     max_body_size 20MB (--max-body-size), queue_timeout 10s (MURU_SERVE_TIMEOUT), request_deadline 90s ([serve.limits] in /etc/shop/serve.toml), body_idle_timeout 5m (built-in), response_idle_timeout 5m (built-in), websocket_max_message_size 64MB (built-in)
```

`muructl serve --print-config` names the same for each cap in its line
of caps.

`muructl app show` lists the caps in force for one application beneath
its settings, and `muructl deploy --dry-run` lists them for the
application a deploy is for, whether or not the release asks for more
than any of them. For an application that does not exist yet they are
the node's.

```console
$ muructl app show shop
limits.max_body_size = 50MB
caps in force on what its releases ask for a request:
  max_body_size 50MB (the application)
  queue_timeout 30s (built-in)
  request_deadline 5m (the daemon's [limits])
  body_idle_timeout 5m (built-in)
  response_idle_timeout 5m (built-in)
  websocket_max_message_size 64MB (built-in)
  queue_timeout 2s by host api (host api)
  max_body_size 20MB by route api/uploads (route api/uploads)
```

The first six lines are the caps on a request that no host or route
caps: the application's own where it sets one, else the node's. A line
`by host` is a cap a virtual host sets on a key the application does
not, which holds for requests that come by that host. A line `by
route` is a cap a route sets, which holds for requests that come by
that route. A request takes its route's cap on a key, else its host's,
else the one of the first six. No cap is above the node's: one the
node lowers shows the node's value and names the node.

With `--json`, `muructl status` gives the node's caps as `caps`, and
`muructl app show` and `muructl deploy --dry-run` give an
application's as `caps_in_force`. Each cap has its `key`, its `value`
in bytes for a size and milliseconds for a duration, its `text` as a
configuration file writes it, `from`, and the `host` and `path` of a
host's or a route's cap. The admin API gives the same lists: `caps` on
`GetStatus`, and `caps_in_force` on `GetApp` and on the plan of
`PlanDeploy`.

## Clients that stop reading

A response that is larger than the buffers between the application and the
client keeps its place in the worker until the client has taken most of it.
A client that stops reading would keep it for good, so `response_idle` bounds
that too: when the client takes nothing for that long, while there is some of
the response for it to take, the response is cut off and the place is free
for another request. It can take up to the `keep_alive` timeout longer, 20
seconds by default, before Muru notices.

Any progress starts the time again. A client on a slow line gets all of its
response, however long that takes, as long as it reads a couple of kilobytes
a second. An event stream with nothing to send is not cut for its client's
sake, though `response_idle` still bounds how long the application may be
silent.

A download or a video player that is paused for longer than the timeout is
cut off as well, and has to ask for the rest. Where that matters, give those
paths a longer `response_idle_timeout` with a
[requests rule](request-settings.md).

The metric `muru_responses_stalled_total` counts the responses that were cut
off so, by listener.

## Past the deadline

A request past its deadline keeps running in the worker after the client
has been answered, unless a soft timeout interrupts it or a hard timeout
replaces its worker. Both are off by default.

The host raises the event `request.past_deadline` (warning) once for
each such request, within a second or two of its deadline, naming the
worker, the request and where its thread was, when the worker answers
for its stacks within a second:

```
request.past_deadline: worker 0 (pid 41213): request 01J9Z3 GET /report is past its deadline, 60.0 s after the worker took it at report.py line 88 in totals, called from report.py line 40 in report; the client was answered 504 and the request goes on in the worker
```

When the response had begun before the deadline, no 504 was sent and the
client can still receive all of it. The event then ends with `its response
had begun by then and goes on`. A response that is often reported so is
long, or its client is slow to take it.

`muructl requests --list` no longer lists a request the client has been
answered for, but its thread is still held: `muructl debug status`
counts it under THREADS and THREAD-OLDEST, and `muructl debug stacks`
shows where it is. An event stream, another response with
`X-Accel-Buffering: no` and a WebSocket raise no event, since they are
meant to last.

The application can see
the deadline coming: `environ["muru.request_deadline"]`, or `request_deadline` in
an ASGI scope's `extensions["muru"]`, is when the edge gives up, in seconds
since the epoch, so a handler can skip work it has no time left for:

```python
import time

def application(environ, start_response):
    if environ["muru.request_deadline"] - time.time() < 2:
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
them: `max_body_size`, 10MB unless the application asks for another,
with 413 `body_too_large` when it is passed. The application asks for it
in its `[tool.muru]` table and, for some of its paths, in a
[rule](request-settings.md), and the operator [caps
it](#the-operators-caps).
