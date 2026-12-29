---
status: accepted
date: 2026-12-29
---

# ADR 0156: One thread of the worker starts ASGI requests

## Context and problem statement

Starting an ASGI request builds its scope and schedules its task on the
event loop, which takes the GIL. The link cannot wait for that (issue 842),
so each request was started on a thread of tokio's blocking pool, which
took the GIL, built the scope and called `call_soon_threadsafe`. For a
request with a quick handler that was the largest part of the worker's CPU
time: 30 µs of 71 with uvloop and 67 of 118 with asyncio (issue 1503).

About 25 threads in each worker took turns, each woken for one request and
each waiting for the GIL with the others and the event loop. None kept a
Python thread state, so every request made one and destroyed it.

## Decision drivers

- Nothing on the link waits for the interpreter, and a request is given up
  at once while another thread keeps the GIL.

- The stretches of a request before its application, and the worker's
  waits for the GIL, go on meaning what they do: the metrics, the scaling
  diagnosis and the request records use them.

- Less CPU for a request.

## Considered options

- Keep tokio's blocking pool.

- Put the start in the queue of ADR 0155, so that the event loop builds the
  scope itself.

- One thread for each worker, which keeps its Python thread state and starts
  all the requests that have gathered each time it has the GIL.

## Decision outcome

Chosen option: one thread, `muru-start`, in each worker that has an event
loop. The link puts a request in its queue. The thread starts up to 16
each time it has the GIL, puts them in the loop's queue together, lets go
of the GIL, and then answers their tasks on the link.

Building the scope on the loop used less CPU still, for 5 to 7% more
requests a second. But the loop takes the GIL inside asyncio or uvloop,
where Muru cannot time it, so an ASGI worker would no longer say how long it
waits for the GIL, which is how contention with the application's other
threads is found.

**What the stretches mean.** `pickup` ends as the thread is there for the
request: at once for one that comes while it sleeps or already waits for
the GIL, and otherwise when it has started those before it. `gil` is its
wait from then. `prepare` includes the requests started with it, and `loop`
runs from its scope being built to its task running, as before.

### Consequences

- Good: on the machine of the benchmarks, with 64 connections and 4
  workers, a hello world went from 37,900 to 50,000 requests a second with
  uvloop, from 27,000 to 48,300 with asyncio, and from 17,900 to 44,700 with
  asyncio on a free-threaded build. The worker's CPU time for a request went
  from 71 to 40 µs with uvloop and from 117 to 44 µs with asyncio.

- Good: a worker has about 25 threads fewer once it has been busy, and uses
  about 1 MB less memory.

- Bad: scopes are built one at a time on a free-threaded build too. A scope
  takes about 5 µs, far less than the event loop needs for the request.

- Bad: the thread's requests wait for one another, up to 16 of them, while it
  has the GIL.

## More information

Issues 842 and 1503. ADR 0022 made the same choice for WSGI requests.
Sections 5.3, 6.4 and 6.6 of the specification.
