---
status: superseded by ADR 0153
date: 2026-12-23
---

# ADR 0149: A worker tells the edge which thread a request is on, once it has been there a while

## Context and problem statement

An access record has the application thread that ran the request (issue
1408), which the edge learns from the response head. A request that is
stuck has no head, so the listing of the requests in flight and the
stream of them (section 11.12) could not say which thread it was on,
which is the request it matters most for (issue 510). Only the worker
knows.

## Decision drivers

- A program that keeps a table of the requests in flight must have the
  thread without asking for it, and with the same number as the record.

- A request that holds the GIL is the one to be told of, so nothing here
  may need the interpreter.

- A quick request, which is nearly every request, must cost nothing.

- A worker and an edge of different versions must work together.

## Considered options

- Ask the workers for their tables, for each batch of the stream.

- A frame for each request as a thread takes it.

- A timer for each request, and a frame when it fires.

- A frame for a request that has been on its thread for a while, from one
  look at a time over the requests in flight.

## Decision outcome

Chosen option: "a frame for a request that has been on its thread for a
while". The stream tells of a request from the age of 250 ms at the
earliest, so what is known by 200 to 225 ms is there for the first or the
second batch that has it.

- **THREAD carries the thread's index,** the one the response head has. It
  is sent to an edge whose HELLO says `threads`, as HOLD and TOTALS are to
  one that says it takes them.

- **A thread has the request from when it takes the job,** before it has
  the GIL. A request that waits for the GIL behind a stuck one is on its
  thread, and `debug stacks` and the count of busy threads say so too from
  now on.

- **The next look is when the oldest request comes due,** not at a fixed
  50 ms: at least 25 ms and at most 200 ms after the last. That is fewer
  looks under quick requests and an earlier frame for a slow one, and a
  worker with no request makes none.

- **The frame goes through the request's output channel,** under the lock
  of the worker's table, so that it cannot come after the DETACH of a
  request handed to the event loop.

- **A request on the event loop has no thread,** also when it began on
  one. Its record keeps the thread it began on, since that is about where
  it ran and not where it is.

- **What else only the worker knows is asked for,** by `--detail` alone,
  with the bookkeeping the worker answers without the interpreter.

### Consequences

- Good: the request that is stuck names its thread, for the daemon, a
  development run and `muructl serve`, with no request to a worker.

- Good: unknown is told apart from thread 0, by the field's presence.

- Bad: for the first fifth of a second the thread is not known, unless
  the response head has come.

- Bad: a worker looks at its table five times a second while it has
  requests, also when each is quick or has been told of.

- Bad: a request slower than 200 ms costs one frame more. Measured in a
  Linux virtual machine on regular CPython 3.15, with one worker, the CPU
  time of the whole server for each 300 ms request was 963 µs, against
  906 µs before the change, with both ranges overlapping. For a request
  that returns at once it was the same as before, 155 µs.

## More information

Sections 5.2, 5.5, 11.7 and 11.12, issues 510 and 1408, [ADR
0135](0135-the-worker-tells-the-edge-when-a-debugger-holds-a-request.md) for the first
frame an edge opts in to, and [ADR
0148](0148-a-request-filter-has-a-name-and-what-chooses-requests-takes-lists-of-them.md)
for the stream. Which request holds the event loop is left to issue 1304.
