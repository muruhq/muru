---
status: accepted
date: 2026-12-27
---

# ADR 0155: The link wakes the event loop through a descriptor it watches, without the GIL

## Context and problem statement

When a message arrived for an ASGI request whose application waited in
`receive()`, or room for one that waited in `send()`, a thread of the
worker's link took the GIL and scheduled the future's completion with
`call_soon_threadsafe` (section 6.6). While another thread kept the GIL in
a call into C, that link thread waited, and the rest of the link could stop
with it (issue 1488). The message had left the request's inbox by then, so
one for a `receive()` that had been cancelled was lost (issue 1489).

## Decision drivers

- Nothing on the link waits for the interpreter.

- No message is lost, whatever the application cancels.

- No more CPU for a message than before.

## Considered options

- Hand the runtime's other tasks to another thread for each wait, with
  `block_in_place`.

- A thread of its own that takes the GIL and schedules the completions.

- A queue in Rust, and a descriptor that the event loop watches.

## Decision outcome

Chosen option: the queue and the descriptor. The link puts a wake in the
queue, and writes to a socket pair when the queue was empty. The loop
watches the other end with `add_reader`, takes the whole queue and runs
each wake with the GIL it already has. A message stays in the request's
inbox until a wake, or the next `receive()`, takes it for a future that
still waits.

**A wake is no longer a wait for the GIL.** This amends ADR 0139.
`gil_wait_us`, `gil_waits` and `muru_gil_wait_seconds` counted the link
thread's wait at each wake of an ASGI task. There is none now, so they count
one wait for a request, as it starts, for ASGI as for WSGI. `loop_held_us`
runs from the wake being put in the queue to the loop running it, so it
holds the loop's own wait for the GIL.

### Consequences

- Good: a call that keeps the GIL leaves the link running, so a worker goes
  on saying how far its requests have got.

- Good: with nothing to wait for, one link thread serves every worker
  (issue 1486).

- Good: several messages cost one wakeup. A WebSocket echo over 200
  connections used 25 µs of worker CPU a message where it was 31, and 26
  where it was 46 on a free-threaded build. `block_in_place` took 45, with
  the GIL.

- Bad: contention for the GIL between an ASGI request's messages shows as
  time waiting for the event loop, and no longer apart from it.

- Bad: the event loop has to support `add_reader`, as asyncio's on Unix,
  uvloop's and rloop's do. A worker checks as it makes the loop, and a
  release whose event loop policy makes one that does not fails to start,
  with a message that names the loop, where its requests would have waited
  for ever.

## More information

Issues 1486, 1488 and 1489. Sections 5.2, 5.3, 6.4, 6.6 and 11.1 of the
specification.
