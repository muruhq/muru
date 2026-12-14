# WSGI vs ASGI

A Python web application is written to one of two interfaces, and the
choice is among the first a project makes. This page says what each
model suits, how an application that does not fit its model shows it,
and how to run both in one application when neither fits all of it.

Neither model is the better one in general. They differ in what a
worker does while a request waits, and in where requests wait when a
worker is busy.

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
[Process models, threads and the GIL](how-it-works/process-models.md)
describes how each runs.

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
parallel.

## What suits ASGI

- **Many connections that mostly wait.** WebSockets, server-sent
  events, streaming responses and long polling. A waiting task costs a
  little memory and no thread, so one worker holds thousands.

- **Requests that fan out.** A handler that calls several services at
  once and gathers the answers does so on one task.

- **Applications that are async throughout.** An async framework with
  async drivers for its database and its clients, where nothing blocks
  the loop.

## The wrong fit, and how it shows

Each model fails in its own way when the application does not fit it.
Muru times every request through
[phases](howto/metrics.md#where-a-requests-time-goes), and each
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

It shows as the `loop` phase and the loop's lag rising while `queue`
stays near zero. `muructl scale status` names it as "CPU bound on the
event loop, with requests waiting on it".
[Requests waiting on the event loop](howto/scaling.md#requests-waiting-on-the-event-loop)
covers what to change: a lower `concurrency`, so that requests wait at
the edge for a worker that is free, and more processes.

### WSGI holding connections open

A WebSocket, an event stream or a long poll holds its thread for as
long as it is open. A worker of 4 threads serves 4 of them and nothing
else.

It shows as every thread busy with little CPU in use, and `queue`
rising. The diagnosis is "I/O bound with exhausted slots". More threads
put the limit off, and each thread costs memory.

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
requests on it go to that process however busy its pool is.

```{image} images/performance/sync-pool-p90.svg
:alt: 90th percentile response time for a blocking handler on a pool of threads, for Muru WSGI, Muru ASGI, Muru ASGI with concurrency 8, gunicorn, uvicorn, Granian WSGI and Granian ASGI at 50, 75 and 90 percent load
:width: 100%
```

The handler blocks, as a view waiting on a database does: for 20 ms in
every request ("even"), or for 10 ms in 98 requests of 100 and 500 ms
in the other 2 ("uneven"). Every server has 4 worker processes with 8
threads each for the handler:

| Server | Where the handler runs |
| --- | --- |
| Muru WSGI | on the worker's `threads`, set to 8 |
| Muru ASGI | through `asyncio.to_thread`, on `sync_threads`, set to 8 |
| Muru ASGI, `concurrency = 8` | the same, with each worker given at most 8 requests |
| gunicorn | on the 8 threads of a `gthread` worker |
| uvicorn | through `asyncio.to_thread`, on a pool of 8 threads the application sets |
| Granian WSGI | on its `--blocking-threads`, set to 8 |
| Granian ASGI | through `asyncio.to_thread`, on a pool of 8 threads the application sets |

All are sent the same request rates over 256 connections kept open:
730, 1,090 and 1,310 a second, which are a half, three quarters and
nine tenths of what Muru's WSGI workers served of the even handler when
driven without pause.

| Median / 90th / 95th percentile, ms | Muru WSGI | Muru ASGI | Muru ASGI, `concurrency = 8` | gunicorn | uvicorn | Granian WSGI | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Even, 50% load | 21 / 21 / 22 | 21 / 22 / 22 | 21 / 22 / 22 | 21 / 22 / 22 | 169 / 217 / 235 | 21 / 21 / 22 | 21 / 21 / 22 |
| Even, 75% load | 21 / 21 / 21 | 21 / 21 / 22 | 21 / 21 / 22 | 35 / 88 / 90 | 113 / 295 / 299 | 21 / 21 / 22 | 21 / 21 / 21 |
| Even, 90% load | 21 / 21 / 21 | 21 / 22 / 22 | 21 / 21 / 22 | 142 / 219 / 222 | 113 / 260 / 263 | 21 / 22 / 23 | 21 / 22 / 23 |
| Uneven, 50% load | 11 / 12 / 12 | 11 / 12 / 12 | 11 / 12 / 12 | 11 / 111 / 183 | 19 / 289 / 374 | 11 / 12 / 12 | 11 / 12 / 15 |
| Uneven, 75% load | 11 / 11 / 12 | 11 / 11 / 12 | 11 / 12 / 12 | 42 / 208 / 275 | 102 / 351 / 411 | 11 / 21 / 64 | 11 / 24 / 52 |
| Uneven, 90% load | 11 / 18 / 35 | 11 / 21 / 41 | 11 / 19 / 53 | 75 / 233 / 285 | 103 / 317 / 406 | 11 / 57 / 95 | 11 / 62 / 104 |

What the measurement shows:

- **Under Muru the three arrangements are alike.** A synchronous
  handler on the `sync_threads` pool of an ASGI worker was served as
  well as the same handler on WSGI threads, up to three quarters of
  capacity.

- **At nine tenths with uneven costs, `concurrency = 8` did not shorten
  the tail.** The 95th percentile was 35 to 53 ms for the three, and
  measured the same way under Muru's three commands, `muructl run`,
  `muructl serve` and the daemon, `concurrency = 8` had the longest of
  the three each time.

- **Granian served the handler nearly as well as Muru** up to three
  quarters of capacity. At nine tenths with uneven costs its 90th
  percentile was 57 to 62 ms against Muru's 18 to 21 ms. Its worker
  processes held the 256 connections in nearly equal shares, 46 to 79
  each.

- **gunicorn and uvicorn did not.** gunicorn from three quarters of
  capacity with even costs and from half with uneven ones, and uvicorn
  from half with either, had one request in ten wait several times its
  own length. Their processes held the connections unevenly: in one run
  125, 84, 30 and 17 for gunicorn and 165, 64, 21 and 6 for uvicorn, so
  one process had most of the requests and a quarter of the threads.

So the cost of a pool the server cannot see is real where connections
are not shared evenly among the processes, on a WSGI server as much as
an ASGI one, and small where they are. Each figure is the median of two
runs of 20 seconds.

In Muru's metrics, a full pool shows as
`muru_worker_sync_threads_busy` equal to `muru_worker_sync_threads`
while `queue` stays near zero.
[ASGI applications](howto/asgi.md#one-event-loop-per-worker) lists
which code runs on which threads.

### Where the waiting is, compared

The same handler, burning 1, 5 or 20 ms of Python, runs from a WSGI
application (4 worker processes of 4 threads) and an ASGI application
(4 worker processes). The wait is everything Muru measured the request
waiting for before and while it ran: the edge's queue, a thread, the
GIL and the event loop.

At half of each one's capacity, neither waits:

| 95th percentile at 50% of capacity | WSGI | ASGI |
| --- | --- | --- |
| Total wait, 1 ms handler | 0.05 ms | 0.10 ms |
| Total wait, 5 ms handler | 0.03 ms | 0.10 ms |
| Total wait, 20 ms handler | 0.07 ms | 0.10 ms |

Driven without pause by 32 connections, which is past capacity, both
wait, in different places:

| Median, past capacity | WSGI | ASGI |
| --- | --- | --- |
| Requests a second, 1, 5 and 20 ms handler | 3,620, 640 and 160 | 3,640, 640 and 160 |
| Total wait, 1, 5 and 20 ms handler | 7.5, 38 and 153 ms | 7.5, 38 and 174 ms |
| `queue` phase | 3.8, 24 and 122 ms | under 0.01 ms |
| `gil` phase | 3.2, 8.3 and 7.9 ms | 3.7, 7.3 and 7.5 ms |
| `loop` phase | | 2.9, 38 and 174 ms |

What the measurement shows:

- **WSGI's wait is in the edge's queue, and ASGI's on the workers'
  loops.** The edge's queue never held an ASGI request, at any load.

- **For a handler that computes, WSGI and ASGI served the same number
  of requests a second** from the same 4 processes.

- **Between half of capacity and capacity the waits swing.** At three
  quarters and nine tenths the 95th percentile ran from under a
  millisecond to hundreds of milliseconds from one measurement to the
  next, for both interfaces, and for ASGI the long ones were on the
  loop with the edge's queue empty.

The edge's queue is what the [autoscaler](howto/scaling.md) reads and
what is shared across workers, so the WSGI wait is the one that can be
seen and acted on from outside the workers.

## Is ASGI faster?

Not for each request on Muru or Granian, and the answer differs by
server. An ASGI request has more steps than a WSGI request: its task is
scheduled on the loop, and the request, the response head and each
piece of the body pass as messages through `receive` and `send`.

Measured with a handler that returns 14 bytes, from 4 worker processes:

| 14 byte response | Muru WSGI | Muru ASGI | Granian WSGI | Granian ASGI | gunicorn (WSGI) | uvicorn (ASGI) |
| --- | --- | --- | --- | --- | --- | --- |
| Mean response time, one connection back to back | 0.13 ms | 0.16 ms | 0.07 ms | 0.08 ms | 0.10 ms | 0.05 ms |
| CPU time for a request, back to back | 0.10 ms | 0.15 ms | 0.04 ms | 0.05 ms | 0.09 ms | 0.03 ms |
| Most requests a second, 64 connections | 59,300 | 55,400 | 246,000 | 223,800 | 23,900 | 277,100 |

On the two servers that serve both interfaces, an ASGI request took
about a quarter longer than a WSGI request. gunicorn and uvicorn are
different servers, and the difference between them is the servers', not
the interfaces'.

For a handler that computes, the difference is gone: the table
[above](#where-the-waiting-is-compared) has Muru's WSGI and ASGI
workers serving the same number of requests a second.

The cost of an ASGI request with no application rarely decides
anything, for the reason
[Performance](performance.md#when-that-cost-matters)
gives: it is hundredths of a millisecond, beside a handler's
milliseconds.

What ASGI gives is not speed for each request. It is the number of
requests a worker can hold while they wait. An application with ten
thousand open connections needs ASGI for them. An application whose
requests each take 30 ms of database and template work is no faster
for being async, and is slower if any of that work blocks the loop.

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
[Handing requests between WSGI and ASGI](howto/handoff.md) is the
guide.

### Mounts: by path, at the edge

A release can mount a WSGI application and an ASGI application at
different paths. The edge decides by the path which a request is for,
and counts it against that side's `threads` or `concurrency`.

Use it when the two parts are separate applications, or separate
enough to have their own paths. [Mounts](howto/mounts.md) is the
guide.

### Worker groups: processes of their own

A worker group gives some paths their own worker processes, with their
own `processes`, `threads` and `concurrency`. The paths that compute
can run in single-threaded processes while the rest share threaded
ones.

Use it when a part of the application needs different numbers, or must
not hold the rest back. [Worker groups](howto/worker-groups.md) is the
guide.

### `sync_threads`: synchronous code under ASGI

An application that is async with some synchronous views keeps them
on the `sync_threads` pool. Size the pool as `threads` would be sized
for the same views. Where nearly every request runs on the pool, a
`concurrency` near its size keeps a worker from holding more than it
can run, and the rest wait in the edge's queue, where the wait is seen
and the [autoscaler](howto/scaling.md) reads it.

Use it for an ASGI application with a small synchronous part.
[ASGI applications](howto/asgi.md#one-event-loop-per-worker) is the
guide.

## Choosing

| The application | Run it as | Start from |
| --- | --- | --- |
| Synchronous views against databases and services (most Django and Flask) | WSGI | `threads = 4`, and `processes` for the cores |
| Views that compute | WSGI, a process for each request at a time | `threads = 1`, more `processes`; or a free-threaded interpreter with more threads |
| Mostly synchronous, with WebSockets, streaming or a few async views | WSGI with handoff to ASGI | `handoff = "asgi"` |
| A synchronous application and an async one side by side | Mounts | a `[mounts.NAME]` table for each |
| Async throughout, many connections that wait | ASGI | the default `concurrency` |
| Async, with handlers that compute | ASGI with a low `concurrency`, or the computing paths in a worker group | `concurrency` of a few requests for each worker, more `processes` |
| Async, with a few synchronous views | ASGI | `sync_threads` sized for those views |
| Async framework, mostly synchronous views | ASGI | `sync_threads` sized as `threads` would be, and `concurrency` near it |

Whichever is chosen, the request phases say whether it fits.
[Reading the phases](howto/metrics.md#reading-the-phases) lists what a
high value in each means, and the
[scaling guide](howto/scaling.md#watching-and-overriding) lists the
diagnoses Muru gives a worker group.

## Where the figures come from

The figures on this page are from the same machine, versions and
method as those of
[Performance](performance.md#where-the-figures-come-from): a Linux
virtual machine of 8 CPUs, the servers on 6 of them and the load
generator on 2, with Muru 0.1.0a47 under the daemon, gunicorn 27.0.1,
uvicorn 0.56.0 with uvloop and httptools, and Granian 2.8.10 on CPython
3.15.3. That page also says why none of them is from macOS.
