---
status: accepted
date: 2027-01-01
---

# ADR 0160: The edge times idle connections itself, by one rule for both protocols

## Context and problem statement

An HTTP/2 connection was kept until its client closed it (issue 156), since
hyper has no idle timeout for HTTP/2. For HTTP/1.1 hyper has one timer for
two things, the wait for the next request and the reading of its head, so
that a client slow with a head had what was left of the keep-alive timeout
and not its `header_read_timeout`. Connection pressure (issue 154) needs to
know of every connection how long it has been idle.

What is an idle connection, who times it, and has HTTP/2 a setting of its
own?

## Decision drivers

- One meaning of idle, for both protocols and for what is built on it.

- A client that has gone is the one most likely to leave an idle connection
  behind, and never answers anything.

- Nothing may be added to what an ordinary request costs.

## Considered options

For the timer:

- hyper's for HTTP/1.1, and one of the edge's for HTTP/2.

- One of the edge's for both.

For the setting:

- `keep_alive_timeout` and `keep_alive_timeout_proxy` for both protocols.

- `http2.idle_timeout` beside them, as section 4.18 had it.

## Decision outcome

**The edge times both.** A connection is active while a request is in
progress, from its arrival until the response body has been sent or dropped,
while a WebSocket is open on it, and over HTTP/1.1 while a head is arriving.
Anything else is idle. hyper's timer is off, and a head has
`header_read_timeout` from its first byte.

**A request sets no timer.** It notes when it ended. The connection's one
timer looks at that when it fires, and is set for the earliest time at which
anything can be due.

**A connection that was told to close is dropped after 5 seconds** with
nothing in progress and nothing sent. hyper sends GOAWAY with a PING and
closes when the PING is answered, which a client that has gone never does. A
drain goes by the same rule.

**HTTP/2 takes the settings there are.** Both had the same defaults in the
specification and nobody has asked for them to differ. nginx had a setting of
its own for HTTP/2 and gave it up. One can be added later without changing
anything.

### Consequences

- Good: hyper set its timer anew for each request on a connection, and that
  work is gone.

- Good: a drain no longer waits out its grace period for an HTTP/2 client
  that has gone.

- Bad: the head of a trusted proxy's request, which had
  `keep_alive_timeout_proxy`, has the shorter `header_read_timeout`.

- Bad: an HTTP/2 client that stops reading with the last piece of a response
  unsent is given up on once the connection has been idle for its timeout
  and 5 seconds.

## More information

- [Section 4.18](../design/04-edge.md) of the specification.

- Issues 156 and 154.
