---
status: superseded in part by ADR 0136
date: 2026-12-10
---

# ADR 0135: The worker tells the edge when a debugger holds a request

## Context and problem statement

`breakpoint()` in a worker waits for `muructl debug attach` and takes
its request out of the soft and hard timeouts (section 11.7). The edge
was told nothing. It fixes the request deadline when it dispatches a
request and answers 504 when the response head has not come by then, so
a request waiting at `breakpoint(timeout=300)` was answered 504 at the
default deadline of 60 seconds, and so was one whose session had
attached in time and was still stepping. No debugging session longer
than the deadline could answer its request, while the
`debug.breakpoint` line promised the whole wait. A detour avoids it
with a deadline of its own; a run, a serve and a daemon's releases did
not. Sections 5.5 and 7.6; issue 1276.

## Decision drivers

- A person at a breakpoint is not the application being slow, wherever
  `muructl debug attach` works. The soft and hard timeouts already
  follow that rule.

- The deadline stays what it is for every other request, under a run
  as under the daemon.

- An edge and a worker of different versions must still work together
  (section 5.8).

## Considered options

- The worker tells the edge a request is held and let go, and the edge
  stops the deadline's clock meanwhile.

- The same, honoured only in development mode.

- Cap the breakpoint's wait at what is left of the deadline, and say
  so.

- No deadline under `muructl run`, as for a detour.

## Decision outcome

Chosen option: "the worker tells the edge a request is held and let
go", because it is right in every mode and for the time spent in a
session, not only the wait.

- **A frame of its own.** HOLD, kind 15, worker to edge, with the
  message `Hold { held }`. It is sent on the request's connection
  before the response head: with `held` set when `breakpoint()` stops
  a request that has a thread of its own, and with it clear when the
  wait ends with nobody attached or the session that took the
  breakpoint ends.

- **The edge stops the clock.** Its wait for the response head has no
  deadline while the request is held. When it is let go, the time it
  was held is added to the deadline. The deadline in the request head
  is not sent again: the worker does not enforce it, the
  `request.past_deadline` event already leaves out a request taken out
  of the timeouts, and the `muru.request_deadline` the application
  reads stays the one the request arrived with.

- **Negotiated in HELLO.** The edge sets `holds` in its HELLO, and a
  worker sends the frame only to an edge that did. An edge that does
  not know the frame would take it for a fault, and is never sent one;
  a worker that does not know it sends none. The protocol's version is
  not changed, since both are additive.

- **Only before the head.** The deadline bounds the wait for the
  response head, so once the head has gone the worker sends no HOLD.

- **A request on the event loop is not held.** It has no thread of its
  own to find it by, and `breakpoint()` there holds the loop and every
  request on it. Its timeouts and deadline run on, and the
  `debug.breakpoint` line says so.

- **Bounded by the worker.** A hold lasts as long as the breakpoint's
  timeout and then the session's limits: an hour in all, ten minutes
  without a line.

### Consequences

- Good: a session of any length answers its request, and the line a
  developer reads is true.

- Good: the same under `muructl run`, `muructl serve` and the daemon,
  with nothing to set.

- Bad: an application can keep a request past the deadline, a cap on
  it included, by calling `breakpoint()` with a long timeout where
  nothing attaches. It could already keep its thread past the hard
  timeout the same way; the client's connection is now kept too.

- Bad: a breakpoint in code that streams a response body, after the
  head, is still under the response idle timeout.

## More information

Sections 5.2, 5.5, 7.6 and 11.7. Issue 1276, with issue 1280 for the
hint on the 504. [ADR 0075](0075-a-detour-is-a-release-a-development-process-holds-open.md)
for the detour's own deadline.

That the worker sends HOLD only before the response head, and that a
breakpoint after the head is still under the response idle timeout, are
superseded by
[ADR 0136](0136-a-held-request-stops-the-response-idle-timeout-too.md):
the frame is sent until the response ends, and the edge stops the idle
timeout as well. The rest of the decision stands.
