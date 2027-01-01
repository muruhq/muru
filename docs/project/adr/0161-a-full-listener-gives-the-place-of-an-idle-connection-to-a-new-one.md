---
status: accepted
date: 2027-01-01
---

# ADR 0161: A full listener gives the place of an idle connection to a new one

## Context and problem statement

A listener with `max_connections` open answered every further client 503,
however many of its connections had nothing on them. With a limit of 1024
and some 2,200 visitors whose browsers kept connections open, 44% of
requests were refused while the workers were at half load. Three silent
connections were enough to fill a limit of three.

Section 4.18 of the specification says that idle connections make room, in
outline (issue 154). How is the one to close found, what may be closed, and
which of it is a setting?

## Decision drivers

- No visitor is refused for the sake of a connection nobody is using.

- No response is cut off, and no client can have the connections of others
  closed by opening many of its own.

- A request on a listener that is not full pays nothing for it.

## Considered options

For finding the longest idle:

- A list kept in the order in which connections became idle.

- A time noted by each connection, looked through when it is needed.

For a connection that has sent nothing yet:

- Never close it to make room, as a drain does not.

- Close it once it has been silent for 2 seconds.

For the values (80% of the limit, 2 seconds, and a reserve of 1%):

- Settings, as Appendix C of the specification listed them.

- Fixed.

## Decision outcome

**Each connection notes when it became idle**, which [ADR
0160](0160-the-edge-times-idle-connections-itself-by-one-rule-for-both-protocols.md)
has it do already, and the edge looks through them at the limit only. It
takes the oldest of them in a batch and uses that up before it looks again.
A list in order takes a lock twice for every request of every connection.

**The client's share is looked at before the listener's limit**, where it was
the other way about.

**A silent connection can go after 2 seconds.** Otherwise anyone can fill a
limit for as long as the keep-alive timeout at a time, with connections that
cost nothing to open. A browser's spare connections close without harm.

**The new connection has the place at once** and the old one closes behind
it. Over HTTP/2 that takes a round trip, and making a new client wait for
that of another would let the slowest decide. The excess is held to the
overload reserve.

**Trusted proxies keep their idle timeout**, and lose a place only when no
other connection is idle. Were theirs to shrink below the proxy's own, the
proxy would send requests on connections that are being closed.

**The values are fixed.** An operator who wants a different result changes
`max_connections` or `keep_alive_timeout`. [ADR
0159](0159-a-limit-on-the-requests-that-wait-for-a-worker.md) took the same
line. They can become settings later without changing anything.

**There is no `muru_edge_overload_total`.** `muru_connections_refused_total`
has counted overload answers and paused accepting since it was added, by
reason.

### Consequences

- Good: a 503 `edge_overloaded` means that every connection is in use.

- Bad: a client can send a request on a connection as it is closed to make
  room. Browsers and HTTP libraries send it again on a new one, as they do
  when a keep-alive timeout runs out at the wrong moment.

- Bad: for a moment the edge can hold 1% more than `max_connections`.

- Bad: a proxy that is not listed as trusted has its idle connections closed
  sooner than the proxy expects when the listener is nearly full.

## More information

- [Section 4.18](../design/04-edge.md) of the specification.

- Issues 154, 156 and 1536.
