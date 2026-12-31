---
status: accepted
date: 2026-12-30
---

# ADR 0158: A request whose client left keeps its place, and is logged as 499

## Context and problem statement

A client may close its connection before it has a response: a visitor who
gives up, or a proxy whose own timeout is shorter. Section 5.5 of the
specification has the edge send ABORT and read the rest of the response.
The edge instead closed the worker's connection and gave the request's slot
back at once, though a thread was still running it (issue 1510). In an
overload it then sent the whole queue into the worker, one abandoned request
after another, where the queue timeout does not apply. Of 1,500 requests at
three times the capacity whose clients gave up after two seconds, all 1,500
ran, 1,347 of them for nobody. The access log had the 148 that were answered
and nothing of the others (issue 1511).

What does a request hold once its client has gone, and what is recorded of
it?

## Decision drivers

- A slot says that a thread or a task is busy. Admission, the choice of a
  worker, scaling and the metrics all rest on it.

- Work for a client that has gone is waste, and in an overload it is what
  keeps the overload going.

- An application whose users give up must not look healthy.

- A visitor who closes a tab is not a fault of the application.

## Considered options

For the slot:

- Give it back as the client leaves, as before.

- Hold it until the worker ends the request.

- Hold it, with a limit after which it is given back whatever the worker
  does.

For the record:

- None, as before.

- The status 499, as nginx logs it.

- A status of 0 or none at all, as Envoy does, with a reason.

- A 5xx status, such as 503.

## Decision outcome

**The slot is held until the worker ends the request**, and so is that of a
request the edge answered 504 for its deadline, whose thread is as busy. A
limit would bring the fault back for the slowest requests, which are the
ones that are abandoned. What bounds a request that never ends is the hard
timeout, which replaces the worker, as it does when the client stays.

**A worker does not start a request that was given up before its turn.** The
edge keeps such requests to few under WSGI, where a slot is a thread, but an
event loop has up to its `concurrency` of them at once.

**The record is 499 with the reason `client_gone`.** The number is known
from nginx, needs no special case where a status is read, and is in the 4xx
class, which no error rate of Muru's counts. The time waited in the queue
and in the application are those until the client left. A client that leaves
in the middle of the response keeps the application's status, as it does
with nginx.

### Consequences

- Good: of the 1,500 requests above about 590 run, under WSGI and ASGI
  alike, 20 to 45 of them for clients that had gone before they began, and
  the last begins 12 seconds after the first rather than 30.

- Good: `muru_slots_busy`, `muru_queue_depth` and the scaling they drive see
  the load as it is.

- Bad: an application that takes far longer than its clients wait has fewer
  places free than it seemed to, and answers 503 once the queue timeout has
  passed where it used to take a request and be late with it. The work was
  the same.

- Bad: an ASGI application that takes no notice of `http.disconnect` in an
  endless response keeps its place until its worker is replaced. It did
  before as well, once the response had begun.

## More information

- [Section 5.5](../design/05-worker-protocol.md) and
  [section 11.2](../design/11-observability.md) of the specification.

- Issues 1510, 1511 and 1512. A limit on how many requests may wait is
  [ADR 0159](0159-a-limit-on-the-requests-that-wait-for-a-worker.md).
