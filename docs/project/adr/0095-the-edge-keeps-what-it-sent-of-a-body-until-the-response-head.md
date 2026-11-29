---
status: accepted
date: 2026-11-29
---

# ADR 0095: The edge keeps what it sent of a body until the response head

## Context and problem statement

A worker that is stopping answers a request it did not start with
STOPPING (ADR 0089), and the edge sends that request once more on a new
connection when all of it is still at the edge (section 4.8). A request
whose body the edge passes on as it arrives, which is one with a
Content-Length that is not received into stored uploads, is no longer
all at the edge once the pump has written part of it, so it was answered
502 `worker_unavailable`. A gRPC call was answered UNAVAILABLE, both
when the worker answered STOPPING and when the call's head could not be
written to a connection the worker had closed (issue 993). How can these
be sent again, and how much does it cost?

## Decision drivers

- No request fails because a worker was replaced in order, with a
  daemon or without.

- A request a worker has started is never sent again (ADR 0032).
  STOPPING says the worker started nothing, whatever it read.

- What the edge holds per request stays bounded.

- No new worker protocol for a case this rare.

## Considered options

- The edge keeps what it has written of a body, up to a fixed limit,
  until the response head arrives, and sends the request again with it.

- The worker hands back what it received on a connection it is
  closing.

- The edge buffers every body with a Content-Length before it sends the
  request, as it already does one with no declared length.

## Decision outcome

Chosen option: "The edge keeps what it has written of a body, up to a
fixed limit", because it needs nothing of the worker, and costs memory
only for the bodies in flight, only until their response head.

- The body pump keeps a copy of each BODY payload, and for a gRPC call
  each MESSAGE, before it writes it, so a write that fails as the worker
  closes keeps what it was writing. The response head arriving drops the
  copy, since from then on the request is never sent again.

- When STOPPING arrives in place of the head, the edge stops the pump,
  which leaves what it has not read of the client's body (and a gRPC
  call's decoder, holding part of a message), and sends the request
  again: the head, what was written, then the rest as it arrives.

- The limit is 1 MiB, the same as the amount of an unread body the edge
  reads and drops to keep a client connection open. A body passed on as
  it arrives flows only to a worker that holds a slot for it, so what is
  kept is at most 1 MiB for each request a worker has taken and not yet
  answered, which the workers' threads and concurrency bound. It covers
  form posts, JSON bodies and the messages of a unary or short
  client-streaming gRPC call, whose messages are rarely more than a few
  kilobytes. A body past 1 MiB is no longer kept, and a request for it
  that a stopping worker did not start is answered 502
  `worker_unavailable`, a gRPC call UNAVAILABLE, as before.

- A gRPC call whose head cannot be written, the worker having closed
  the connection, is sent once more as an HTTP request is (section 4.8).

The worker handing back what it read was not chosen: it needs a new
frame, and a body the worker had not read stays in the socket, so the
edge would need both. Buffering every body first holds a worker slot
free while the body arrives, which is better for slow clients, but
delays every upload with a declared length to save a request in a
moment that happens a few times in tens of thousands, and holds the
whole body up to `max_body_size`.

### Consequences

- Good: under the load that showed issue 986 (two clients sending GET
  and two sending POST with a 4 KiB body to a release of two workers
  each replaced every 300 requests, with the daemon stopped), 3 of 42,441
  POST requests failed with 502 over five runs before, and none of
  70,382 over eight runs after. With two clients making unary calls and
  two making client-streaming calls of two messages in the same setup,
  61 of 129,600 calls failed with UNAVAILABLE over five runs before, all
  where the head could not be written, and none of 123,610 after.

- Good: a request whose client waits for 100 Continue is covered too:
  the pump, still waiting, leaves the body unread.

- Bad: up to 1 MiB more memory for each request in flight with a body
  passed on as it arrives, until its response head.

- Bad: a body past 1 MiB, or a client-streaming call that sends more
  than that before the worker answers, still fails in that moment.

## More information

Sections 4.8, 5.3 and 6.13 of the specification. Issues 986 and 993.
ADR 0032 (a request a worker has read is never sent again) and ADR 0089
(a stopping worker says so on each link connection).
