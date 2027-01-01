# The dashboard

A development run and the daemon each serve a dashboard on a loopback
address, with the workers, requests and latency, charts over time, and
pages for looking into each worker. The daemon's needs a signed-in
session, and serves the same figures as JSON and streams its history and
events. The dashboard shows what Muru is doing and changes nothing:
every change is a `muructl` command.

## In development mode

`muructl run` serves a dashboard at `http://127.0.0.1:8081/` with the
workers, requests per second and latency over the last minute, the
WebSockets open, charts of requests, errors, latency and what is open
over time, recent requests and the host's and workers' output, refreshed every two seconds, with no
sign-in. The In flight tile counts requests not yet answered, as the
`muru_requests_in_flight` metric does, with the WebSockets open in the
tile beside it. The Muru, Queued and Delayed tiles and the charts of where the
time went and of what requests waited for, and the bar each recent
request draws of its phases, are
[described below](#where-the-time-went). The workers table shows each worker's busy slots of its
slots as Threads and as Loop, whichever it has, since WSGI requests are
held against its threads and ASGI requests against its event loop; an
open WebSocket holding a slot is counted. The Workers link opens the pages the daemon's
dashboard has for [looking into the workers](#looking-into-the-workers):
each worker's status, stacks, tasks and memory, read through the run's
admin socket. Its Processes section shows the run, its host, the log
relay and the workers as [`muructl status
--processes`](daemon.md#the-processes) does. `--dashboard ADDRESS` moves it to another loopback address and
`--dashboard off` turns it off; with `--public` it is off unless
asked for. `/metrics` on the same address is the Prometheus exposition
the [metrics guide](metrics.md) describes.

A run whose dashboard address is taken, most often by another
`muructl run`, does not start, as for its HTTP port. The message names
the instance of Muru's that holds the address, or another process when
it can be found:

```console
$ muructl run
muru: error: the dashboard's address 127.0.0.1:8081 is in use by the development run of shop in ~/src/shop (pid 4211, dashboard http://127.0.0.1:8081/); choose another address with --dashboard ADDRESS, or turn it off with --dashboard off, or stop it
```

The banner of the run's pages names the project directory it serves and
when it started, so a tab left open on another run's dashboard is told
apart.

Each recent request links to its page, `request/ID`, which shows the
run's record of it: its timing, where it was routed, its response and
headers, with secret values masked, and its connection. `/v1/requests/ID`
gives the same record as JSON, as `muructl debug request ID --json`
prints it. [Inspecting requests in development](toolbar.md) describes
the record.


On every page, "Muru" in the title banner goes back to the front page:
the run's page under `muructl run`, the node's under the daemon. A
section that refreshes keeps the place of everything in it that scrolls,
the output and the tables among them: a region scrolled to its end
stays at the end as lines arrive, and a section is left as it is while
it is being scrolled.

## Under the daemon

The daemon serves its dashboard when `--dashboard ADDRESS` on `muructl
daemon start` or a `[dashboard]` table in the configuration file names a
loopback address; any other address is refused:

```toml
[dashboard]
listen = "127.0.0.1:8090"
```

`muructl status` shows the address.

### Signing in

Every page needs a session. `muructl dashboard login` asks the daemon,
over the admin socket, for a link:

```console
$ muructl dashboard login
http://127.0.0.1:8090/login?code=3f9c...
muru: open the link within 5m to sign in; it works once
```

Opening the link gives the browser a session for twelve hours, so
whoever may use the admin socket, and only they, may sign in. A link
works once and only within five minutes, and restarting the daemon ends
every session. Opening the dashboard without a session shows how to sign
in.

When the dashboard is reached at another address, through an SSH tunnel
or a proxy that serves it under a path, `--url` prints the link under
that address instead, or the `MURU_DASHBOARD_URL` environment variable
gives it:

```console
$ muructl dashboard login --url https://example.com/proxy/8090/
https://example.com/proxy/8090/login?code=3f9c...
```

The dashboard's pages use relative addresses, so they work under any
path, and open it with the trailing slash: `https://example.com/proxy/8090/`.

`muructl open --dashboard` asks for the same link and opens it in your
browser, which is then signed in. The link passes through the command
line of the program that opens the browser, where other users of the
machine could see it while that program runs; it works once and only
for five minutes. `--print` prints it instead of opening it.

### What the page shows

- the node: the daemon's pid and version, its uptime, the listeners, the
  edge process and the routing snapshot in force;
- the last minute: requests per second, median and 95th percentile
  total time of the [requests
  served](metrics.md#the-time-of-the-requests-that-were-served), 5xx responses, requests in flight and WebSockets open,
  and [what Muru added and what was spent waiting](#where-the-time-went);
- every application's releases with their state, whether traffic goes to
  them, the workers listening, the busy slots of the slots on their
  threads and on their event loops (WebSockets hold one each), the
  WebSockets open, and requests waiting for a slot, with when maintenance mode began for an application
  in it, and the virtual hosts and routes when declared;
- the processes, as [`muructl status
  --processes`](daemon.md#the-processes) shows them: the daemon, the
  edge, each release's host, log relay and workers, and managed server
  instances, with their pids, users, uptime, CPU and memory, each
  worker's requests per second, busy slots, p95 and its event loop's
  lag for an ASGI release or its GIL wait for a WSGI one over the last
  second, and a host adopted again marked as one; a
  worker's row links to its [worker page](#looking-into-the-workers),
  and a host's or relay's to the logs below;
- the [rollouts](rollouts.md) under way and the latest that ended, with
  the candidate's share and what each is doing or why it ended;
- the last minute's requests of each worker group, as
  [latency by group](#latency-by-group);
- each running release's worker groups as the [autoscaler](scaling.md)
  sees them: workers, policy, the workers' CPU, GIL wait and event loop
  lag, the diagnosis with the tuning it suggests, and the last decision;
- the [WebSockets](asgi.md#watching-websockets) open, counted by endpoint
  and the longest open listed;
- charts of requests and errors per second, of the median and 95th
  percentile total time, of requests in flight and WebSockets open, of
  [where the time went](#where-the-time-went), of what requests waited
  for, and of the edge's own loop lag and CPU, over the last hour at
  one second or, with `?range=24h`, the last day at one minute;
- recent requests across every release, each with
  [a bar of its phases](#recent-requests), the last fifty events (new ones
  arriving as they happen), and the tail of each serving release's log.
  Times are shown on your browser's local clock, with the full UTC time
  when you hover over one.

### Where the time went

The tiles and charts here are drawn from the
[phases of a request](metrics.md#where-a-requests-time-goes) and are
on the run's dashboard and the node's alike. The means and percentiles
are of the requests a worker or an upstream took: one that Muru refused
or answered itself is in the requests and errors per second alone.

Two tiles of the last minute:

- **Muru** is what Muru itself added to a request, on average: its
  time at the edge before it waited for a worker, and crossing to the
  worker and back (the `edge`, `transit` and `return` phases). It is
  given in microseconds, with its share of the mean total time.
- **Queued** is what a request spent waiting for a worker, on average
  (the `queue` phase), with its share. It grows when every slot of a
  group is busy, which more processes or threads, or the
  [autoscaler](scaling.md), answer.
- **Delayed** is what a request spent inside its worker before the
  application was called, on average: waiting for a thread to pick it
  up, for the GIL, and under ASGI for the event loop to run it (the
  `pickup`, `gil` and `loop` phases), with its share. It grows with
  how the worker's Python is shared out between its requests, which
  its threads, processes and concurrency settle.

A fourth tile, **Throttled**, is there when the
[CPU quota stopped the container](containers.md#a-cpu-quota-that-stops-the-container)
in the last minute, with the share of the quota's periods in which it
did.

Three charts:

- **Where the time went** stacks the mean time per request in each
  phase, in the order a request goes through them. Blues are Muru's own
  phases (`edge`, `transit`, `prepare`, `return`), ambers and reds are
  waiting (`queue`, `pickup`, `gil`, `loop`) and greens are the
  application (`handler`, `body`). The legend gives each phase's time
  and its share of the total at the point under the pointer. A phase
  only some requests go through, as `loop` is for ASGI, is averaged
  over all of them, so the stack's height is the mean total time.
- **What requests waited for** draws the 95th percentile of what the
  workers measured a request waiting for: for the GIL where the worker
  hands the request to Python, for the event loop, and through garbage
  collections. The GIL line is a sign of contention and not the time
  lost to it, which is inside the handler phase. The dashed line, on the right
  axis, is how much of the busiest worker group is in use, its
  [`muru_capacity_utilization`](metrics.md#saturation-for-an-autoscaler),
  so the waits are seen to rise with load.
- **The edge**, on the node's page, draws the 95th percentile of how
  late the edge's own runtime woke and the CPU the edge process used,
  as a share of one core on the right axis. When these rise, every
  other figure is inflated by the edge itself.

### Recent requests

Each recent request has its total time and, under Phases, a bar of
where that time went: the request's phases side by side, each as wide
as its share of the total, in the colors of the chart above. Hovering
over the bar lists each phase in milliseconds, and after them what the
worker measured the request waiting for where it waited: for the GIL,
for the event loop, and through garbage collections. A request no
worker timed, as one the edge answered itself, has its queue and
application times alone.

Two boxes above the table leave the requests that spent over half of
their total time in one place. "queued" leaves those that waited for a
worker for that long, and "delayed" those that waited inside their
worker: for a thread, for the GIL and for the event loop. With both
set, the requests that were either are left. They stay set as the
table refreshes. In the bar the queue is purple and the three delays
are amber to red, so the two are told apart at a glance.

### Latency by group

The node's page has a table of the last minute's requests, a row for
each application, release and worker group that completed any:

- requests per second, and the 95th percentile total time of those that
  were served, which is `-` when none was;
- the mean time per request served in the `edge`, `queue`, `pickup`, `gil`,
  `loop` and `handler` phases;
- **Muru**, the share of the mean total that Muru itself added, as the
  tile gives it for every request together.

### Looking into the workers

Each running release on the page links to its workers, where the
dashboard shows what [`muructl debug`](debugging.md) shows:

- the release's workers as `debug status` lists them: pid, group,
  uptime, requests served, what its threads and its event loop hold and
  for how long, memory, whether the edge routes to it, and whether each
  is starting, ready, being debugged, being replaced or retiring,
  refreshed every two seconds;
- each worker's contention over the last minute, in the same table,
  [as below](#contention);
- their stacks as `debug stacks` shows them: the Python stack of every
  thread with the request each is serving, threads showing the same
  stack across workers shown once, taken when the page opens and again
  on request.

Each worker links to a page of its own with its status, its stacks, its
asyncio tasks as `debug tasks` shows them, and, when asked for, its
memory as `debug memory` shows it: resident, proportional and unique
size, the garbage collector's counts, and the object types it holds most
of. Counting the objects holds the interpreter while it runs, so the
page takes it only on request, and it is recorded as a `debug.memory`
event as the command is.

#### Contention

Five columns of the workers table say what held each worker up over
the last minute, from what the worker reports of itself. They fill in
once its reports span five seconds.

| Column | What it is | Marked from |
| --- | --- | --- |
| GIL wait | seconds its threads waited for the GIL per second, as a percentage, measured where the worker hands a request to Python: a sign of contention, not the time lost to it; over 100% with several threads waiting at once | 10% |
| Loop lag | how late its event loop's heartbeat ran, the 95th percentile | 100 ms |
| Loop waiting | [requests waiting on its event loop](scaling.md#requests-waiting-on-the-event-loop), now and the most there were, as `2 / 14` | a most of 10 |
| GC | the share of its time spent in garbage collection | 10% |
| CPU | its CPU time per second, as a share of one core | 80% |

A cell is empty where the figure does not apply: the loop's columns
for a worker with no event loop, and GIL wait on a build of Python
without the GIL. A marked cell is at or over its column's threshold,
which the column's heading gives when you hover over it.

Above the table is a line for each of the release's worker groups that
something holds back, with the
[scaling diagnosis](scaling.md#watching-and-overriding) of it and the tuning
it suggests: the workers busy, the GIL contended, requests waiting on
the event loop, the edge behind, the CPU quota throttling, and the
rest of that table. A group in a named group has its name in front.
There is no line when nothing holds a group back.

A page is at `workers?release=APP@RELEASE` and `worker?release=APP@RELEASE&worker=N`
under the dashboard's address, `worker=GROUP/N` for a worker of a named
group; a release that is not running says so in place of its workers.

### JSON for scripts

The same figures are served as JSON, each path answering with what the
page shows. A script signs in with a token rather than a link:

```console
$ muructl dashboard login --token
5be0...
$ curl -H "Authorization: Bearer 5be0..." http://127.0.0.1:8090/v1/apps
```

A token lasts twelve hours, or until the daemon restarts.

| Path | Holds |
| --- | --- |
| `/v1/status` | the node and the last minute's summary |
| `/v1/apps` | applications with their releases |
| `/v1/apps/APP/releases` | one application's releases |
| `/v1/hosts`, `/v1/routes` | virtual hosts and routes |
| `/v1/rollouts` | rollouts, those under way first, then the latest ten |
| `/v1/services` | the [services](services.md), each with its state, the instances running over those declared, its restarts and its command |
| `/v1/scaling` | each running release's worker groups, as `muructl scale status` shows them |
| `/v1/requests` | recent requests, newest first |
| `/v1/websockets` | the WebSockets open: `open`, `endpoints` counted by path pattern, and `sockets`, the longest open first |
| `/v1/events` | recent events, newest first |
| `/v1/processes` | the processes as `muructl status --processes --json` prints them |
| `/v1/debug/OP?release=APP@RELEASE` | a release's workers' answers to `status`, `stacks`, `tasks` or `memory`, as `muructl debug OP --json` prints them, one worker with `&worker=N` or `&worker=GROUP/N`; 409 when the release is not running |
| `/v1/history?range=1h` | the charts' points, one a second for the last hour, or one a minute for the last day with `range=24h`; each is an array, [described below](#the-points-of-the-history) |
| `/v1/history/stream` | each new point as a Server-Sent Event of type `point` |
| `/v1/events/stream` | each new event as it happens, as a rendered table row (type `event`) and as JSON (type `json`) |
| `/metrics` | the Prometheus exposition, which needs no session |

A development run serves `/v1/history`, `/v1/history/stream`,
`/v1/websockets` and `/v1/processes` too.
The history is computed from the edge's own counters once a second (the
daemon asks its edge for them), so rates are exact and the percentiles
come from the request histogram; a day's points fold each minute's
seconds into mean rates and the worst percentiles.

The history is recorded whether or not a dashboard is served, by the
daemon, by a development run and by `muructl serve`, and the
[admin API](admin-api-client.md) gives it out with each value under its
name: `GetHistory` answers with the points of a range, all of them or
those after a given second, and `WatchHistory` streams each new point as
it is recorded.

### The points of the history

A point of `/v1/history` is an array of 25 values, read by position:

| Position | Value |
| --- | --- |
| 0 | the second, Unix time |
| 1, 2 | requests and 5xx responses per second |
| 3, 4 | median and 95th percentile total time, in milliseconds |
| 5 | requests in flight |
| 6 | workers listening |
| 7 | WebSockets open |
| 8 | mean total time, in milliseconds |
| 9 to 18 | mean time per request in each phase, in milliseconds: `edge`, `queue`, `transit`, `pickup`, `gil`, `prepare`, `loop`, `handler`, `return`, `body` |
| 19, 20, 21 | 95th percentile of what the workers measured a request waiting for, in milliseconds: for the GIL, for the event loop, and through garbage collections |
| 22 | how much of the busiest worker group is in use, as `muru_capacity_utilization` gives it |
| 23 | 95th percentile of how late the edge's runtime woke, in milliseconds |
| 24 | CPU the edge process used per second, as a share of one core |

The times from position 8 on are given to the microsecond. A phase's
mean is over every request completed in the period, whether or not it
went through the phase, and `queue` includes any time opening a
connection to the worker. A minute's point weighs each second's means
by its requests.

The pages are served with a strict content security policy, and the
address is loopback, so reaching the dashboard from elsewhere means an
SSH tunnel or a proxy of your own in front of it. A page from the same
origin may show the dashboard in a frame, so behind jupyter-server-proxy
it opens in a JupyterLab pane; pages from other sites may not frame it.
The charts are drawn by uPlot and the live updates by the htmx
Server-Sent Events extension, both vendored into the binary.

## Making changes

The dashboard has no buttons or forms, and its JSON paths only read: it
answers every request but GET with 405. What would change something is a
`muructl` command, against the daemon or the development run the
dashboard shows:

| To | Run |
| --- | --- |
| Turn [maintenance mode](error-pages.md#maintenance-mode) on or off | `muructl maintenance on APP`, `muructl maintenance off APP` |
| Move all of an application's traffic to a ready release | `muructl rollout bluegreen APP@RELEASE` |
| Roll back to the previous release | `muructl rollback APP` |
| Take a release out of traffic and stop it | `muructl drain APP@RELEASE` |
| Pin a worker group's count, or let the autoscaler decide again | `muructl scale APP@RELEASE --group GROUP --processes N`, or `--unpin` |
| Replace a worker | `muructl restart APP@RELEASE --worker N` (or `GROUP/N`), with `--force` to kill it at once |

Every link or token `muructl dashboard login` issues is recorded as a
`dashboard.login_issued` event.
