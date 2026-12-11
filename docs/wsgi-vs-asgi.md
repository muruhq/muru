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
:alt: 90th percentile response time for a blocking handler on a pool of threads, for Muru WSGI, Muru ASGI, Muru ASGI with concurrency 8, gunicorn and uvicorn at 50, 75 and 90 percent load
:width: 100%
```

The handler blocks, as a view waiting on a database does: for 20 ms in
every request, or for 10 ms in 98 requests of 100 and 500 ms in the
other 2. Each server has 4 processes with 8 threads for the handler:
`threads` for Muru's WSGI workers and gunicorn, `sync_threads` for
Muru's ASGI workers, and a pool of 8 for uvicorn, with the handler
called through `asyncio.to_thread`. All are sent the same request
rates, over 256 connections kept open: 675, 1,010 and 1,215 a second,
which are a half, three quarters and nine tenths of the 1,350 a second
that 32 threads serve of this handler.

| Median / 90th / 95th percentile, ms | Muru WSGI | Muru ASGI | Muru ASGI, `concurrency = 8` | gunicorn | uvicorn |
| --- | --- | --- | --- | --- | --- |
| Even, 50% load | 23 / 25 / 26 | 23 / 26 / 26 | 24 / 26 / 26 | 26 / 35 / 38 | 24 / 26 / 28 |
| Even, 75% load | 23 / 25 / 26 | 23 / 26 / 26 | 23 / 25 / 26 | 26 / 188 / 190 | 252 / 416 / 420 |
| Even, 90% load | 23 / 25 / 26 | 23 / 26 / 26 | 23 / 25 / 26 | 47 / 182 / 186 | 210 / 281 / 285 |
| Uneven, 50% load | 12 / 13 / 14 | 13 / 14 / 15 | 12 / 13 / 14 | 13 / 34 / 97 | 13 / 137 / 210 |
| Uneven, 75% load | 12 / 13 / 14 | 12 / 14 / 15 | 12 / 13 / 14 | 17 / 170 / 227 | 80 / 259 / 331 |
| Uneven, 90% load | 12 / 17 / 33 | 12 / 15 / 19 | 12 / 14 / 25 | 37 / 204 / 266 | 97 / 236 / 305 |

What the measurement shows:

- **Under Muru the three arrangements are alike.** A synchronous
  handler on the `sync_threads` pool of an ASGI worker was served as
  well as the same handler on WSGI threads, at every load. Sampled each
  second at 90% load, the workers' requests in flight differed by one
  or two between the busiest and the idlest.

- **Lowering `concurrency` to the size of the pool made no difference
  that this measurement can show.** It does bound what a worker holds:
  with the default, one worker held 15 requests for its 8 threads at
  one sample, and with `concurrency = 8` never more than 8.

- **On the two servers whose workers accept connections themselves,
  one request in ten waited ten times its own length or more from
  three quarters of capacity,** with the same number of threads. That
  is so for the WSGI server as well as the ASGI one, so it comes from
  how requests reach a worker and not from the interface.

Each cell is one run of 30 seconds. The 256 connections stayed open
for a run, so each was served by one process of gunicorn or uvicorn
throughout, as connections kept open by a proxy in front of them would
be.

In Muru's metrics, a full pool shows as
`muru_worker_sync_threads_busy` equal to `muru_worker_sync_threads`
while `queue` stays near zero.
[ASGI applications](howto/asgi.md#one-event-loop-per-worker) lists
which code runs on which threads.

### Where the waiting is, compared

```{image} images/performance/wait-by-interface.svg
:alt: Time a request waited, 95th percentile, for WSGI and ASGI by the handler's CPU time, at 50, 75 and 90 percent of capacity
:width: 100%
```

The same handler, burning 1, 5 or 20 ms of Python, runs from a WSGI
application (4 processes of 4 threads) and an ASGI application (4
processes), each at a half, three quarters and nine tenths of its own
measured capacity. The wait is everything Muru measured the request
waiting for: the edge's queue, a thread, the GIL and the event loop.

| 95th percentile, at 90% of capacity | WSGI | ASGI |
| --- | --- | --- |
| Total wait, 1 ms handler | 2.3 ms | 59 ms |
| Total wait, 5 ms handler | 6.0 ms | 4.9 ms |
| Total wait, 20 ms handler | 8.5 ms | 21 ms |
| `queue` phase, any handler | under 0.01 ms | under 0.01 ms |
| `gil` phase, 1, 5 and 20 ms handler | 2.3, 6.0 and 8.5 ms | 8.9, 4.8 and 8.8 ms |
| `loop` phase, 1, 5 and 20 ms handler | | 47, 0.1 and 15 ms |

What the measurement shows:

- **At a half and three quarters of capacity neither waits.** The 95th
  percentile is a tenth of a millisecond or less for handlers of 5 ms
  and more, and under 2 ms for the 1 ms handler at three quarters.

- **At nine tenths, WSGI waits for the GIL.** With 4 threads in each of
  4 processes, a thread is free for nearly every request, so the edge's
  queue stays empty. Only one thread of a process runs Python at a
  time, and a request waits for its turn.

- **At nine tenths, ASGI waits on the loop as well,** and for the
  shortest handler much longer: up to 62 requests were waiting on one
  worker's loop at once.

- **Driven past capacity the two wait about as long, in different
  places.** With the 1 ms handler and 32 connections sending without
  pause, the median WSGI request waited 6.1 ms in the edge's queue, and
  the median ASGI request 4.5 ms on its worker's loop with the edge's
  queue empty.

The edge's queue is what the [autoscaler](howto/scaling.md) reads and
what is shared across workers, so the WSGI wait past capacity is the
one that can be seen and acted on from outside the workers.

## Is ASGI faster?

Not for each request. An ASGI request costs a server more than a WSGI
request: its task is scheduled on the loop, and the request, the
response head and each piece of the body pass as messages through
`receive` and `send`. With a handler that does nothing, a server
completes fewer ASGI requests a second than WSGI requests.

Measured with a handler that returns 14 bytes, from 4 processes:

| | Muru WSGI | Muru ASGI | Granian WSGI | Granian ASGI |
| --- | --- | --- | --- | --- |
| Mean response time, one connection back to back | 0.070 ms | 0.105 ms | 0.045 ms | 0.066 ms |
| CPU time for a request, back to back | 0.059 ms | 0.085 ms | 0.026 ms | 0.035 ms |
| Most requests a second, 32 connections | 65,000 | 50,000 | | |

On both servers an ASGI request took about half as long again as a
WSGI request. The peak was measured for Muru alone.

That difference rarely decides anything, for the reason
[Performance and benchmarks](performance.md#when-that-cost-matters)
gives: it is tens of microseconds, beside a handler's milliseconds.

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
can run, and the rest wait in the edge's queue, where the wait is seen.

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
[Performance and benchmarks](performance.md#where-the-figures-come-from),
with the same limits: one Mac mini M4, with the load generator on it.
The waits by interface are from the `share` suite (run
`20261210T211824Z`), the hello-world figures from the `idle` suite (run
`20261210T214846Z`) and the `interfaces` suite (run
`20261210T221218Z`). The blocking handler on a pool of threads was
measured for this page, on Muru 0.1.0a46, gunicorn 26.2.0 and uvicorn
0.54.0.
