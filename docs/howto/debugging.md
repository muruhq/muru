# Inspecting workers

`muructl debug` looks into the workers of a release through the daemon,
the host and the worker's control connection, so nothing listens anywhere
new. Each command takes a release as `app@release`, or an application for
its current release, and asks every worker unless `--worker` names one;
`--json` prints each worker's answer as JSON.

A worker is named by its index within its group: `--worker 1` is worker
1 of the default group, and a worker of a named group takes the group's
name in front, as `--worker reports/1`. The same name is in the
worker's process title, in `muructl status --processes`, in the access
log's `worker` and `group` fields and in the tags of its lines in the
release's log, `muru.worker[1]` and `muru.worker[reports/1]`.

A development run serves the same commands: `muructl run` has an admin
socket of its own, which a command run from the project directory finds
without a flag, and the run's application and release are the ones its
terminal names, so `muructl debug stacks app` reads the run's workers.
The application can be left out, since a run serves only one:
`muructl debug stacks` does the same, and so does `muructl serve`'s
socket inside a container.
`debug exec` and `debug attach` need no `debug_exec` there, since the
person at the terminal started the workers. `muructl status` says which
socket a command found.

```
muructl debug status shop
muructl debug stacks shop@r3 --worker 1
muructl debug tasks api
muructl debug inspect shop --json
```

The daemon's [dashboard](dashboard.md#looking-into-the-workers) shows
the status, stacks, tasks and memory of a release's workers too, and so
does a run's, from the Workers link on its first page.

`muructl status --processes` shows which processes make up the instance
and what each is: the run or the daemon, the edge, each release's host,
log relay and workers, with their pids, CPU, memory and each worker's
figures over the last second, and `--watch` keeps the view live. The
[daemon guide](daemon.md#the-processes) describes it.

## Status

Each worker's pid, group, uptime, requests served, the modules it has
loaded since the fork, what it holds as of the moment it answers, its
memory, whether the edge routes to it, and its state.

```
WORKER  PID      GROUP      UP       REQUESTS   MODULES  THREADS  THREAD-OLDEST  RSS     USS     ROUTED  STATE
0       41213    default    5m18s    12044      38       1/4      0.1s           48MB    31MB    yes     ready
1       41214    default    5m18s    11980      38       0/4      -              47MB    30MB    yes     ready
```

MODULES counts the modules the worker loaded for the first time after
it started serving: those the host did not load before the fork, which
cost each worker separately and add to whichever request needs them
first. The count settles once the workers have served each kind of
request; one still growing long after its worker started says code is
loaded late, and the [toolbar's Timing panel](toolbar.md) shows which
modules a request loaded and what asked for them.

THREADS is the application threads busy of the worker's threads, and
THREAD-OLDEST how long the longest has been held: a request holds its
thread from the moment a pool thread picks it up, so one waiting at
`breakpoint()` or streaming its response, which the timeouts leave
alone, is counted for as long as it holds the thread. A worker with an
event loop shows LOOP, the requests on the loop of its `concurrency`,
and LOOP-OLDEST; open WebSockets are left out of both, since a socket
may stay for hours, and `muructl websockets` counts them. Beside them,
SYNC is the threads running synchronous code for the loop, of the
threads that may: an ASGI application whose views call blocking code
fills them, and at `8/8` every new call waits for a thread while the
loop itself has room. Such code runs on one of
[three pools](asgi.md#one-event-loop-per-worker), the loop's own,
anyio's and asgiref's shared thread, and SYNC is the fullest of them,
the one whose calls wait first; `--json` gives each as `sync_pools`.
SYNC-OLDEST is the age of the oldest request with a call on the loop's
pool or asgiref's thread, and a dash when the busy threads are anyio's.

```
WORKER  PID      GROUP      UP       REQUESTS   MODULES  LOOP      LOOP-OLDEST  SYNC    SYNC-OLDEST  RSS     USS     ROUTED  STATE
0       41213    default    5m18s    12044      38       31/1000   4.2s         8/8     4.2s         52MB    34MB    yes     ready
```

A worker shows the sides it has, and the table the columns any worker
of the release has, so a WSGI release has the thread columns and an
ASGI release the loop and sync columns. `muructl debug stacks` names,
on each thread of the pool, the request whose call it is running. Every header is one word, so a script can
pick a column by its name.

The figures are as of the moment the status answers: the host asks each
worker, and one that does not answer within a second, which is a hung
one, is shown from its last report, up to a second old, its figures
marked with a star. STATE is `starting`, `ready`, `debugging` (a
debugger session is open, so the worker takes no requests), `replacing`
(a fresh worker is taking its place) or `retiring` (scaled in). ROUTED
says whether the edge sends it requests: a replacement that is ready
but not yet announced to the edge reads `ready` and `no`.

## Requests in flight

`muructl requests` shows the requests in flight now, as `muructl
websockets` shows open sockets: those queued at the edge for a worker
slot, those holding a thread, and those on an event loop, with the age
of the oldest of each, one row per worker group, since the edge queues
per group and a count per release would hide which group is starved.
The thread columns show for a release whose workers run requests on
threads, the loop columns for one with an event loop:

```console
$ muructl requests shop
RELEASE              GROUP        QUEUED  QUEUED-OLDEST  THREADS  THREAD-OLDEST  LOOP   LOOP-OLDEST
shop@r7              default      3       1.2s           8/8      1m02s          14     31.0s
shop@r7              reports      0       -              2/4      4.1s           -      -
```

A column `WAITS-AT-MOST` follows while the workers of a group are [so far
behind](timeouts.md#when-the-workers-are-behind) that a request may wait for
less than its queue timeout, with how long it may.

`--list` lists them, the oldest first, with `--limit` (100) on how many:

```console
$ muructl requests shop --list --limit 4
AGE     PHASE     STAGE     KIND   WORKER   PID     THREAD   QUEUED   CPU     STATUS   HEAD   BYTES   ROUTE   REQUEST                CLIENT      REQUEST-ID
1m02s   waiting   handler   wsgi   1        48190   3        0.2ms    12ms    -        -      -       /       GET /checkout          10.0.0.7    01M5R1GN3RD59QX94CBQH28ENT
31.0s   waiting   loop      asgi   0        48188   -        0.2ms    -       -        -      -       /live   GET /live/summary      10.0.0.9    01M5R1GN3RD59QX94CBQH28ENV
4.1s    sending   handler   wsgi   1        48190   0        1.31s    2.64s   200      85ms   812kB   /       GET /reports/annual    10.0.0.7    01M5R1GN3RD59QX94CBQH28ENW
1.2s    queued    -         -      -        -       -        -        -       -        -      -       /       GET /reports/monthly   10.0.0.12   01M5R1GN3RD59QX94CBQH28ENX
```

| Column | Meaning |
| --- | --- |
| `PHASE` | `queued` for a worker, `waiting` for the response head, `sending` the body, or `sending-file` when the edge sends it from a file the application handed it |
| `STAGE` | [How far it has got in its worker](#how-far-a-request-has-got): `pickup`, `gil`, `prepare`, `loop` or `handler`. `-` for a request that is queued, and until its worker has said |
| `WORKER`, `THREAD` | The worker that has the request, and which of its application threads the request is on, by the number the [access log's record](logging.md#the-json-line) has for it. `THREAD` is `-` for a request that is queued, for one on an event loop, and for the first fifth of a second or so in its worker |
| `PID` | The process ID of that worker. A worker that takes the place of another has its index, and the two can both have requests for a while, which the process ID tells apart |
| `QUEUED` | How long it waited for a worker |
| `CPU` | The CPU time its application thread has used for it, as of the last second or so. `-` for a request that has been on no application thread, until its worker has said, and where the [CPU time of requests](metrics.md#the-cpu-time-of-requests) is not measured |
| `STATUS`, `HEAD` | The response's status, and how long after the worker took the request its head arrived |
| `BYTES` | How much of the body has been sent |
| `ROUTE` | The path of the route that took it, as it is configured, and `-` for an application that is served without a route, as under a development run |

A request whose client has left is not in the list, though a thread that
is in the middle of it goes on to its end. Its place in the worker is not
given to another request until then, so `THREADS` and the `muru_slots_busy`
[metric](metrics.md) count it. `muructl debug stacks` shows where such a
thread is.

A `MOUNT` and a `CLASS` column show when a request in the list is on a
named mount or has a client class other than `default`. The target has as
much of the query string as [the access log's
records](logging.md#the-query-string) keep.

`--detail` with `--list` also asks each worker what it knows of its
requests. A worker answers without the GIL, so one whose threads are stuck
in an extension answers too, and one that does not answer within a second
leaves its columns empty:

```console
$ muructl requests shop --list --detail --limit 4
AGE     PHASE     STAGE     KIND   WORKER   PID     THREAD   QUEUED   CPU     STATUS   HEAD   BYTES   PICKUP   GIL     PREPARE   LOOP    NATIVE   APPLICATION   BLOCKED   SYNC-THREADS   TIMEOUT     ROUTE   REQUEST                CLIENT      REQUEST-ID
1m02s   waiting   handler   wsgi   1        48190   3        0.2ms    12ms    -        -      -       0.1ms    0.3ms   0.1ms     -       48213    call          -         -              timed-out   /       GET /checkout          10.0.0.7    01M5R1GN3RD59QX94CBQH28ENT
31.0s   waiting   handler   asgi   0        48188   -        0.2ms    -       -        -      -       0.1ms    0.2ms   0.1ms     412ms   -        -             -         140213         -           /live   GET /live/summary      10.0.0.9    01M5R1GN3RD59QX94CBQH28ENV
4.1s    sending   handler   wsgi   1        48190   0        1.31s    2.64s   200      85ms   812kB   0.1ms    0.2ms   0.1ms     -       48209    iteration     output    -              -           /       GET /reports/annual    10.0.0.7    01M5R1GN3RD59QX94CBQH28ENW
1.2s    queued    -         -      -        -       -        -        -       -        -      -       -        -       -         -       -        -             -         -              -           /       GET /reports/monthly   10.0.0.12   01M5R1GN3RD59QX94CBQH28ENX
```

| Column | Meaning |
| --- | --- |
| `PICKUP`, `GIL`, `PREPARE`, `LOOP` | How long the request was at each [stage](#how-far-a-request-has-got) before `handler`. `-` until it is past the stage, and for one it does not go through |
| `NATIVE` | The native ID of the request's thread, as `top -H` and `py-spy` show it |
| `APPLICATION` | How far a WSGI application is: in the `call`, in the `iteration` of its response, or in its response's `close`. `-` while the thread waits for the GIL before the call, and for an ASGI application |
| `BLOCKED` | What the thread waits for in Muru: `input`, more of the request body from the client, or `output`, the client taking more of the response |
| `SYNC-THREADS` | The Python identifiers of the threads that run synchronous code for a request on the event loop |
| `TIMEOUT` | `timed-out` once the soft timeout has interrupted it, `exempt` when the timeouts do not apply to it, and `abandoned` when the worker has given it up and the client has its answer |

### How far a request has got

A request goes through these stages in its worker, which are the
[phases](metrics.md#where-a-requests-time-goes) that its record and the metrics
have times for:

| Stage | The request |
| --- | --- |
| `pickup` | waits for a thread of the worker to start it |
| `gil` | has a thread, which waits for the GIL |
| `prepare` | has its environ or scope built |
| `loop` | waits for the event loop to run it for the first time: an ASGI request, or one a WSGI view [handed](handoff.md) to ASGI |
| `handler` | is in the application |

The stage tells what a request without a response waits for. Several
requests at `gil` are behind one that does not let go of the GIL, and
several at `loop` are behind code that blocks the event loop. Later waits
for either happen within `handler`, which says that the application has
started and not that it is running at this moment.

The CPU time tells the two apart. For a request on an application thread,
the worker reads what that thread has used for it at half a second, at one
second, and every second from then. A `CPU` that grows by about a second
each second belongs to a request that computes, and one that stays the
same to a request that waits, for a database or a lock. The time is user
and system time of that thread alone: threads and processes the
application starts are not counted.

A worker says how far a request has got once it has had the request for a
fifth of a second without a response head, so a quick request shows a
stage only while its body is sent. It says so without the GIL, so a
request that holds the GIL shows its thread and its CPU time too.

A request's kind is what the edge can tell of it as of now: `wsgi` or
`asgi` by the side of the worker it was sent to, `wsgi streaming` or
`asgi streaming` once its response head asked for immediate flushing
(`text/event-stream`, or `X-Accel-Buffering: no`), which the timeouts
leave alone but which holds its thread or loop slot, `grpc`, `handoff`
once the worker handed it to its other interface, and `upstream` for a
request sent to a managed server. A request that became a WebSocket
leaves the list and is counted by `muructl websockets`; a static file
is answered by the edge at once and is never listed.

THREADS and LOOP here are what the edge charged each request to, from
what the worker declared when it connected. `debug status` shows what
the worker itself holds, so the two can differ for a worker serving
both WSGI and ASGI. What a worker does inside a request, such as a
thread waiting at `breakpoint()`, stays with `debug stacks` and
`debug status`. The command works against the daemon, a development run
and `muructl serve`, and `--json` gives the same figures.

### The process of a worker

`muructl release show` lists each worker of a release with its index, its
process ID and its state. The process ID of a request, in flight or
finished, is that of one of them, and it is what `top` and `py-spy` ask
for. The index alone does not say which process it was once a worker has
been replaced.

The operating system can use a process ID again after the process has
ended. For an earlier request, read it together with the time, the
release, the worker group and the index.

## Requests as they finish

`muructl requests --follow` prints each request as it finishes, until
interrupted: the time the request arrived,
the status, the method and target, the total time, the release, and the
worker that served it with [its process ID](#the-process-of-a-worker).

```console
$ muructl requests shop --follow
2026-12-19T09:53:45.118Z 200 GET /books?page=2 12.4ms shop@r7 worker=1 pid=48190
2026-12-19T09:53:45.301Z 404 GET /favicon.ico 0.3ms shop@r7
```

A WebSocket has two lines, as it has in [the access
log](logging.md#the-access-log): one when the application accepts it,
and one when it closes, which ends with who closed it and the close
code, as `websocket=client:1000`.

The requests shown do not depend on the access log. A request is
printed whether or not the access log is on, whatever its mode, format
and exclusions are.

The application is optional, and these options narrow what is printed:

| Option | Prints |
| --- | --- |
| `--release NAME` | Only the requests of this release |
| `--group NAME` | Only the requests of this worker group |
| `--virtual-host NAME` | Only the requests of this virtual host |
| `--one-in N` | One request of every N |
| `--max-per-second N` | About N requests a second at most, chosen evenly from each quarter of a second |
| `--query mask` or `--query drop` | Less of each query string than [the access log's setting](logging.md#the-query-string) keeps |
| `--any-of FILTERS` | Only the requests that match at least one of these [request filters](request-filters.md) |
| `--all-of FILTERS` | Only the requests that match every one of these request filters |
| `--none-of FILTERS` | Only the requests that match none of these request filters |
| `--mark FILTERS` | Every request, with the names of those of these request filters it matches |
| `--keep FILTERS` | With `--one-in` or `--max-per-second`, every request that matches at least one of these request filters, and a sample of the others |
| `--keep-per-second N` | About N of those that `--keep` matches a second at most |
| `--for DURATION` | What finishes in this long, such as `15s` or `10m`; then the command ends |
| `--count N` | N requests; then the command ends |

With both `--for` and `--count`, the command ends at whichever comes
first. It ends with status 0 either way.

A query string is printed as the access log's setting keeps it, so
`--query` can hide more and never show more.

With `--json` each request is one JSON object on a line, with the fields
of the [access log's JSON line](logging.md#the-json-line) under the same
names, `started_unix_ms` in place of `time`:

```console
$ muructl requests shop --follow --json --max-per-second 20 | jq -r 'select(.total_ms > 500) | .target'
```

The command never slows the server down. When it cannot keep up with
the requests, some are passed over, and a line on standard error says
how many:

```text
muructl: 1204 requests were passed over: the stream fell behind
```

With `--one-in` or `--max-per-second`, and without `--json`, a line on
standard error says how many requests there were for those shown, as
`muructl: 5 of 212 requests shown`.

The command works against the daemon, a development run and `muructl
serve`. A request whose client left before its response is printed as it
leaves, with the status 499, though its worker may go on with it for a
while. A request still in flight is not printed until it finishes;
[`muructl requests`](#requests-in-flight) without `--follow` shows those.

### Choosing requests with filters

`--any-of`, `--all-of` and `--none-of` each take a list of request
filters, separated by commas. A request is printed when it passes every
list given and the other options.

```console
$ muructl requests --follow --any-of errors,slow:200ms --none-of path:/healthz
$ muructl requests shop --follow --all-of errors,path:/api --for 10m
```

[Request filters](request-filters.md) has what an entry can be: `errors`,
`http-errors`, `http-errors:STATUS`, `websocket-errors`, `slow`,
`slow:DURATION`, `path:PATTERN` and the name of a [filter you
define](request-filters.md#defining-a-filter), which `muructl filters`
lists. With an application named, a path is the one the
application sees. With none named, it is the path the client asked for.

The lists are applied on the server, before `--one-in` and
`--max-per-second`. A sample of a busy server's errors is a sample of the
errors alone, and every error is printed while there are fewer than the
rate asked for. Each list takes 16 entries at most.

`--mark` takes a list too, and leaves out no request. Each line ends with
the entries the request matches, so it shows what a filter misses beside
what it catches:

```console
$ muructl requests shop --follow --mark errors,slow:200ms
2026-12-19T09:53:45.118Z 200 GET /books?page=2 12.4ms shop@r7 worker=1 pid=48190
2026-12-19T09:53:45.301Z 200 GET /reports 412.0ms shop@r7 worker=0 pid=48188 marked=slow:200ms
2026-12-19T09:53:45.977Z 500 GET /reports 230.6ms shop@r7 worker=0 pid=48188 marked=errors,slow:200ms
```

When sampling leaves requests out, the line on standard error that says
how many there were also says how many of them each entry matched.

### Keeping some requests out of the sampling

`--keep` takes a list of the requests that `--one-in` and
`--max-per-second` do not hold for, so that the few that matter are
printed beside a sample of the rest:

```console
$ muructl requests --follow --max-per-second 50 --keep http-errors:5xx,slow
2026-12-19T09:53:45.118Z 200 GET /books?page=2 12.4ms shop@r7 worker=1 pid=48190
2026-12-19T09:53:45.977Z 500 GET /reports 230.6ms shop@r7 worker=0 pid=48188 kept
muructl: 14 of 1250 requests shown, 1 of the 1 that match --keep
```

It chooses nothing by itself: a request has to pass the other options
first. `--keep-per-second` bounds these requests, and
`--max-per-second` then bounds the others alone. With neither `--one-in`
nor `--max-per-second` every request is printed, and `--keep` only marks
those it matches with `kept`.

### Names that are not defined

A name that is not defined matches no request, and a warning on standard
error says so. When a reload, an apply or a deploy defines it, the
stream uses the definition from then on. With `--strict` the command
does not start instead.

### The stream in the admin API

The command reads `WatchRequests`, a streaming call of the admin API,
which a program can call directly with the definitions `muructl proto
export` writes. Its request, `WatchRequestsRequest`, has `app`,
`release`, `group`, `virtual_host`, `one_in`, `max_per_second`,
`query`, `any_of`, `all_of`, `none_of`, `mark`, `keep`,
`keep_per_second` and `strict`, as the options above, and `in_flight_limit` and `in_flight_min_age_ms`, which ask for the
[requests in flight](#the-requests-in-flight-in-the-stream) too. It answers with a `RequestBatch` about
every quarter of a second, including one with no requests when none
finished, so a reader can tell a quiet server from a stream that
stopped. A batch is sent sooner when it reaches about 2 MiB of finished
requests, which keeps it under the 4 MiB that a gRPC client accepts by
default; with `max_per_second` it holds a smaller sample instead. With
`keep` as well, the others are left out before the requests kept, and
when nothing limits those it is sent sooner. A batch has:

| Field | Meaning |
| --- | --- |
| `requests` | The requests that finished in the interval and were kept, each a `FinishedRequest`, in the order they finished |
| `finished` | How many requests of the application, release, worker group and virtual host asked for finished in the interval, before the three lists |
| `matched` | How many of those passed the lists, before `one_in` and `max_per_second` |
| `marked` | For each entry of `mark`, its `entry` and how many of the matched `requests` it matches |
| `keep_matched` | How many of the `matched` requests an entry of `keep` matches, before any sampling or limit. Not set in a stream without `keep` |
| `missed` | How many records were passed over, before the filters, because the reader fell behind |
| `from_unix_ms`, `until_unix_ms` | The interval the batch covers |
| `one_in`, `max_per_second`, `keep_per_second` | The sampling in force |
| `unresolved` | The entries that name a filter which is not defined now, each with its `entry`, its `list`, the `release` it is looked up for when the stream names an application, and the warning as `message` |

To estimate totals from a sampled stream, multiply what is counted from
a batch's `requests` by `matched` divided by the number of requests in
the batch.

With `keep`, each request sent says in `kept` whether it is one that
`keep` matches, and the two parts are scaled apart:

| Part | Multiply by |
| --- | --- |
| Requests with `kept` set | `keep_matched` divided by how many of them the batch has |
| The others | `matched` less `keep_matched`, divided by how many of them the batch has |

A batch can have none of a part though some matched, as with a large
`one_in`. Add up the counts and the requests of several batches then, and
divide the sums.

Under the daemon the stream continues when the edge is replaced or
restarted, with a gap of up to about a second in which no batch is
sent. It ends when the daemon itself is replaced by `muructl daemon
upgrade`, and the reader calls again.

### The requests in flight in the stream

With `in_flight_limit` set in the call, each batch also says what changed
in the requests in flight since the batch before, so that a program can
keep a table of them and show a request while it runs or waits:

| Field | Meaning |
| --- | --- |
| `in_flight` | The requests that are new to the reader and those that changed, each whole as an `InFlightRequest`, the message `muructl requests --list` reads. A request changes when a worker takes it, when the thread it is on becomes known or is another one, when its stage changes, when there is a new reading of its CPU time, when it is handed to the event loop or back, and when its response head arrives. `age_ms` and `bytes` are as they were when the batch was made, and a request in which only they grew is not sent again |
| `in_flight_left` | Those to take out of the table, each with its `request_id`, and `finished`, which is false for one that is in flight still and no longer passes the filters |
| `in_flight_waiting` | How many more there are to tell of, when a batch has no room for them. The next batches have them |
| `in_flight_min_age_ms` | The age from which a request is told of, as it is in force |
| `in_flight_reset` | Empty the table first: the batch is the first of the stream, or the first from an edge that took the place of another |

For each batch, empty the table if `in_flight_reset` is set, take out
`in_flight_left`, then put in `in_flight` by `request_id`.

- `in_flight_limit` is the most entries one batch has in `in_flight`, up to
  1000. A batch also stops at about 1 MiB of them, for requests with long
  URLs.
- `in_flight_min_age_ms` is a second when it is not set, and at least 250.
- `app`, `release`, `group`, `virtual_host`, `any_of`, `all_of` and
  `none_of` choose these requests too, and `mark` marks them. `slow` and
  `slower_than` are compared with the age so far. A filter that asks for a
  status, a reason or how a WebSocket closed matches no request in flight,
  so `errors` in `none_of` leaves none of them out.
- `one_in`, `max_per_second` and `keep` do not apply to them.
- `target` has as much of the query string as the request's record will
  have.

A request in flight has its `host`, `virtual_host` and `client_class`, and
`app_path`, the path the application sees when that is not the one the
client asked for. These fields say where it is:

| Field | Meaning |
| --- | --- |
| `phase` | `queued`, `waiting for head` or `sending body` |
| `queue_ms` | How long it waited for a worker, as `queue_ms` of its record will have it. Not set while it is queued |
| `dispatched_unix_ms` | When a worker took it. Not set while it is queued |
| `worker`, `worker_pid` | The worker that has it, by its index within its group, and [its process ID](#the-process-of-a-worker). `worker` is -1 and `worker_pid` is not set while it is queued |
| `thread` | The application thread it is on, by the number `thread` of its record has. Not set, which is not the same as thread 0, while the request is queued, while it is on an event loop, and until its worker has said |
| `stage` | [How far it has got in its worker](#how-far-a-request-has-got): `pickup`, `gil`, `prepare`, `loop` or `handler`. Empty until its worker has said |
| `pickup_ms`, `gil_ms`, `prepare_ms`, `loop_ms` | How long it was at each stage before `handler`, as the fields of the same names of its record will have it. Not set until it is past the stage, and for one it does not go through |
| `cpu_ms` | The CPU time its application thread had used for it at `progress_at_ms`. Not set for a request that has been on no application thread, until its worker has said, and where the [CPU time of requests](metrics.md#the-cpu-time-of-requests) is not measured |
| `progress_at_ms` | When its worker last said how far it had got, in milliseconds from when the worker received it. Not set until it has |
| `status`, `app_ms` | The response's status, and how long after `dispatched_unix_ms` its head arrived. Not set before that |
| `bytes`, `sent_by_edge` | How much of the body has been sent, and whether the edge sends it from a file |
| `mount`, `route_path` | The mount, and the path of the route that took the request, empty for one served without a route |

A worker says how far a request has got, and which thread it is on, once
it has had the request for 200 to 225 ms, also when the request holds the
GIL or waits for it, and with the response head for one that is quicker. A
reader has it with the batch after that, so about half a second after the
worker received the request at the latest. The worker says it again as the
stage or the thread changes, until the response head, and for a request on
an application thread at 500 ms, at 1 s and every second from then until
the request leaves the thread. The difference between two readings of
`cpu_ms`, divided by that of `progress_at_ms`, is the share of a CPU the
request used between them.

A request that the application hands to the event loop has no `thread` from
then on, while its record keeps the thread it began on. Its `cpu_ms` stays
what it used on that thread.

## Stacks

The Python stack of every thread in every worker, with the request a
thread is serving, taken from the runtime's own bookkeeping: its id,
method, path and how long it has run. Threads that show the same stack
across workers are shown once with the workers they came from, so
sixteen workers waiting on the same lock read as one stack.

```
muru-app-0 in worker 1:
  serving GET /reports/monthly for 42.3 s (request 01M5R1GN3RD59QX94CBQH28ENT)
  File "/srv/shop/shop/reports.py", line 88, in monthly
    rows = cursor.fetchall()
```

On Linux with Python 3.15 or later the host reads the stacks from
outside the worker (PEP 768), so a worker stuck in C code with the
interpreter held, or stopped altogether, shows them at once. Elsewhere,
on older interpreters and on macOS, where reading another process needs
root, the worker is asked. A worker asked that cannot answer in five
seconds, because something holds the interpreter, is reported as such,
and the host sends it SIGQUIT so that `faulthandler`, which needs no
interpreter, writes every thread's stack to the release's log instead;
`muructl logs APP` shows it. On Linux with Python 3.14 such a worker is
also read from outside, which there gives only each thread's innermost
frames, up to the first call from C code; the log has the whole stacks.

## Tasks

For ASGI workers, the tasks on the event loop, the coroutine each runs,
what it awaits and where it is, and the loop's lag: how long a callback
scheduled from another thread waited to run.

## Inspect

Each worker's interpreter and executable, working directory, `sys.path`,
the modules loaded with versions where they declare one, threads, open
descriptors and environment.

The environment lists every variable's name, and gives values only for
these:

- the variables Muru sets, whose names start with `MURU_`;

- the interpreter's: `PATH`, `VIRTUAL_ENV`, `LANG`, `TZ`, and names
  starting with `PYTHON` or `LC_`;

- the release's own, from `[tool.muru.env]` and `muructl deploy --env`,
  except a value that comes from a secret store. A secret delivered as
  a file shows its `NAME_FILE` path;

- under the daemon, what it passes on: `HOME`, `USER`, `LOGNAME` (the
  release's own user's, when it runs as another user), `TMPDIR` and the
  variables `[daemon] pass_env` names;

- under `muructl run` and `muructl serve` with
  [`clean_env`](environment.md#variables-from-outside-the-project),
  the same: `HOME`, `USER`, `LOGNAME`, `TMPDIR` and the variables their
  own `pass_env` names.

Every other variable is named without its value. Under a `muructl run`
or a `muructl serve` without `clean_env`, which keeps the environment
it was started with, that is most of them:

```
  environment (64 values left out; --env shows them):
    DATABASE_URL=postgres://shop:***@db/shop
    HOME
    MURU_APP=shop
    PATH=/usr/bin:/bin
    SENTRY_ENVIRONMENT
```

With `clean_env` the worker has the variables listed above, each shown
with its value, and at most a few the operating system adds itself:

```
  environment (1 values left out; --env shows them):
    DATABASE_URL=postgres://shop:***@db/shop
    HOME=/Users/me
    MURU_DEVELOPMENT=1
    PATH=/usr/bin:/bin
    SENTRY_ENVIRONMENT=staging
    __CF_USER_TEXT_ENCODING
```

`muructl debug inspect --env` shows every variable's value. In `--json`,
a value left out is `null`.

Either way, the value of a key that looks like a secret (`SECRET`,
`TOKEN`, `PASSWORD`, `KEY`, `CREDENTIAL` or `AUTH` in its name, or a
name ending in `_DSN`) is replaced by `***`, and a password in a URL
under any other key is: `DATABASE_URL` holding
`postgres://shop:hunter2@db/shop` is shown as
`postgres://shop:***@db/shop`.

## Profile

`muructl debug profile` samples the stack of every thread running Python
code, every 10 ms for 10 s unless `--interval` and `--for` say otherwise,
in each worker of the release at once, and merges the samples into
collapsed stacks, the format flame graph tools read:

```
muructl debug profile shop --for 30s --output shop.folded
flamegraph.pl shop.folded > shop.svg
```

Each line is a stack, root first and under the thread's name, then how
many samples found it. A function is named with the file and the line it
starts on, so its samples are counted together whichever of its lines
was running. The functions that took most samples are printed
on standard error with their share. Threads waiting outside Python, such
as idle threads of the pool, are not sampled, so the profile is of the
work being done.

A profile at the default interval makes no measurable difference to a
busy worker's throughput or latency, so it is safe on a release serving
traffic. On Linux with Python 3.15 or later the samples are read from
outside the worker, which is not interrupted at all. Elsewhere, and
with `--path` or `--requests`, a thread of the worker takes them: with
the GIL it waits its turn for the interpreter like any other thread,
and on a free-threaded build it pauses the other threads for the moment
each sample takes. Sampling much more often costs more in proportion;
at a 1 ms interval, expect a busy worker to lose a few percent.

Read from outside, a profile of every worker of the release takes in a
worker that starts while it runs, in the place of one that crashed or
was recycled, or added by scaling, from when that worker is ready. The
host pauses the sampling for each worker it starts, for as long as
starting it takes, and the summary on standard error says how often and
for how long:

```
the profile was paused 2 times for 0.1 s in all while workers were started
```

A profile paused more than 10 times, or for more than a quarter of its
period in all, stops there and gives the samples it has, and the
summary says so:

```
the profile is incomplete, interrupted by worker replacements: it sampled for 21.4 s
```

On a busy worker, `--path` samples only the threads serving requests
whose path starts with a prefix, and `--requests` ends the profile once
that many of them have finished, within `--for`:

```console
muructl debug profile shop --path /reports --requests 20 --for 5m --output reports.folded
```

A request shorter than the interval may finish unseen and is not
counted. Requests on an ASGI worker's event loop have no thread of their
own and are not sampled this way.

`--format pstats --output FILE` writes the samples as Python's pstats
instead, for `python -m pstats`, snakeviz and other tools that read
it. The figures come from the samples: a function's calls are the
samples it appeared in, its own time the samples it was running in, and
its cumulative time the samples it was on the stack for, each sample
worth one interval.

## Trace

`muructl debug trace` counts every call of every Python function and the
time spent in each, with sys.monitoring, for `--for` (10 s), and prints
the functions that took longest with their call counts. It needs Python
3.12 or later. Exact counts cost the worker more than sampling, so a
worker serving requests on more than half its threads, or holding more
than half its event loop's concurrency, is refused unless `--force` is
given. The worker keeps serving while the trace runs, so
the trace counts the requests it takes meanwhile, each slowed by the
tracing.

## Memory

`muructl debug memory` shows each worker's resident, proportional and
unique size, the garbage collector's counts, the collections it has run
and the object types it holds most of. With `--trace`, tracemalloc runs
for `--for` (30 s) and
the sites that allocated most in that time are shown, by bytes and
objects added:

```
muructl debug memory shop --trace --for 1m --top 30
```

To compare two moments of your choosing, such as before and after a
batch job, `--snapshot` keeps a tracemalloc snapshot in each worker,
starting tracemalloc if it is off, and `--diff` later shows the sites
that allocated most since then. The snapshot is kept for further
`--diff`s until `--drop`, which also stops tracemalloc if `--snapshot`
started it:

```
muructl debug memory shop --snapshot
muructl debug memory shop --diff
muructl debug memory shop --drop
```

The collections are timed in every worker from the moment it starts, by
generation (`0`, `1` and `2`, or `full` on a free-threaded interpreter,
whose collector takes the whole heap each time): how many ran, how long
they took in all and at the 95th percentile, how many objects they freed,
and how many of them ran while the worker had requests in flight, with
how many requests were waiting through them:

```
worker 0 (pid 4133)
  rss 61.2MB  pss 38.9MB  uss 30.1MB
  gc counts [412,3,0]
  gc generation 0: 1840 collections, 92.3 ms in all, p95 under 0.1 ms, 12 objects freed, 1611 while 2904 requests were in flight
  gc generation 2: 3 collections, 48.0 ms in all, p95 under 50 ms, 219 objects freed, 2 while 5 requests were in flight
  objects:
```

A collection pauses the whole worker, so pauses that landed on requests
in flight are tail latency no single endpoint explains. The same figures
are in the [metrics](metrics.md) as `muru_gc_pause_seconds`, and the
[scaling](scaling.md) diagnosis names collection when it takes a tenth of
the workers' time or more. Young collections that each free many objects
are clearing short-lived reference cycles, such as two objects that
refer to each other made for every request; the diagnosis says so, and
breaking the cycle, or making the reference back a `weakref`, takes that
collection away. Collections that free few objects are going over
long-lived ones. The host already calls `gc.freeze()` before every fork,
so a worker's collections scan only what the worker itself created; an
application whose collections still cost it can create fewer long-lived
cyclic objects after the fork, or call `gc.freeze()` itself once its
caches are warm.

## Imports

`muructl debug imports` prints the import report of the release's load,
when the release has `import_report` on: what each import cost, which
entry point paid for it, and what to defer or load before the fork,
written as the configuration to add; then each module the workers have
loaded for the first time since the fork, by how many of them. The
[guide to deferring imports](lazy-imports.md#finding-what-to-defer-the-import-report)
sets it out.

## Running code

`muructl debug exec` runs a snippet in the workers and prints what it
printed and the value of its last expression, or the traceback when it
raised:

```
muructl debug exec shop --worker 0 -- 'import myapp.cache; len(myapp.cache.entries)'
```

It is off unless the daemon's configuration file allows it, and on
under `muructl run`, where the person at the terminal started the
workers:

```toml
[daemon]
debug_exec = true
```

Every use is the event `debug.exec` with the code that ran, as profiles,
traces and memory traces are `debug.profile`, `debug.trace` and
`debug.memory`.

## Attaching a debugger

`breakpoint()` in application code makes the worker wait there for a
debugger, for 60 seconds or the `timeout` it is given, and raises the
event `debug.breakpoint` with the worker, file and line. A WSGI request
waiting there is exempt from the soft and hard timeouts, and the clock
of its request deadline is stopped while it waits and while a session
holds it, so the client is answered when the debugger lets the request
go, however long the session took; what was left of the deadline when
it stopped is what is left when it carries on. A breakpoint in code
that streams the response, after the first of it has gone, stops the
response idle timeout the same way. In an ASGI application,
`breakpoint()` holds the worker's event loop, as pdb does, and the
timeouts and the request deadline still apply, which the
`debug.breakpoint` line says; a longer `request_deadline` in
`[tool.muru]` gives such a session more time. When nobody attaches the
request carries on, with the event `debug.breakpoint_expired`.

```python
def checkout(request):
    order = build_order(request)
    breakpoint(timeout=300)
    return charge(order)
```

`muructl debug attach` opens a pdb session at the waiting breakpoint,
taking the worker that waits unless `--worker` names one. The event's
line names the command to run, with the application as the daemon or
the run calls it, and under `muructl run` it works as it is, with no
`debug_exec` to set:

```
$ muructl debug attach shop
muru: attached to worker 1 at /srv/shop/views.py:42; the end of input lets the code go on
> /srv/shop/views.py(42)checkout()
-> breakpoint(timeout=300)
(Pdb) p order.total
Decimal('120.00')
(Pdb) continue
muru: the session in worker 1 has ended
```

The session stops on the `breakpoint()` line itself, the line the
attach line names, as pdb does on Python 3.13 and later; on 3.11 and
3.12 it stops at the line after it. Each line typed is a pdb command.
`continue` lets the request go on and ends the session; so does the end
of input, as does an hour in all or ten minutes without a line. In a
worker with no breakpoint waiting, the session has a thread of its own,
from which the worker's modules and state can be examined.

While a session is open its worker takes no new requests, and nothing
replaces it: recycling, the hard timeout, the memory limits and scaling
in all wait until the session ends, when the worker serves again.
`muructl debug status` shows it as `debugging` meanwhile.

### From an IDE

`--dap` carries the Debug Adapter Protocol instead of a pdb session, so
an IDE such as VS Code debugs the worker through muructl. The release's
environment needs debugpy installed. muructl listens for the IDE on
`127.0.0.1:5678`, or the address `--listen` gives, and attaches once it
connects:

```
$ muructl debug attach shop --dap
muru: waiting for an IDE to attach to 127.0.0.1:5678 with the Debug Adapter Protocol
muru: attached to worker 1 at /srv/shop/views.py:42; the IDE disconnecting lets the code go on
```

In VS Code that is an `attach` configuration naming the address:

```json
{
  "name": "Muru worker",
  "type": "debugpy",
  "request": "attach",
  "connect": { "host": "127.0.0.1", "port": 5678 },
  "pathMappings": [{ "localRoot": "${workspaceFolder}", "remoteRoot": "/srv/shop" }]
}
```

A request waiting at `breakpoint()` stops at the line after it once the
IDE has attached, unlike pdb, and the IDE can step through it from
there; with none waiting, the IDE sees the worker's threads and can
pause them. As with
pdb, the worker takes no new requests meanwhile. Disconnecting ends the
session and lets the code go on.

A debugger runs code in the worker, so attaching needs `debug_exec =
true` as running a snippet does. Each session is the event
`debug.attached`, and `debug.detached` when it ends. Outside Muru,
`breakpoint()` is the ordinary pdb, so the call is safe to leave in
while developing; setting `PYTHONBREAKPOINT` keeps whatever it names.

## Automatic captures

Some events say what the worker was doing, captured before the worker
lost the evidence:

- `request.soft_timeout`: a request past the [soft timeout](timeouts.md),
  with where its thread was, taken before the timeout interrupted it.
- `request.past_deadline`: a request still running after its
  [deadline](timeouts.md#past-the-deadline), when the edge answered it
  504 unless its response had begun,
  with where its thread was then; `debug stacks` shows where it is now.
- `worker.timeout_killed`: a worker replaced for the hard timeout, after
  `worker.loop_stalled` or `worker.gil_stalled`, or because its reports
  stopped, with where its oldest request was. Its threads' stacks go to
  the log, through faulthandler when the worker cannot answer.
- `worker.restarted` with `--force`: a worker [killed on
  request](recycling.md#restarting-a-worker-by-hand), its stacks taken
  the same way first.
- `worker.recycled` for memory: a worker replaced over a [memory
  limit](memory.md), with the object types it held most of.

In a development run, the first four also go to the records of the
requests they name, with the whole stack of each request's thread, so
the [toolbar's Errors panel](toolbar.md#evidence-of-a-timeout-or-a-killed-worker)
shows them with the request.

## Logger levels

`muructl logging level` sets a logger's level in every worker of a
release, for a period or until reset, without a restart:

```
muructl logging level shop shop.payments=DEBUG --for 10m
muructl logging level shop =DEBUG --for 1m        # the root logger
muructl logging level shop --reset
```

Each worker reports the level it set and the one it replaced. Levels
changed this way revert when the period ends, on `--reset`, and when the
worker is replaced, since a new worker starts from the release's
[logging defaults](logging.md).

With no level and no `--reset`, the command changes nothing and lists
what each worker has changed, with the level it replaced and when it
reverts:

```console
$ muructl logging level shop
worker 0 (pid 4242): shop.payments DEBUG (was INFO), until 2026-11-02T05:52:22Z
worker 0 (pid 4242): root DEBUG (was WARNING), until reset
worker 1 (pid 4243): no levels changed
```

## Logging setup

`muructl debug logging APP[@RELEASE]` shows the logging and warnings
setup each worker has in force, after the application and its
libraries have configured what they will. It changes nothing.

```console
$ muructl debug logging shop
worker 0 (pid 4242), the same in worker 1 (pid 4243):
  logging.disable off, warnings captured no
  last resort: StreamHandler, level NOTSET, to stderr, format "%(levelname)s %(name)s: %(message)s"
  loggers:
    root: level INFO (Muru's defaults), effective INFO
    shop.payments: level DEBUG (muructl logging level), effective DEBUG
    shop.audit: level INFO (set by the application or a library), effective INFO, does not propagate
      handler FileHandler, level NOTSET, to /srv/shop/audit.log, format "%(asctime)s %(message)s"
    urllib3: level WARNING (Muru's defaults), effective WARNING
    and 41 loggers with nothing of their own (--all lists them)
  warnings filters, the first matching wins:
    ignore::DeprecationWarning::0
    default::DeprecationWarning:__main__:0
```

Each logger has the level set on it and its effective level, whether it
passes records up to its parent, whether it is disabled, and its
handlers. A handler is shown with its class, level, where it writes (a
standard stream, a file, a socket address, syslog or a mail server),
its format and its filters, and nothing else from its settings, so a
mail handler's credentials are never shown; a URL's user information
is masked. Where a level came from is said as far as can be known:

| Shown | Meaning |
| --- | --- |
| Muru's defaults | the level the release's [logging settings](logging.md#python-logging) set, still as set |
| `muructl logging level` | a temporary change from `muructl logging level`, still as set |
| changed since Muru set it | one of those, changed since by the application or a library |
| Python's default | the root logger at WARNING, as Python starts it |
| set by the application or a library | a level Muru did not set |

Only the root and the loggers with a level, a handler or a flag of their
own are listed; `--all` lists every logger. When the workers' setups
match, one is shown and the others are named as the same; when they
differ, each setup is shown with the workers that have it. `--worker N`
asks one worker and `--json` gives everything, per worker. The command
works against a development run and `muructl serve` as against the
daemon, and `muructl debug bundle` keeps each running release's in
`config/logging-setup.json`.

## How it reaches the worker

Every worker has a control connection to its host, created at fork, and
the host has one to the daemon. A request travels daemon to host to
worker, where a thread of the runtime library takes it, attaches to the
interpreter only to answer, and sends the answer back the same way. A
`profile`, a `trace` or a `memory --trace` runs its period, and an
`exec` its code, on a thread of its own, so the worker goes on answering
`status` and `stacks`, and giving up requests stuck past the hard
timeout, while one runs. A worker runs one of them at a time, and
refuses a second with a message saying that another is running. A
profile read from outside the worker takes no thread of the worker and
is not counted. The daemon never reaches into a worker process directly, which is what lets
the same commands work on a release running as another user, and on
an application in a container under `muructl serve`.

A reply is held to 256 MiB. Past that, the command says the reply was
too large and to ask one worker with `--worker`, or a shorter `--for`
for `profile`, or a smaller `--top` for `trace` and `memory`.

## A report for a bug report

`muructl debug report` prints a short summary of an installation, to
attach to a bug report on Muru. It is safe to post in public, and small
enough to paste into the report's form:

```
muructl debug report
muructl debug report --format markdown
muructl debug report --json
```

`--format markdown` is the form to paste into an issue: it shows there
as tables, where plain text pasted without a code fence is reformatted.
Every value that came from the system is in a code span or a fenced
block, so nothing in it is read as markup, and a name such as `@alice`
or `#123` in it notifies no one and links to nothing. `--json` gives the
same as [JSON](../reference/json-output.md).

```
Muru 1.0.0 on linux x86_64 (kernel 6.8.0)
Runs as a user daemon, running, not in a container

RELEASES
  RELEASE STATE   SERVING INTERFACE FRAMEWORK   PYTHON         WORKERS
  app1@r3 ready   yes     wsgi      flask 3.0.3 3.13.1 regular 2 ready
  app1@r2 stopped no      auto      -           3.13.1 regular -

SETTINGS OF THE SERVING RELEASES
  app1@r3
    entrypoint = <module1>:application  ([tool.muru])
    python = ~/<path1>                  (deploy flags)
    processes = 2                       (deploy flags)
    at their defaults:
      build.when = auto, bytecode = source (precompiled), interface = auto,
      preload = auto, threads = 1, sync_threads = 8, loop = asyncio,
      concurrency = 1000

DAEMON SETTINGS
  limits.max_body_size = 2MB
  listener[0].address = <address1>:443

EVENTS IN THE LAST 24 HOURS
      3  info     release.ready
      1  warning  worker.timeout_killed

MOST RECENT WARNINGS AND ERRORS
  2026-11-02T05:42:22Z warning worker.timeout_killed app1@r3: worker 1 (pid 41214): a request has run for 61.0 s, past the hard timeout of 60 s

Placeholders stand for 1 application name, 1 path, 1 address, 1 module. Read the report before posting it.
```

The report holds:

- Muru's version, the operating system, its kernel and the architecture.

- How Muru runs: `muructl run`, a user daemon, a system daemon or
  `muructl serve`, whether it is running, and whether it is in a
  container.

- Every release: its state, whether it serves, its interface, the
  frameworks one of its workers has loaded, the Python version and
  build (regular or free-threaded) and its workers' states. The
  frameworks are the known ones among the worker's loaded modules, so
  no module of the application's own is named.

- The effective settings of the serving releases, each with where it
  came from, as [`muructl deployment show
  --effective`](daemon.md#what-an-apply-does) reports them. For a
  development run and `muructl serve` these are the settings
  `--print-config` prints. A setting left at its default is listed with
  the others at their defaults.

- What the daemon's configuration file sets. The tables that configure
  the daemon itself (`daemon`, `tools`, `listener`, `limits`, `proxy`,
  `compression`, `logs`, `shutdown`, `metrics` and `dashboard`) are
  listed setting by setting, and any other table, such as the virtual
  hosts, routes and event sinks, only by how many entries it has.

- How many events of each type and level the last 24 hours hold, and
  the ten most recent warnings and errors.

It holds no application logs, access log lines, request data or client
addresses, no environment variables, and no secret values. What
identifies the system is replaced by a placeholder, the same one
wherever the same value appears:

| What | Reads as |
| --- | --- |
| An application's name | `app1`, `app2`, so `shop@r3` reads as `app1@r3` |
| A virtual host's name, and the host of a URL | `host1`, `host2` |
| The machine's own name | `node` |
| A user's or a group's name | `user1`, `user2` |
| Muru's own directories and the daemon's configuration file | `<state-dir>`, `<run-dir>`, `<log-dir>`, `<cache-dir>` and `<daemon-config>`, with what follows kept |
| The home directory, and a path under it | `~`, and `~/<path1>` |
| Any other path, except the system's own such as `/usr/bin/python3` | `<path1>`, `<path2>` |
| A network address, except loopback and the unspecified address | `<address1>`, `<address2>` |
| The module of an entry point or of hooks, wherever it is named | `<module1>`, so `shop.wsgi:application` reads as `<module1>:application` |
| A package such a module is in | `<package1>`, `<package2>` |
| The value of a setting whose name marks it as a secret | `<redacted>` |
| The value of a setting that is free text, such as a list of host names | `<set>` |

An event's sentence is given with the same replacements. The sentence
of an event that quotes a request, a command or the application's code
(the `request.`, `command.` and `debug.exec` events and the breakpoint
ones) is left out. A sentence can still quote an error the application
raised, such as the exception that stopped a release from loading, so
read the report before posting it. Nothing in it is hidden or encoded,
and the last line says how many values of each kind were replaced.

The command works with no daemon running: it reads the stopped daemon's
state store and configuration file, and changes neither. It takes the
daemon's location options for that (`--state-dir`, `--config`,
`--run-dir` and `--system`). A running daemon says where its files are,
so no option is needed then. A part that cannot be collected is listed
under `NOT COLLECTED` with the reason, in place of its figures, and the
command still succeeds.

## A bundle of a system for triage

`muructl debug bundle` writes one archive of a whole system for a time
window, to triage a problem with afterwards, somewhere else. It is for
the people who own the system: it holds real log lines, client addresses
and configuration, and is not for posting. For a public bug report, use
[the report](#a-report-for-a-bug-report).

```
muructl debug bundle
muructl debug bundle --since 30m --output /mnt/scratch/shop.tar.gz
muructl debug bundle shop@r3 --since 2d
muructl debug bundle shop --scrub
muructl debug bundle shop --memory --profile 30s
muructl debug bundle --dry-run
ssh web1 muructl debug bundle --output - > web1.tar.gz
kubectl exec deploy/shop -- muructl debug bundle --output - > shop.tar.gz
```

The archive is a `.tar.gz` that any tool opens. `--since` says how far
back it reaches, an hour when left out. A target limits it to one
application, or to one release as `app@release`; the whole node is the
default.

`--output` names the file, and `-` writes the archive to standard
output, to send through `ssh` or `kubectl exec`. With no `--output` the
file is `muru-bundle-` and the time in UTC, in the current directory.
The file is created readable and writable by its owner alone, and a
file that already exists is refused. Before writing, the command checks
that the file system has room, and refuses with how much the bundle
needs when it has not:

```
$ muructl debug bundle
error: the bundle needs about 1.2GB, and /var/lib/muru has 310.0MB free: write it elsewhere with --output, or to standard output with --output -
```

`--dry-run` prints what the bundle would hold and about how large it
would be, writes nothing, and asks nothing of the workers:

```
$ muructl debug bundle --dry-run
A bundle of the whole node, reaching back 1h to 2026-11-02T04:42:22Z, would hold:
  installation.json             asked for when the bundle is made
  events.jsonl                  48.2KB
  config/releases/shop@r3.json  6.1KB
  config/effective.toml         1.9KB
  logs/access.log               212.4MB, the lines of the window
  logs/apps/shop/r3.log         18.0MB, the lines of the window
  logs/edge.log                 3.1KB, the lines of the window
About 57.7MB once compressed, from 230.5MB on disk and what is asked for when it is made.
/home/ops has 41.0GB free.
```

When it finishes, the command says where the archive is, how many parts
it holds, each part it could not collect, and that it holds production
data:

```
$ muructl debug bundle
muru: wrote the bundle to muru-bundle-20261102-054222.tar.gz (3.4MB): 31 parts, 1 not collected
  live/shop@r3/stacks-2.json: no answer within 5 seconds
muru: it holds production data (logs, client addresses and configuration) and only its owner can read it: handle it as such
```

### What it holds

Everything is under one directory named as the file is.

| Path | Holds |
| --- | --- |
| `manifest.json` | What the bundle is of, its window, and every part: whether it was collected, its size, and why not when it was not |
| `installation.json` | Muru's version, the platform, how Muru runs and where its directories are, and every release with its state, interface, Python version and workers' states |
| `events.jsonl` | Every event of the window, in full, a JSON object a line |
| `config/releases/APP@RELEASE.json` | For every release, serving or not: what it is, its effective settings with where each came from, as `muructl deployment show --effective` lists them, and its whole specification |
| `config/effective.toml` | The configuration in force as `muructl deployment show --effective` writes it: applications, releases, virtual hosts and routes as the active overlays leave them |
| `config/in-force.json` | What is in force outside the configuration: each rollout and where it stands, the sizes releases are pinned at, the applications and virtual hosts in maintenance mode, and each overlay's state |
| `config/daemon.toml` | The daemon's own configuration file |
| `config/logging-setup.json` | The logging and warnings setup each running release's workers have in force, by `APP@RELEASE`, as [`muructl debug logging`](#logging-setup) gives it with `--json` |
| `config/logger-levels.json` | The logger levels `muructl logging level` has changed in each running release's workers, by `APP@RELEASE`, as the command lists them with `--json` |
| `config/routing-snapshot.json` | The version of the routing snapshot in force, which an access log record's `snapshot` names |
| `config/changes.jsonl` | The events of the window that changed the configuration: an apply or a reload, traffic moved, a deploy, a rollout's step, an overlay starting or ending |
| `logs/` | The logs of the window, by their names in the log directory: `access.log`, `edge.log`, `daemon.log`, a file virtual hosts name for their records, and each release's output as `apps/APP/RELEASE.log` |
| `live/APP@RELEASE/status.json` | Each worker's state, requests and memory, as [`muructl debug status --json`](#status) gives them |
| `live/APP@RELEASE/stacks-1.json`, `stacks-2.json`, `stacks-3.json` | The workers' [stacks](#stacks), taken three times two seconds apart |
| `live/APP@RELEASE/tasks.json` | The asyncio [tasks](#tasks) of the workers' event loops |
| `live/requests.json` | The [requests in flight](#requests-in-flight), up to a thousand, as `muructl requests --list --json` gives them |
| `live/websockets.json` | The open WebSockets, up to a thousand, as `muructl websockets --list --json` gives them |
| `live/processes.json` | The processes as `muructl status --processes --json` gives them, narrowed to the target's application when the bundle has one |
| `figures/metrics.txt` | The [metrics](metrics.md) as a scrape reads them, the garbage collection figures among them |
| `figures/scaling/APP@RELEASE.json` | Each worker group's scaling, as [`muructl scale status --json`](scaling.md) gives it |
| `figures/history.json` | The history the dashboard's charts draw, for the window: `range`, `step_s` and `points`, each point the figures of one second when the window is an hour or less (`range` is `1h`) and of one minute when it is longer (`24h`). A point has `unix_s`, `requests_per_second`, `errors_per_second`, `p50_ms`, `p95_ms`, `mean_ms`, `in_flight`, `workers`, `websockets`, `phases` (the mean time per request in each phase, `edge_ms` to `body_ms`), `gil_wait_p95_ms`, `loop_wait_p95_ms`, `gc_pause_p95_ms`, `utilization`, `edge_loop_lag_p95_ms` and `edge_cpu`. The history is kept in memory from when the daemon, the run or `muructl serve` started |
| `host/host.json` | The machine: the kernel, the CPUs, the load averages, the memory and how much is available, the limit on open files, the room on the file system of each of Muru's directories, and on Linux the limits of the daemon's and the edge's processes and of the container's cgroup |
| `host/APP@RELEASE/packages.txt` | The distributions installed in the release's environment, each with its version |
| `host/APP@RELEASE/uv.lock` and the like | The lock files of the release's source that are there: `uv.lock`, `pylock.toml`, `requirements.txt`, `poetry.lock`, `pdm.lock` and `Pipfile.lock` |
| `host/APP@RELEASE/inspect.json` | What the release's workers have loaded: the interpreter and its build, `sys.path`, the modules with their versions, the threads and descriptors, and the environment as [`muructl debug inspect --json`](#inspect) gives it |
| `doctor/report.json`, `doctor/store.json` | What [`muructl doctor`](doctor.md) finds of the daemon's installation as the bundle is made: every socket and file with its owner and condition and the checks of one part against another, and the checks of the state store. `muructl doctor --bundle FILE` prints them |
| `failures/events.jsonl` | Every event Muru still keeps that records something going wrong, from before the window too: a request past its soft timeout or its deadline, a worker killed for a timeout or for memory, recycled, stalled or gone, a release that failed |

With a target, the releases, events and output of other applications
are left out, the access log's records are those of the target alone,
and the events and logs of the node stay.

The `live/` parts are of each release that has workers. One sample of
the stacks cannot tell a thread that is stuck from one that is busy, so
they are taken three times: a thread at the same place in all three is
waiting there.

An event in `failures/events.jsonl` carries in its sentence what was
[captured](#automatic-captures) when it happened: where a request was
at its soft timeout, where a worker's oldest request was when it was
killed, the object types a worker held most of when it was recycled for
memory. The stacks a worker dumped before it was killed are in its
release's log, under `logs/`.

The packages are read from the names of the directories in the
environment's `site-packages`, so nothing is run to list them. A
password in a URL in a lock file is masked.

### What is collected only when asked for

Two parts cost the workers something, and are collected only with their
flag:

| Flag | Adds | Costs |
| --- | --- | --- |
| `--memory` | `live/APP@RELEASE/memory.json`: each worker's memory, gc state and most common object types, as [`muructl debug memory --json`](#memory) gives them | Each worker's interpreter is held while its objects are counted |
| `--profile DURATION` | `live/APP@RELEASE/profile.collapsed`: a [profile](#profile) of every worker of the release over the period, as collapsed stacks merged across the workers, the heaviest first | The bundle takes that much longer; the releases are profiled at once, over the same period |

Each is the event the debug command raises, `debug.memory` or
`debug.profile`, as well as the bundle's own.

### The logs of the window

A log is taken from where the window starts in it. The place is found
from the times the lines carry, by halving the file, so a log of
several gigabytes is not read to find its last hour, and only the
window is read and compressed. A line without a time, as the second
line of a traceback, comes with the line before it.

An archive the rotation left is included when it was last written in
the window. A plain one gives its lines of the window. A compressed one
is included whole, as the `.gz` or `.zst` file it is, since the window
cannot be found in it without decompressing all of it; the manifest's
note on each part says which it is.

A development run and `muructl serve` write no log files, so the bundle
holds the lines of the window among those they keep in memory: the last
2000 lines of output, and the access records the run keeps.

### Scrubbing

A bundle keeps client addresses and query strings. `--scrub` takes them
out, for a bundle that has to go to someone with a narrower need:

- A client address reads as `<address1>`, `<address2>` and so on, the
  same placeholder for the same address throughout the bundle, so a
  client can still be followed. Loopback addresses stay.

- A request target or a URL loses its query string, which reads as
  `?...`.

Every string of an access log record, of an event and of a `live/` part
is scrubbed this way. A line of an application's own output is free text, in which only
what has the shape of an address, or of a target with a query, is
found. A compressed archive is decompressed to be scrubbed, and is in
the bundle under its name without the `.gz` or `.zst`. The manifest's
`left_out` says the bundle was scrubbed.

`config/` holds the configuration as it was when the bundle was made.
The manifest's `configuration_changed` says whether it changed during
the window, and `config/changes.jsonl` what changed and when. Muru keeps
only the routing snapshot in force, so the manifest lists the earlier
snapshots as not collected.

A development run and `muructl serve` have no state store, so their
`config/` holds `effective.toml`, with the settings in force and where
each came from, and no release files.

A bundle never holds secret values, the value of an environment
variable beyond those [`muructl debug inspect`](#inspect) shows, or a
request's or a response's body. A variable a release declares is given
with its value, masked as `***` when its name looks like a secret's
(`SECRET`, `TOKEN`, `PASSWORD`, `PASSWD`, `KEY`, `CREDENTIAL` or `AUTH`
in it, or `_DSN` at its end), and a password in a URL is masked alone.
A secret from a store is named by its store and key. In the daemon's
file, a setting whose key says it is a secret (`secret`, `token`,
`password`, or a key such as `signing_key`) is masked the same way.

### The manifest

`manifest.json` is the last member of the archive:

| Field | Meaning |
| --- | --- |
| `format` | The version of the layout, `1` |
| `kind` | `bundle` |
| `created`, `muru`, `node` | When the bundle was made, Muru's version and the machine's name |
| `target` | What it was limited to, as `app` or `app@release`; empty for the whole node |
| `window` | `since_unix_ms` and `until_unix_ms`, the period it covers |
| `runs`, `running` | How Muru runs, and whether it was running |
| `configuration_changed` | Whether the configuration changed during the window; `null` when the events could not be read to tell |
| `options` | What was asked for: `scrub`, `memory`, and `profile_s`, the period profiled, `null` without |
| `recorded` | How the making of the bundle was recorded, or why it was not |
| `left_out` | What a bundle never holds, and what `--scrub` took out of this one |
| `parts` | Every part, each with its `path` and `collected`; `bytes` for one in the archive, `why` for one that is not, and a `note` where there is something to know about it |

### On a system in trouble

The command reads the daemon's files where they hold what it needs (the
state store, which it opens read-only and never changes), and asks the
daemon only for what the daemon alone knows. It runs at a lower
priority than what serves, compresses at the fastest setting, and
writes the archive as a stream, so nothing is held in memory or written
beside it.

Each question it asks has a time limit of its own. A part that cannot
be collected, because a worker hangs or the daemon does not answer, is
listed in the manifest with the reason, and the rest is collected: a
bundle with parts missing is a normal result, and the command succeeds.

With no daemon running the bundle is made from the daemon's files, and
the command takes the daemon's location options for that (`--state-dir`,
`--log-dir`, `--config`, `--run-dir` and `--system`). A running daemon
says where its files are, so no option is needed then. It works against
a development run and `muructl serve` as well, which keep no files, so
everything is asked of them.

Each bundle made of a running daemon is the event `debug.bundle`, which
says what the bundle was of, how far back it reached, and which of
`--scrub`, `--memory` and `--profile` it was made with. A development
run and `muructl serve` print the same as a line of their output. A dry
run records nothing.
