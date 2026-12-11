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
its own worker's backlog while another worker sits idle.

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
sized by `sync_threads`, 8 unless set.

The pool is then the worker's real capacity for those requests, and it
is inside the worker. The edge counts an ASGI worker's requests against
`concurrency`, not against the pool. A worker whose pool is full is
still given requests, and they wait in that worker for a thread, even
while another worker has threads free. The same holds for any server
whose workers take on ASGI requests without regard to their thread
pool.

It shows as `muru_worker_sync_threads_busy` equal to
`muru_worker_sync_threads` on some workers, while `queue` stays near
zero. [ASGI applications](howto/asgi.md#one-event-loop-per-worker)
lists which code runs on which threads.

```{admonition} Placeholder: chart
:class: note

**Shows:** response time (median, 95th and 99th percentile) for a
synchronous handler of uneven cost (most requests fast, a few slow),
at 50%, 75% and 90% of capacity, with the same processes and the same
number of threads serving synchronous code, for:

1. Muru WSGI, the handler on `threads`;
2. Muru ASGI, the handler on `sync_threads`, with the default
   `concurrency`;
3. Muru ASGI, with `concurrency` set near `sync_threads`;
4. an ASGI server whose workers accept connections themselves, the
   handler on its thread pool.

Beside it, for each worker, the busy threads and the requests in
flight.

**Reader takes away:** whether requests wait in one worker while
another has threads free, and what it does to the tail.

**Needs:** a suite in the benchmark harness. This section, and the
case for leading with handoff below, stand or fall with what it shows.
```

### Where the waiting is, compared

```{admonition} Placeholder: chart
:class: note

**Shows:** how long requests waited before the application was called
(median and 95th percentile), for WSGI and ASGI on the same processes,
as the handler's CPU time grows (0, 1, 5 and 20 ms), at 50%, 75% and
90% of capacity. Split by where the wait was: the edge's `queue`, and
the `gil` and `loop` phases inside the worker.

**Reader takes away:** the two models wait similar amounts near
capacity. What differs is where: WSGI at the edge, shared across the
workers, and ASGI on each worker's own loop.

**Needs:** a sweep of load levels added to the handler-time suite of
the benchmark harness, with the request phases recorded.
```

## Is ASGI faster?

Not for each request. An ASGI request costs a server more than a WSGI
request: its task is scheduled on the loop, and the request, the
response head and each piece of the body pass as messages through
`receive` and `send`. With a handler that does nothing, a server
completes fewer ASGI requests a second than WSGI requests.

```{admonition} Placeholder: table
:class: note

**Shows:** for a hello-world handler, the time from the client sending
to the application being called, and the peak requests a second, for
WSGI and for ASGI, on Muru and on one other server that serves both.

**Each figure names:** the versions, the machine, and a link to the
result it came from.

**Needs:** a rerun of the hello-world suite on the current release.
```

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
Moving all of it to ASGI puts its synchronous views on a thread pool
the edge cannot see, as [above](#asgi-with-synchronous-code).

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

An application that is async with a few synchronous views keeps them
on the `sync_threads` pool. Size the pool for those views, and where
most requests run on it, set `concurrency` near it, so that the edge
gives a worker no more than it can run.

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
| Async framework, mostly synchronous views | ASGI with `concurrency` near `sync_threads`, or WSGI with handoff | `concurrency` and `sync_threads` set together |

Whichever is chosen, the request phases say whether it fits.
[Reading the phases](howto/metrics.md#reading-the-phases) lists what a
high value in each means, and the
[scaling guide](howto/scaling.md#watching-and-overriding) lists the
diagnoses Muru gives a worker group.
