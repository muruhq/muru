# WSGI and ASGI under load

A Python web application is written to one of two interfaces, and under load
they run into trouble in different places. This page says which loads each
model suits, where each meets its limit and how to recognize it, and how to
run both in one application when neither fits all of it.

It is about performance alone. Which interface to write an application to
depends as much on its framework, its libraries and what it has to do.
[Process models, threads and the GIL](../how-it-works/process-models.md)
describes how each is run.

Neither model is the better one in general, and the measurements here do
not rank the servers that run them. Each brings out one weakness: a handler
that computes on an event loop, requests that wait when there are few
threads, a limit set too low for the connections that stay open. Where a
server does badly in one of them, traffic of that kind does not suit how it
is built, and the same server can do well with another kind.

Most were taken below what the servers could answer. Where a table gives a
peak, the peak belongs to the machine as much as to the server, as
[Throughput](throughput.md#adding-workers) shows.

## The difference in brief

**WSGI** runs each request on a thread, from start to end. A worker has
a fixed number of threads, its `threads` setting, and runs that many
requests at once. A request beyond that waits at the edge, in one queue
for all the workers of the group, and goes to whichever worker has a
thread free first.

**ASGI** runs each request as a task on the worker's one event loop. A
task gives up the loop whenever it awaits, so a worker holds many
requests at once, up to its `concurrency` setting, 1000 unless set.
The edge gives a worker requests up to that number. A request the loop
cannot run yet waits inside the worker it was given to.

So the two differ in two ways: in how many requests a worker takes on,
and in where the rest wait.

That decides what each runs out of first:

| When requests | A WSGI worker | An ASGI worker |
| --- | --- | --- |
| compute in Python | its threads take turns, so each request is slowed by the others | the loop runs one to its end, and [every other request of the worker stops](#asgi-with-handlers-that-compute) |
| wait for something else | [runs out of threads](#wsgi-with-requests-that-wait), a few for each worker | holds them on the loop, until its [places run out](#how-many-requests-an-asgi-worker-takes) |
| keep a connection open | loses a thread to each | loses a place to each |
| call synchronous code that blocks | each holds up only itself | the loop stops, unless the code runs on a [pool of threads](#asgi-with-synchronous-code), which can run out as a WSGI worker's do |

## What suits WSGI

- **Request and response work with synchronous libraries.** A view that
  queries a database, calls a service and renders a response, with
  drivers and clients that block. This is how most Django and Flask
  applications are written.

- **Handlers that compute.** A thread that runs Python for 50 ms holds
  one thread, and the worker's other threads go on taking requests.

- **Code that is not written for an event loop.** Nothing in a WSGI
  application has to be awaited, and a call that blocks harms nothing
  but its own request.

On a regular interpreter the threads of a worker take turns running
Python, so computing in parallel takes more processes. On a
free-threaded interpreter the threads of one worker compute in
parallel, as far as the code they run lets them. [Free
threading](free-threading.md) measures how far that is.

## What suits ASGI

- **Many connections that mostly wait.** WebSockets, server-sent
  events, streaming responses and long polling. A waiting task costs a
  little memory and no thread, so one worker holds thousands.

- **Requests that fan out.** A handler that calls several services at
  once and gathers the answers does so on one task.

- **Applications that are async throughout.** An async framework with
  async drivers for its database and its clients, where nothing blocks
  the loop.

## Where each model meets its limit

Each model fails in its own way when the application does not fit it.
Muru times every request through
[phases](../howto/metrics.md#where-a-requests-time-goes), and each
failure leaves its mark in a different one.

### ASGI with handlers that compute

A task that runs Python without awaiting keeps the loop until it is
done. Every other task of that worker waits behind it: requests whose
database answer has arrived, open WebSockets, and requests that have
not started.

The edge has already given those requests to the worker, so its queue
is empty and nothing at the edge shows a wait. A request stays behind
the backlog of the worker it was given to, and is not moved when
another worker frees up first.

It shows as the `loop` phase and the loop's lag rising while `queue` stays
near zero. `muructl scale status` names it as "CPU bound on the event loop,
with requests waiting on it". [Requests waiting on the event
loop](../howto/scaling.md#requests-waiting-on-the-event-loop) describes the
signals.

If some requests compute for more than a few milliseconds, do not run
them on the event loop that serves the rest. There are several ways to
keep them off it:

- **Write the application as WSGI, and hand only the streams, the
  WebSockets and the async views to ASGI.** This is the best default for
  an application that really does mix the two. The views that compute
  run on threads, and they wait in the edge's queue for whichever worker
  is free first. See [handoff](#handoff-in-code-for-each-view).

- **Give the heavy requests a worker group of their own,** where the
  path, the host, the method or the client class says which they are.
  They then hold up only each other. It does not help when the same URL
  is sometimes cheap and sometimes slow, since nothing tells the two
  apart before they run. A group like this has not been measured for
  computing paths under ASGI, so this page gives no figure for it. See
  [worker groups](#worker-groups-processes-of-their-own).

- **Use a free-threaded interpreter, with the computing on threads.**
  Without the GIL, a call through `asyncio.to_thread` computes beside the
  event loop instead of taking turns with it. See
  [free-threaded Python](free-threading.md#synchronous-code-on-threads).

- **Run more processes, at about half of what they can serve.** The
  slow requests still hold a loop, but a new request usually finds
  another worker free.

- **Move really long work out of the request,** to a background job that
  the request only starts.

Threads solve a different problem, and it helps to keep the two apart:

- **A call that blocks without computing,** such as a synchronous
  database driver, holds the loop while it waits for an answer. Moving
  it to a thread frees the loop, through a `def` view or
  `asyncio.to_thread`.

- **Computing in Python** is not helped by a thread on a regular
  interpreter, because the thread and the event loop share one GIL. With
  2 requests in 100 computing for 50 ms more than the rest, on 4 workers
  at three quarters load, the 90th percentile was 11 ms with the
  computing on the event loop and 15 ms with it moved to `to_thread`. On
  the free-threaded interpreter it was 3.4 ms through `to_thread`.

Holding up the loop is a property of ASGI on any server, and several
worker processes make it better, not worse. The same kind of traffic was
sent to three servers of 4 processes each, and the 90th percentile shows
how long fast requests were held up behind the slow ones:

| 90th percentile, 2 in 100 slow (lower is better) | Muru WSGI | Muru ASGI | uvicorn (ASGI) |
| --- | --- | --- | --- |
| 50% load | 1.4 ms | 1.4 ms | 1.4 ms |
| 75% load | 2.4 ms | 9.3 ms | 11 ms |

At half load, all three answered nine requests in ten within 1.5 ms. At
three quarters load, both ASGI servers took about four times as long as
Muru's WSGI workers. [Requests of uneven
cost](load-balancing.md#requests-of-uneven-cost) has the full measurement.

A low `concurrency` is not a general answer. It makes requests wait at
the edge for a worker that is free, which helps at some loads and not at
others, and it severely limits requests that await, as [the measurement
below](#enough-places-for-the-requests-in-flight) shows. It suits only a
worker group in which every request computes.

### WSGI with requests that wait

A thread is held for as long as its request runs, whether the request
computes or waits. So a worker can run out of threads with most of a core
idle.

In this measurement each request took 30 ms, as a view that queries a
database might. It computed for 3 ms and waited for the rest. Each WSGI
worker had 4 threads, and the servers were sent as many requests as they
could answer, over 64 connections:

| 30 ms in all, 3 ms of it Python, requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 1 worker | 130 | 133 | 135 | 322 | 317 | 323 |
| 2 workers | 258 | 199 | 267 | 644 | 636 | 645 |
| 3 workers | 389 | 333 | 398 | 948 | 954 | 956 |
| 4 workers | 520 | 463 | 528 | 1,265 | 1,260 | 1,240 |

- **The interface decided this, and not the server.** Four threads that each
  spend 30 ms on a request can answer about 133 a second, and one worker of
  every WSGI server did. It used about half a core.

- **An ASGI worker was limited by its core instead.** Its loop holds as many
  waiting requests as it is given, so it answered over 300 a second, about
  as many as 3 ms of Python each allows.

- **gunicorn gained less from a second worker,** because its processes [did
  not share the waiting requests
  evenly](load-balancing.md#where-the-requests-went).

More threads close the gap for a WSGI worker, for as long as the requests
do not compute enough to fill its core. Each thread costs some memory.

Connections that stay open are the extreme case. A WebSocket, an event
stream or a long poll holds its thread for as long as it is open. A worker
of 4 threads serves 4 of them and nothing else, and more threads only put
the limit off.

Either shows as every thread busy with little CPU in use, and `queue`
rising. The diagnosis is "I/O bound with exhausted slots".

### WSGI computing on many threads

On a regular interpreter, 16 threads of one worker that all compute
still run one at a time. Each request takes longer by the turns it
waits.

It shows as the `gil` phase and the worker's GIL wait rising, with the
worker using one core while its requests take longer than the CPU they
use. The diagnosis is "GIL bound": fewer threads in each process and
more processes, or a free-threaded interpreter.

### ASGI with synchronous code

An ASGI application often runs synchronous code: a `def` view in
Starlette or FastAPI, a Django view under ASGI, a call through
`asyncio.to_thread`, or a whole WSGI application wrapped to run under
an ASGI server. That code runs on a pool of threads beside the loop,
sized by `sync_threads` in Muru, 8 unless set.

The pool is then the worker's real capacity for those requests, and it
is inside the worker. A server that takes on ASGI requests without
regard to the pool gives a worker more than its threads can run, and
the rest wait in that worker for a thread, even while another worker
has threads free.

How much that costs depends on how requests reach a worker. Muru's
edge counts an ASGI worker's requests against `concurrency`, not
against the pool, so it cannot see a full pool. It does give each
request to the worker with the fewest requests in flight, which keeps
the pools evenly filled. When each worker process accepts connections
itself, a connection stays with the process that accepted it, and the
requests on it go to that process however busy its pool is. What
matters then is how evenly the connections are shared out.

```{image} ../images/performance/sync-pool-p90.svg
:alt: 90th percentile response time for a blocking handler on a pool of threads, for Muru WSGI, Muru ASGI, Muru ASGI with concurrency 8, gunicorn, uvicorn, Granian WSGI and Granian ASGI at 50, 75 and 90 percent load
:width: 100%
```

The handler in this measurement blocks without using the CPU, as a view
waiting on a database does. Two kinds of traffic were sent:

- **Even:** every request blocks for 20 ms.
- **Uneven:** 98 requests in 100 block for 10 ms, and the other 2 for
  500 ms. This is closer to a real application, where a few requests
  take far longer than the rest. On average a request still blocks for
  about 20 ms, so the two kinds of traffic load a server about equally.

Every server ran 4 worker processes with 8 threads each for the
handler. Where the handler ran differs by server:

| Server | Where the handler runs |
| --- | --- |
| Muru WSGI | on the worker's `threads`, set to 8 |
| Muru ASGI | through `asyncio.to_thread`, on `sync_threads`, set to 8 |
| Muru ASGI, `concurrency = 8` | the same, with each worker given at most 8 requests |
| gunicorn | on the 8 threads of a `gthread` worker |
| uvicorn | through `asyncio.to_thread`, on a pool of 8 threads the application sets |
| Granian WSGI | on its `--blocking-threads`, set to 8 |
| Granian ASGI | through `asyncio.to_thread`, on a pool of 8 threads the application sets |

The requests were sent as visits: each connection sends two requests,
one after the other, and closes, and new connections arrive at a steady
rate. [How clients connect](load-balancing.md#how-clients-connect) says
why. Each server was sent 772, 1,157 and 1,389 requests a second. These are
half, three quarters and nine tenths of the most that Muru's WSGI
workers served of the even traffic when sent requests as fast as they
answered them.

The table gives three response times in each cell, in milliseconds: the
median (half the requests were answered faster than this), the 90th
percentile (nine in ten were answered faster) and the 95th percentile
(nineteen in twenty). A request that blocks for 20 ms cannot be
answered in under 20 ms, so with even traffic anything above 21 is time
spent waiting for a thread. With uneven traffic the slow 500 ms
requests are fewer than one in twenty, so anything above about 11 ms is
waiting too.

| Median / 90th / 95th percentile, ms (lower is better) | Muru WSGI | Muru ASGI | Muru ASGI, `concurrency = 8` | gunicorn | uvicorn | Granian WSGI | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Even, 50% load | 20 / 20 / 20 | 20 / 21 / 21 | 20 / 21 / 21 | 20 / 91 / 152 | 20 / 20 / 20 | 20 / 20 / 20 | 20 / 20 / 20 |
| Even, 75% load | 20 / 20 / 20 | 20 / 21 / 21 | 20 / 21 / 21 | 118 / 1,721 / 1,769 | 20 / 101 / 120 | 20 / 25 / 28 | 20 / 25 / 28 |
| Even, 90% load | 20 / 20 / 20 | 20 / 21 / 21 | 20 / 21 / 21 | 551 / 1,787 / 1,836 | 26 / 2,313 / 2,923 | 22 / 40 / 49 | 22 / 38 / 45 |
| Uneven, 50% load | 10 / 10 / 10 | 10 / 11 / 11 | 10 / 11 / 11 | 46 / 1,081 / 1,183 | 10 / 13 / 64 | 10 / 10 / 10 | 10 / 10 / 11 |
| Uneven, 75% load | 10 / 10 / 10 | 10 / 11 / 11 | 10 / 11 / 11 | 535 / 1,833 / 1,971 | 10 / 301 / 451 | 10 / 52 / 89 | 10 / 38 / 106 |
| Uneven, 90% load | 10 / 29 / 42 | 10 / 16 / 30 | 10 / 20 / 32 | 702 / 1,884 / 2,067 | 74 / 759 / 937 | 15 / 163 / 270 | 20 / 281 / 376 |

Each figure is the median of two runs of 20 seconds.

What the measurement shows:

- **Under Muru, the three arrangements served the handler equally
  well.** Running the handler on the `sync_threads` pool of an ASGI
  worker gave the same response times as running it on the threads of a
  WSGI worker, at every load with even traffic and up to three quarters
  load with uneven traffic. Limiting each ASGI worker to 8 requests at a
  time, the size of its pool, made no difference either.

- **At nine tenths load with uneven traffic, all three made some requests
  wait,** with 90th percentiles of 16 to 29 ms. Nearly every thread is busy
  at that load, so how long requests waited varied from run to run, and the
  three are not ranked by it.

- **Granian served the handler as well as Muru at half load, and less well
  above it.** Linux spreads new connections evenly across Granian's
  processes, so each had a similar share of the requests. Evenly is not the
  same as to the process with the most threads free, though. At nine tenths
  load with uneven traffic, its 90th percentile was 163 ms under WSGI and
  281 ms under ASGI.

- **gunicorn and uvicorn took hundreds of milliseconds, or seconds, from
  three quarters load, and gunicorn did at half load too.** One or two of
  their processes accepted nearly every connection. With the even traffic
  at three quarters load, one gunicorn process came to hold 673 connections
  while the other three held 30 between them. A process has only a quarter
  of the threads, so its requests queued for them while the other processes
  had threads idle.

The last result is the opposite of what the same servers do with handlers
that compute. All of gunicorn's processes wait on one listening socket, and
so do uvicorn's, and a new connection goes to whichever process gets to it
first. A process that is busy computing is slow to get there, so
connections go to processes that are free. A handler that waits leaves its
process free to accept, however many requests it already has, and Linux
tends to wake the same process each time. So the process with the most
requests keeps being given more. [Workers and load
balancing](load-balancing.md#where-the-requests-went) counts where the
requests went for both kinds of handler.

A process with 8 threads can serve at most 400 requests of 20 ms a
second. Three quarters load is 1,157 a second, so when one process takes
nearly all of them its queue grows for as long as the load lasts. The
highest figures for gunicorn and uvicorn in the table are therefore partly
a measure of how long the runs were.

A pool of threads that the server cannot see therefore costs little
when the connections are spread evenly among the processes, and a great
deal when they are not, on a WSGI server as much as on an ASGI one. A
proxy in front of gunicorn or uvicorn that keeps a pool of connections
open changes how the requests are shared out, so measure with the proxy
you will use.

Both servers do far better when their processes cannot take on more
connections than they can serve. With gunicorn's `--worker-connections`
set to 16, for its 8 threads, its 90th percentile at three quarters load of
the even traffic was 34 ms instead of 1,719 ms. uvicorn has no such setting.
Started by a script that gave each of its processes a listening socket of
its own, as Granian does, its 90th percentile was 25 ms instead of 209 ms.

In Muru's metrics, a full pool shows as
`muru_worker_sync_threads_busy` equal to `muru_worker_sync_threads`
while `queue` stays near zero.
[ASGI applications](../howto/asgi.md#one-event-loop-per-worker) lists
which code runs on which threads.

### Where the waiting is, compared

The same handler runs in two applications: once under WSGI, from 4
worker processes of 4 threads each, and once under ASGI, from 4 worker
processes. The handler computes in Python, without awaiting, for 1, 5
or 20 ms.

For each request, Muru records how long it spent waiting before and
while it ran, and where. In the tables below, `queue` is the time in
the edge's queue, waiting to be given to a worker; `gil` is the time
waiting for a turn at the GIL; and `loop` is the time an ASGI request
waited for the worker's event loop. The total wait is all of the
waiting Muru measured, these phases included.

First, each was sent requests at half of the most it could serve.
Requests then hardly waited at all, under either interface. The table
gives the 95th percentile of the total wait, which nineteen requests in
twenty stayed under:

| 95th percentile of the total wait, at 50% of capacity (lower is better) | WSGI | ASGI |
| --- | --- | --- |
| 1 ms handler | 0.04 ms | 0.14 ms |
| 5 ms handler | 0.05 ms | 0.19 ms |
| 20 ms handler | 0.07 ms | 0.24 ms |

Then each was sent requests over 32 connections, each sending its next
request as soon as the last was answered. That is more than 4 workers
keep up with, so requests wait, and the table shows where. Each figure
is the median, the wait that half the requests stayed under:

| Median, past capacity | Requests a second (higher is better) | Total wait, ms (lower is better) | `queue`, ms | `gil`, ms | `loop`, ms |
| --- | --- | --- | --- | --- | --- |
| WSGI, 1 ms handler | 3,678 | 7.5 | 3.8 | 3.5 | no loop |
| WSGI, 5 ms handler | 781 | 34 | 18 | 5.5 | no loop |
| WSGI, 20 ms handler | 198 | 79 | 75 | 7.5 | no loop |
| ASGI, 1 ms handler | 3,706 | 7.9 | under 0.01 | 3.4 | 3.7 |
| ASGI, 5 ms handler | 776 | 37 | under 0.01 | 6.8 | 37 |
| ASGI, 20 ms handler | 199 | 174 | under 0.01 | 7.5 | 174 |

What the measurement shows:

- **WSGI requests wait in the edge's queue, and ASGI requests on the
  workers' event loops.** Past capacity, most of a WSGI request's wait
  was in the edge's queue, until a worker had a thread free. The edge's
  queue never held an ASGI request, at any load: the edge gives an ASGI
  worker up to 1000 requests at once, its `concurrency`, and those
  requests waited inside the worker for its loop instead.

- **For a handler that computes, WSGI and ASGI served the same number of
  requests a second** from the same 4 processes, within 1% of each other.

- **The waits grow quickly close to capacity.** At three quarters of
  capacity, the 95th percentile of the wait was 2.2 ms or less under both
  interfaces. At nine tenths it was up to 6 ms.

Where a request waits matters for running the application. The edge's
queue is shared by all the workers, so a request waiting there goes to
whichever worker is free first. A request waiting on a worker's loop
stays with that worker, however soon another is free.

The [autoscaler](../howto/scaling.md#scaling-an-asgi-group) sees both. It
counts an ASGI worker as in use by the share of a core it uses as well as
by the requests it holds, and its `wait_p95` limit covers the wait on the
loop as well as the wait in the edge's queue. Adding processes makes it
rarer for a request to land behind a slow one. It does not shorten the
wait of a request that does.

## How many requests an ASGI worker takes

An ASGI worker takes requests up to its `concurrency`, 1000 unless set.
Each request the edge has given a worker takes one of these places
until it ends: a request that is running or awaiting, and an event
stream, a long poll or a WebSocket for as long as it stays open. When a
worker's places are all taken, the edge gives it no more requests. The
requests past them wait in the edge's queue, which all the workers of
the group share, until a worker has a place free or `queue_timeout`
passes and the request is answered 503.

### Enough places for the requests in flight

A worker needs as many places as it has requests in flight when it is
busy. That is the requests it serves each second, times the seconds each
request spends on the worker, the time it awaits included. With fewer
places than that, the worker cannot serve all the requests sent to it,
however idle its CPU is, because a request that is awaiting still holds
its place.

```{image} ../images/performance/concurrency-served.svg
:alt: Share of the requests sent that were served at 90 percent of capacity, by each worker's concurrency from 8 to 1000, for a view that awaits 50 ms and computes for 1 ms
:width: 100%
```

The view in this measurement awaits 50 ms, as a view waiting on a
database does, then computes in Python. Two kinds of traffic were sent:

- **Even:** every request computes for 1 ms after its await.
- **Uneven:** 98 requests in 100 compute for 1 ms, and the other 2 for
  51 ms.

From 4 worker processes, Muru served at most 3,220 requests a second of
the even traffic and 1,761 of the uneven traffic. Each was then sent at
half, nine tenths and six fifths of that rate, over 2,048 connections
kept open, with each worker's `concurrency` set in turn to 8, 16, 32,
64, 128, 256 and 1000. Only Muru is measured here, and its edge places
each request rather than each connection, so connections kept open do
not tie requests to a busy worker.

The first table gives how many requests a second were served at nine
tenths of capacity. Requests that were not served were still waiting
in the edge's queue when the run ended:

| Requests served a second at 90% load (higher is better) | 8 | 16 | 32 | 64 | 128 | 256 | 1000 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Even, 2,898 sent a second | 680 | 1,088 | 1,649 | 2,304 | 2,832 | 2,894 | 2,894 |
| Uneven, 1,585 sent a second | 616 | 902 | 1,203 | 1,523 | 1,583 | 1,583 | 1,583 |

The second table gives how long the requests took to be answered, in
milliseconds: the median, which half the requests were answered
within, and the 99th percentile, which all but one in a hundred were.
A request that awaits 50 ms and computes for 1 ms cannot be answered in
under about 51 ms, so the rest of each figure is waiting:

| Response time, ms (lower is better) | 8 | 16 | 32 | 64 | 128 | 256 | 1000 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Even, 90% load, median | 3,754 | 2,151 | 1,352 | 944 | 564 | 221 | 221 |
| Even, 90% load, 99th percentile | 3,768 | 2,161 | 1,361 | 953 | 757 | 232 | 231 |
| Uneven, 50% load, median | 3,423 | 1,061 | 66 | 64 | 67 | 66 | 67 |
| Uneven, 50% load, 99th percentile | 4,357 | 1,943 | 176 | 174 | 185 | 189 | 250 |
| Uneven, 90% load, median | 4,174 | 2,637 | 1,832 | 928 | 286 | 283 | 229 |
| Uneven, 90% load, 99th percentile | 4,403 | 2,807 | 2,063 | 1,577 | 523 | 548 | 457 |

At six fifths of capacity, more than the workers can serve, requests wait
at every setting. What differs is where: in the edge's queue (`queue`), or
on a worker's event loop (`loop`). The table gives the 95th percentile of
each, the wait that nineteen requests in twenty stayed under:

| 95th percentile of the wait at 120% load, ms (lower is better) | 128 | 256 | 1000 |
| --- | --- | --- | --- |
| Even, in the edge's queue | 971 | 485 | 0 |
| Even, on the loop | 219 | 331 | 648 |
| Uneven, in the edge's queue | 2,055 | 959 | 0 |
| Uneven, on the loop | 390 | 706 | 1,226 |

Each figure is the median of two runs of 15 seconds.

What the measurement shows:

- **Too few places cap what a worker serves.** Each request held its
  place for at least 51 ms, so a worker with 8 places could serve at most
  8 requests every 51 ms, about 155 a second. The 4 workers served under a
  quarter of what they were sent, and the rest of the requests waited at
  the edge for seconds.

- **The places a worker needs grow as its loop gets busy.** At nine tenths
  load each worker was sent about 725 requests a second. A request took 221
  ms, most of it spent waiting for its turn on the loop, so the worker
  needed about 725 × 0.221 = 160 places. With 128 it fell a little short,
  and from 256 it served every request. At half load, 64 places were
  enough.

- **More places than that made little difference.** At nine tenths load the
  workers served the same number of requests a second from 256 to 1000. At
  six fifths they served a little more at 1000: 3,481 a second of the even
  traffic, against 3,250.
  The response times for uneven traffic differ, but so do two runs of the
  same setting: at half load, the 99th percentiles of the two runs at 1000
  were 178 and 321 ms.

- **Past capacity, a high `concurrency` moves the wait from the edge's
  queue onto the workers' loops.** At 1000 the edge's queue stayed
  empty, because every request was given to a worker at once, and the
  whole wait was on the loops. A request waiting there is not moved to
  another worker that frees up first. At 128 and 256, most of the wait
  was in the edge's queue. The
  [autoscaler](../howto/scaling.md#the-wait-limit) reads both waits.

So a `concurrency` that is too low does real harm, and one that is too
high matters only when the workers are overloaded. Set it to at least
twice a worker's requests a second times the seconds each request spends
on the worker when it is busy, awaiting included. The places a worker needs
grow with how long its requests await: a view that awaits a service taking
a second needs about twenty times the places of one that awaits 50 ms.

### Long-lived connections and their places

An event stream, a long poll or a WebSocket on an ASGI worker holds a
place for as long as it stays open, which may be minutes or hours. A
worker whose `concurrency` is sized for its ordinary requests in flight
has no places left once that many connections are open. Its other
requests then wait at the edge until `queue_timeout`, and are answered
503. The
[measurement below](#cpu-views-beside-long-lived-streams-measured)
shows it happening. An application with long-lived connections either
raises `concurrency` by the number of connections it holds, or keeps
the connections apart from its other requests: handed off from WSGI, on
an ASGI [mount](../howto/mounts.md) with a `concurrency` of its own, or in
a [worker group](../howto/worker-groups.md).

How many connections a worker can hold is set by memory, open files
and CPU, not by the event loop. To find out how far that goes, 4 worker
processes were given event streams to hold, up to 40,000, with
`concurrency` set high enough not to limit them. Each stream was sent
one event a second.

The table gives, for each number of streams: how late the events
arrived, as the median and the 99th percentile; the CPU that the edge
and the workers used together, in cores; and the memory and open files
of the edge and of the workers. Lower is better in every row:

| Streams held | 1,000 | 5,000 | 10,000 | 20,000 | 40,000 |
| --- | --- | --- | --- | --- | --- |
| How late events arrived, median, ms | 0.3 | 0.1 | 0.2 | 0.2 | 0.2 |
| How late events arrived, 99th percentile, ms | 1.8 | 1.3 | 1.3 | 1.3 | 1.4 |
| CPU of the edge and the workers, cores | 0.15 | 0.36 | 0.64 | 1.10 | 1.89 |
| Edge's memory | 71 MB | 199 MB | 361 MB | 687 MB | 1,326 MB |
| Memory of the 4 workers | 159 MB | 282 MB | 444 MB | 773 MB | 1,431 MB |
| Edge's open files | 2,015 | 10,015 | 20,015 | 40,015 | 80,015 |
| Open files of the 4 workers | 1,104 | 5,104 | 10,104 | 20,104 | 40,104 |

What the measurement shows:

- **Each stream cost about 33 KB of memory in the edge and 33 KB in
  its worker.** It also took two open files in the edge, one for the
  connection from the client and one for the link to the worker, and
  one in the worker.

- **The event loops were never the limit.** At 40,000 streams, 10,000
  on each worker, 99 events in 100 arrived within about 1.4 ms of when
  they were due. With an event every 10 seconds instead of every second, the
  same 40,000 streams used a third of a core.

- **The first limit Muru itself sets is the edge's
  [`max_connections`](../reference/configuration/daemon.md),** 65,536
  open connections on a listener unless set. Asked to hold 80,000
  streams, the edge held 65,536 and answered the rest 503.

- **On many machines the open-file limit comes first.** A process
  started from a login shell, or in a container, is often given a soft
  limit of 1,024 open files, which at two open files a stream is about
  500 streams for the edge. Muru raises its soft limit to the hard
  limit when it starts, so it is the hard limit that counts (see
  [open files](../howto/connections.md#open-files)). The packaged
  [systemd units](../howto/systemd.md) set `LimitNOFILE=1048576`.

So a worker that holds long-lived connections can take a `concurrency`
in the thousands or tens of thousands. What to size it by is the
machine's memory, at about 70 KB a connection across the edge and the
worker.

## Is ASGI faster?

Not for each request. An ASGI request has more steps than a WSGI request:
its task is scheduled on the loop, and the request, the response head and
each piece of the body pass as messages through `receive` and `send`.

The table is for a handler that returns 14 bytes, with every ASGI server on
uvloop. The first two rows are from one connection that sends requests one
after another, each as soon as the last is answered. The other two are from
one worker process sent as many as it could answer over 64 connections:

| 14 byte response | Muru WSGI | Muru ASGI | Granian WSGI | Granian ASGI | gunicorn (WSGI) | uvicorn (ASGI) |
| --- | --- | --- | --- | --- | --- | --- |
| Mean response time, one connection (lower is better) | 0.14 ms | 0.17 ms | 0.06 ms | 0.07 ms | 0.18 ms | 0.08 ms |
| CPU time for a request, one connection (lower is better) | 0.15 ms | 0.19 ms | 0.05 ms | 0.06 ms | 0.20 ms | 0.07 ms |
| Requests a second, peak, one worker (higher is better) | 26,100 | 33,200 | 76,700 | 76,300 | 6,200 | 27,700 |
| CPU time for a request, peak, one worker (lower is better) | 0.130 ms | 0.128 ms | 0.028 ms | 0.025 ms | 0.251 ms | 0.036 ms |

- **One request at a time, ASGI cost more.** On the two servers that serve
  both interfaces, a request took a fifth to a quarter longer than under
  WSGI. gunicorn and uvicorn are different servers, and the difference
  between them is the servers', not the interfaces'.

- **With many requests at once, the difference in CPU was gone.** One Muru
  worker answered more requests under ASGI than under WSGI, and used more
  of the machine to do it, 4.2 cores against 3.4.

- **With more workers the machine has its say.** With 4 on 5 cores, Muru's
  two interfaces were level, and Granian answered a third more requests
  under WSGI than under ASGI. [Adding
  workers](throughput.md#adding-workers) shows what each server had run
  into by then.

For a handler that computes, the difference is gone: the table
[above](#where-the-waiting-is-compared) has Muru's WSGI and ASGI
workers serving much the same number of requests a second.

The cost of an ASGI request with no application rarely decides
anything, for the reason
[Throughput](throughput.md#when-that-cost-matters)
gives: it is hundredths of a millisecond, beside a handler's
milliseconds.

What ASGI gives is not speed for each request. It is the number of
requests a worker can hold while they wait. An application with ten
thousand open connections needs ASGI for them. An application whose
requests each take 30 ms of database and template work is no faster
for being async, and is slower if any of that work blocks the loop.

## Asyncio or uvloop

An ASGI worker's event loop is Python's own, from asyncio, or
[uvloop](https://github.com/MagicStack/uvloop), which does the same work in
compiled code. uvicorn and Granian use uvloop when it is installed. Muru
uses asyncio unless its `loop` setting says otherwise, and does not install
uvloop itself. Add uvloop to the project's dependencies, and set:

```toml
[tool.muru]
loop = "uvloop"
```

[Running on uvloop](../howto/asgi.md#running-on-uvloop) has the details.

The table compares the two on Muru, for three handlers:

| Muru ASGI, 4 workers | asyncio | uvloop | Change |
| --- | --- | --- | --- |
| A 14 byte response, requests a second, peak (higher is better) | 27,200 | 33,700 | +24% |
| 1 ms of Python, requests a second, peak (higher is better) | 3,472 | 3,645 | +5% |
| 30 ms in all, 3 ms of it Python, requests a second, peak (higher is better) | 1,232 | 1,270 | +3% |
| A 14 byte response, CPU time for a request, peak (lower is better) | 0.18 ms | 0.15 ms | -19% |
| A 14 byte response, mean response time, 300 a second (lower is better) | 0.65 ms | 0.60 ms | -7% |

- **uvloop makes the server's own work cheaper.** A handler that returns at
  once is nearly all such work, and a quarter more of those requests were
  served.

- **For a handler that does some work it changed little.** The handler's own
  Python takes as long on either loop. With 1 ms of it, 5% more requests
  were served, and with 3 ms and a wait, 3% more.

- **It does not help a loop that is held up.** A handler that computes
  without awaiting holds up every other request of its worker on uvloop
  too.

So uvloop is worth trying for an application with many small requests or
many messages on open connections, and is not a reason to expect more of
one whose requests take milliseconds.

**Every other ASGI figure in this documentation is measured on uvloop,** for
Muru, uvicorn and Granian alike, so that the servers are compared and not
their loops. On Muru that takes the setting above.

## The middle ground

An application seldom fits one model in every part. A site of ordinary
views gains a chat page, or a few endpoints that call slow services.
Moving all of it to ASGI means rewriting its views as async, or
running them on a thread pool beside the loop.

Muru runs both interfaces in the same workers, so the application can
stay on the model most of it fits and send the rest to the other.

### Handoff: in code, for each view

A WSGI application with `handoff = "asgi"` hands a request to an ASGI
application from inside a view. The request goes on as a task on the
worker's event loop, and the view's thread is free at once. This is how
a WSGI application takes WebSockets and event streams.

The application's ordinary requests stay on WSGI threads, which the
edge counts, so they wait in the edge's shared queue and go to the
first worker with a thread free. Only the requests handed across are on
the loop.

Use it for a mostly synchronous application that needs WebSockets,
streaming or a few async views.
[Handing requests between WSGI and ASGI](../howto/handoff.md) is the
guide.

### Mounts: by path, at the edge

A release can mount a WSGI application and an ASGI application at
different paths. The edge decides by the path which a request is for,
and counts it against that side's `threads` or `concurrency`.

Use it when the two parts are separate applications, or separate
enough to have their own paths. [Mounts](../howto/mounts.md) is the
guide.

### Worker groups: processes of their own

A worker group gives some paths their own worker processes, with their
own `processes`, `threads` and `concurrency`. The paths that compute
can run in single-threaded processes while the rest share threaded
ones.

Use it when a part of the application needs different numbers, or must
not hold the rest back. [Worker groups](../howto/worker-groups.md) is the
guide.

### `sync_threads`: synchronous code under ASGI

An application that is async with some synchronous views keeps them
on the `sync_threads` pool. Size the pool as `threads` would be sized
for the same views. Where nearly every request runs on the pool, a
`concurrency` near its size keeps a worker from holding more than it
can run, and the rest wait in the edge's queue, where the wait is seen
and the [autoscaler](../howto/scaling.md) reads it. The same `concurrency`
counts the application's long-lived connections, so one that holds
them keeps them apart from the pool's views, as the next section
measures.

Use it for an ASGI application with a small synchronous part.
[ASGI applications](../howto/asgi.md#one-event-loop-per-worker) is the
guide.

### CPU views beside long-lived streams, measured

An application whose ordinary views compute, and which also holds event
streams open, can be served five ways. Each runs the same views from 4
worker processes:

| Arrangement | The views that compute | The event streams |
| --- | --- | --- |
| Muru WSGI, streams handed to ASGI | on 4 WSGI threads a worker | handed to the worker's event loop |
| Muru ASGI, CPU through `to_thread` | `asyncio.to_thread`, on `sync_threads` of 4 | on the event loop |
| Muru ASGI, CPU handed to WSGI | handed to 4 WSGI threads a worker | on the event loop |
| Granian ASGI, CPU through `to_thread` | `asyncio.to_thread`, on a pool of 4 threads the application sets | on the event loop |
| Muru WSGI, streams in a worker group | on 4 WSGI threads a worker | handed to the event loop of a fifth worker process, a worker group of its own |

Each view computes in Python for 1 ms, and 2 views in every 100 compute
for 50 ms more. With no streams open, Muru's WSGI workers served at most
1,889 of these views a second. The views were then sent at a steady
rate of half, three quarters and nine tenths of that, as visits: each
connection carried two requests and was closed. Beside them, 2,000
event streams were held open, and each stream was sent one event a
second.

#### How the views and the streams fared

The first table gives how quickly the views were answered: the 90th
percentile, the time within which nine views in ten were answered. Each
load was measured once with no streams open and once with the 2,000
streams open, so what the streams cost the views is the difference
between the two columns for a load.

| 90th percentile of the views, ms (lower is better) | 50%, no streams | 50%, 2,000 streams | 75%, no streams | 75%, 2,000 streams | 90%, no streams | 90%, 2,000 streams |
| --- | --- | --- | --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | 1 | 1 | 8 | 8 | 31 | 34 |
| Muru ASGI, CPU through `to_thread` | 2 | 2 | 13 | 23 | 82 | 101 |
| Muru ASGI, CPU handed to WSGI | 6 | 4 | 12 | 17 | 32 | 49 |
| Granian ASGI, CPU through `to_thread` | 29 | 38 | 74 | 89 | 171 | 312 |
| Muru WSGI, streams in a worker group | 1 | 1 | 6 | 8 | 38 | 35 |

Every figure was measured three times, for 15 seconds each, and each
time on a server started afresh. The table gives the middle one of the
three. The next table gives all three for the views at three quarters load
with the streams open, to show how far apart they were:

| 90th percentile of the views at 75% load with 2,000 streams, ms (lower is better) | Fastest start | Middle start | Slowest start |
| --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | 8 | 8 | 9 |
| Muru ASGI, CPU through `to_thread` | 18 | 23 | 30 |
| Muru ASGI, CPU handed to WSGI | 16 | 17 | 20 |
| Granian ASGI, CPU through `to_thread` | 82 | 89 | 92 |
| Muru WSGI, streams in a worker group | 7 | 8 | 9 |

The chart and the last table give how late the streams' events
arrived. Each event is due at a set time, and the figure is the 99th
percentile of how long after that time it reached the client: one event
in a hundred arrived later than this. "No load" is the streams alone,
with no views sent. These too are the middle one of three starts.

```{image} ../images/performance/mixed-stream-lateness.svg
:alt: 99th percentile of how late events reached 2,000 open streams, for the five arrangements, with no CPU load and at 50, 75 and 90 percent
:width: 100%
```

| How late events arrived, 99th percentile, ms (lower is better) | No load | 50% load | 75% load | 90% load |
| --- | --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | 1.4 | 20 | 65 | 111 |
| Muru ASGI, CPU through `to_thread` | 1.3 | 19 | 48 | 110 |
| Muru ASGI, CPU handed to WSGI | 1.3 | 30 | 48 | 93 |
| Granian ASGI, CPU through `to_thread` | 1.6 | 57 | 95 | 248 |
| Muru WSGI, streams in a worker group | 1.7 | 1.3 | 1.5 | 1.8 |

What the measurement shows:

- **At half load, 2,000 open streams cost the views little on Muru.** In
  every arrangement of Muru the 90th percentile with the streams open was
  within 2 ms of what it was without them. On Granian it was 9 ms higher.

- **Handing the streams to ASGI cost the views least.** Where the views ran
  on WSGI threads and the streams on the loop beside them, the views took
  8 ms at three quarters load with the streams or without them. An ASGI
  application that sent its views to threads took 13 ms without the streams
  and 23 ms with them.

- **Events arrive late in proportion to the CPU work in the same
  process.** In the four arrangements where the streams and the views
  share the worker processes, the event loop that sends the events
  takes turns holding the GIL with the threads that run the views. The
  busier those threads are, the longer an event waits for the loop's
  turn: at three quarters load, one event in a hundred was 48 to 95 ms
  late. Handing the streams to the event loop does not avoid this,
  because the loop is in the same process as the threads.

- **A worker group of their own kept the events on time.** With the
  streams' path in a worker group, the streams ran in a fifth process that
  ran no views, so no thread computing a view competed with its loop for
  the GIL. One event in a hundred was less than 2 ms late at any load. The
  fifth process is also a process more than the other arrangements had.

#### When the places run out

The runs above gave Muru's ASGI workers enough places for the 2,000
streams. This measurement shows what happens when they do not. Each
ASGI worker's `concurrency` was set to 256, the number of requests
Granian takes on in a process unless told otherwise, so the 4 workers
had 1,024 places between them.

The views were sent at half load, 944 a second, as visits, while 500, 950
and then 1,200 streams were held open. 500 and 950 streams fit in 1,024
places, with room to spare for the views; 1,200 do not.

The first table gives what happened to the streams:

| Streams held | 500 | 950 | 1,200 |
| --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | all open | all open | all open |
| Muru ASGI, CPU through `to_thread` | all open | all open | 1,024 open; 176 answered 503 |
| Muru ASGI, CPU handed to WSGI | all open | all open | 1,024 open; 176 answered 503 |
| Granian ASGI, CPU through `to_thread` | all open | all open | 1,024 open; 176 waiting to be accepted |

The second gives what happened to the views sent beside them:

| Streams held | 500 | 950 | 1,200 |
| --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | served | served | served |
| Muru ASGI, CPU through `to_thread` | served | served | every view answered 503 |
| Muru ASGI, CPU handed to WSGI | served | served | every view answered 503 |
| Granian ASGI, CPU through `to_thread` | served | served | none answered until the streams ended |

The same happens at a lower `concurrency` with fewer streams. A pool of
8 threads suggests a `concurrency` of 8, which gives the 4 workers 32
places. With that setting and 200 streams, Muru WSGI with the streams
handed to ASGI held all 200 streams and served the views as before.
Both Muru ASGI arrangements held 32 streams, answered the other 168
with 503, and answered every view with 503.

What the measurement shows:

- **An ASGI application counts its views and its streams together.**
  Once the streams held every place, a view had no place to go to. The
  views waited at the edge until their `queue_timeout`, 5 seconds here,
  and were answered 503. A view that an ASGI application hands to WSGI
  threads is counted against `concurrency` first, on its way in to the
  ASGI application, so handing it across does not help.

- **A WSGI application counts its views against `threads`, not
  `concurrency`.** The streams it hands to the loop do not take the
  views' places. A request handed to the loop goes ahead even when the
  loop's places are full, as
  [How handoffs are counted](../howto/handoff.md#how-handoffs-are-counted)
  says, so the streams past `concurrency` neither failed nor held up
  the views.

- **Granian counts connections, and Muru counts requests.** A Granian
  process holding 256 connections stops accepting more, and the
  connections past that wait in the kernel's queue on the listening
  socket. They are connected, so the client sends its request, but no
  process reads it until a connection the process holds closes. With 1,200
  streams, 176 of the streams and every view waited there, and nothing
  told the client why. Connections that are [open and
  idle](load-balancing.md#connections-left-idle) take these places too,
  where on Muru they take none.

So an application whose views compute and which holds connections open
serves both best from WSGI, with the connections handed to ASGI. Where
the connections must also stay on time at high load, put their paths in
a worker group of their own.

## What to look for

Each of these can be looked for in your own application, on any server. The
signs Muru gives are in the last column:

| What you see | What can cause it | How to check | On Muru |
| --- | --- | --- | --- |
| Every request of a worker stalls at once, for as long as the slowest handler runs | a handler computes, or blocks, on the event loop | request a path that does nothing while slow requests run, and time it | `loop` and the loop's lag rise |
| Requests wait with most of the CPU idle, under WSGI | every thread is held by a request that waits | raise the threads and measure again | `queue` rises: "I/O bound with exhausted slots" |
| Requests wait with most of the CPU idle, under ASGI | the pool that runs synchronous code is full, or the worker's places are | raise one and then the other, and see which helps | `muru_worker_sync_threads_busy` at its limit, or `queue` rises |
| A worker uses one core, and its requests take longer than the CPU they use | its threads take turns with the GIL | run the same total of threads in more processes | `gil` rises: "GIL bound" |
| Waits of seconds under gunicorn or uvicorn, with threads to spare | one process holds most of the connections | count each process's connections with `ss -tnp` | does not arise |
| Ordinary requests fail or hang once enough streams or WebSockets are open | the open connections have taken every place | open more than the limit in a test, and send ordinary requests beside them | `queue` rises, then 503 |
| Events on open connections arrive late when views are busy | the loop takes turns with threads that compute | send events at set times and record how late each arrives | the GIL wait and the loop's lag rise |

## Choosing

| The application | Run it as | Start from |
| --- | --- | --- |
| Synchronous views against databases and services (most Django and Flask) | WSGI | `threads = 4`, and `processes` for the cores |
| Views that compute | WSGI, a process for each request at a time | `threads = 1`, more `processes`; or, for some code, a [free-threaded interpreter](free-threading.md) with more threads |
| Mostly synchronous, with WebSockets, streaming or a few async views | WSGI with handoff to ASGI | `handoff = "asgi"` |
| Views that compute, beside connections that must stay on time | WSGI with handoff to ASGI, the connections' paths in a worker group | `handoff = "asgi"` and a `[groups.NAME]` table for those paths |
| A synchronous application and an async one side by side | Mounts | a `[mounts.NAME]` table for each |
| Async throughout, many connections that wait | ASGI | `concurrency` for the connections held as well as the requests in flight |
| Async, with handlers that compute | WSGI with handoff to ASGI; or ASGI, with the computing paths in a worker group | `handoff = "asgi"`; or a `[groups.NAME]` table for those paths, and more `processes` ([the options](#asgi-with-handlers-that-compute)) |
| Async, with a few synchronous views | ASGI | `sync_threads` sized for those views |
| Async framework, mostly synchronous views | ASGI | `sync_threads` sized as `threads` would be, and `concurrency` near it unless it holds long-lived connections |

Whichever is chosen, the request phases say whether it fits.
[Reading the phases](../howto/metrics.md#reading-the-phases) lists what a
high value in each means, and the
[scaling guide](../howto/scaling.md#watching-and-overriding) lists the
diagnoses Muru gives a worker group.

## Where the figures come from

The figures on this page are from the same machine and method as those of
[Benchmarking your own
application](benchmarking.md#where-the-figures-come-from): Linux on 8
cores, the servers on 6 of them and the load generators on 2, with Muru
0.1.0a50 under the daemon, gunicorn 27.0.1, uvicorn 0.56.0 with httptools,
and Granian 2.8.10 on CPython 3.15.3. The 14 byte responses, the peaks of
[requests that wait](#wsgi-with-requests-that-wait) and the comparison of
[asyncio and uvloop](#asyncio-or-uvloop) were measured with 5 cores for the
servers and 3 for the load generator, so that the load generator did not
hold the servers back. The 14 byte response over one connection was
measured with 4 workers, of which one connection keeps one at a time busy.
That page also says what the load generators were, what a visit is and
leaves out, and why none of the figures is from macOS.

Every ASGI server ran on uvloop 0.24.0 and was told to, Muru with its
`loop` setting and the others with `--loop uvloop`, except where asyncio is
named.

The comparison of servers running a [blocking
handler](#asgi-with-synchronous-code) and the views beside [long-lived
streams](#cpu-views-beside-long-lived-streams-measured) were sent as
visits. The measurements of Muru alone were sent over connections kept
open. Its edge places each request and not each connection, so this does
not tie requests to a busy worker as it can on the other servers.

The event streams were held open by a client written in Rust, on the load
generators' CPUs, which timed each event against the moment the server
said it was due. The servers were allowed 1,048,576 open files, as the
packaged systemd units allow the daemon, and Granian was given
`--backpressure 1024` where 2,000 streams were held, as its default of
256 connections a process does not take them.
