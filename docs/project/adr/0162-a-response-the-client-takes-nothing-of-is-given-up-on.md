---
status: accepted
date: 2027-01-02
---

# ADR 0162: A response the client takes nothing of is given up on

## Context and problem statement

A client that stopped reading a large response kept its place in the worker
for as long as it stayed connected (issue 1555). Section 4.6 said that this
could not happen, since the edge would hold whole responses
(`buffer_response`), which was never built. `response_idle_timeout` bounded
only the worker's side, `request_deadline` ends with the head of the
response, and the hard timeout, which is off by default, replaces the whole
worker.

What bounds a response that its client does not take?

## Decision drivers

- A client must not hold a place in a worker for as long as it likes.

- A client on a slow line must get all of its response, however long that
  takes, and a quiet event stream must be left alone.

- Nothing may be added to what an ordinary request costs, in time or memory.

## Considered options

For what bounds it:

- A time without progress.

- A least rate for the whole response.

- Whole responses held at the edge, in memory or on disk.

For the setting:

- `response_idle_timeout`, for both sides of a response.

- A setting of its own.

## Decision outcome

**A time without progress.** A response of which the client takes nothing for
the time, while there is some of it to take, is given up on. Any progress
starts the time again. nginx's `send_timeout` is the same rule with the same
60 seconds.

**`response_idle_timeout` is for both sides.** It already said how long a
response may stand still, and applies per release, rule, mount and cap. Who
is to blame for the pause makes no difference to the place that is held.

**Over HTTP/1.x the connection is dropped, over HTTP/2 the one response.** An
HTTP/1.x response cut short can only be told by the end of its connection.
Over HTTP/2 a client can hold back one stream and take the others.

**The connection's one timer does it** (ADR 0160), and sees progress in the
edge's writes and in the bytes the system still holds for the client. Without
the second, a slow client would look like one that had stopped, since a socket
takes megabytes before the edge can write again.

A least rate cuts off clients whose line is slow, which is what it is for, and
no rate is right for all. Holding whole responses costs memory or disk for
each slow client and still needs a bound for those that do not fit. It can be
added later: this is the bound it would need.

### Consequences

- Good: a client that stops reading holds a place for the timeout and one look
  of the timer at most, 80 seconds with the defaults.

- Good: the settings there are cover it, and an ordinary response sets no
  timer.

- Bad: a download or a player that is paused for longer than the timeout is cut
  off, and has to ask for the rest. An application that serves such clients
  can ask for a longer timeout for those paths.

- Bad: a client that takes a little within each timeout can still hold a place
  for long. The hard timeout bounds that, where it is set.

- Bad: over HTTP/2 hyper tells the client only once it makes room for more of
  the response. The place is free by then.

## More information

Section 4.6 and section 4.18 of the specification, issue 1555, and issue 1554
for how much of a response the worker and the edge hold. `buffer_body` and
`buffer_response` are taken out of the specification, since neither exists.
