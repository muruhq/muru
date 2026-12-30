---
status: accepted
date: 2026-12-30
---

# ADR 0159: A limit on the requests that wait for a worker

## Context and problem statement

When more requests arrive than the workers answer, the rest wait in the
edge, each with about 44 KB of its memory, or 57 KB over TLS. Nothing
limited how many did. The queue timeout bounds how long each waits, and
`max_connections` bounds connections, which may be idle and over HTTP/2 may
carry 128 requests each. In a container with a memory limit an overload
could so use up the headroom that muructl and the edge are left, and the
memory guard would then replace workers for memory that the edge held (issue
1509).

A long queue is also a poor service. In an overload that lasts, every
request waits for nearly the whole queue timeout, so clients that give up
sooner get nothing, while the workers' time goes to requests that were
nearly too late. A number of requests bounds that only for whoever knows how
fast the workers are: 1,000 are a wait of a third of a second for one
application and of ten seconds for another.

How is the queue limited, by whom, and what is said to a request that is
not let in? Sections 4.5, 4.18 and 7.6 of the specification are concerned.

## Decision drivers

- A small container has to survive an overload with the default.

- A request that can be served is never refused, and one that need not wait
  pays nothing for the limit.

- A burst that the workers get through within the queue timeout is served
  whole, and in an overload clients hear early that they should come back.

- It works without being set up: most people will not work out a number for
  their queue.

- One slow part of an application, or one application of a node, should not
  take every place from the others.

- An answer, a log line and a metric say what happened: no room to wait,
  the workers too far behind, or waited too long.

## Considered options

For what is limited:

- The number of requests that wait.

- The memory they hold, in bytes.

- The time they wait, by the queue timeout, shortened by Muru while the
  workers are behind.

- Both the number and the time.

For when the time is shortened:

- When the queue has not been empty for a while, as in Facebook's form of
  CoDel.

- When no request has had a worker promptly for a while.

For which request is served next in an overload:

- The one that has waited longest.

- The one that came last.

For the default number:

- A fixed number, the same everywhere.

- A fixed number, lower under `muructl serve`.

- A number worked out from the container's memory limit.

- No limit.

For an application with no limit of its own:

- The edge's alone.

- A share of the edge's.

For the reasons:

- `queue_full` for both.

- `queue_full` for a request refused at once, and `queue_timeout` for one
  that waited.

## Decision outcome

**Both: the time a request may wait is what governs an overload, and the
number is there for the memory.** The time follows the queue timeout, so
that it is right whatever the speed of the workers and there is no second
number to set. The number stays because a time does not bound memory: a fast
application can be sent far more within a second than the edge has room for.

**A request waits for a fifth of its queue timeout while the workers are
behind**, which they are when none has had a slot within a tenth of the
timeout for half of it. With the default of 5 s that is a wait of 1 s, once
none was served within 0.5 s for 2.5 s. An empty queue is the usual sign that
an overload is over, but a healthy group whose requests are slow and whose
threads are busy may hardly ever have an empty one, and its requests would
have been cut short for nothing. In a simulation of an overload of one and a
half times the capacity, with clients that give up after 2 s, half the
timeout gave 751 useful answers a second and the whole of it 632.

**They are behind until every request has had a slot within that tenth for as
long, or none waits.** One prompt slot is not enough. In an overload whose
requests took 50 ms at some moments and 200 ms at others, the queue that was
kept short for the slow ones was passed in a moment when they were fast. That
ended it, and for the next half of the timeout everyone was let in to wait for
the whole of it: about every 6 s with a timeout of 4 s, some waited for all 4
s, where now none waits for much more than 1 s.

**The wait is never cut below twice what a request holds its slot for.** In
a group whose requests take 3 s, one that waits for a second is not a sign
of anything, and refusing it would leave slots empty.

**A request that would not be reached in time is refused on arrival**, from
the number before it and the rate at which slots were given. It would have
been answered 503 in any case, and now hears so at once and takes no memory.
The rate is measured and never assumed: until it is known nobody is refused
for it.

**The one that has waited longest is served next, also in an overload.**
Serving the last to come first gives the best times to those it serves, but
it leaves the others to wait for nothing, changes which client is served by
when it asked, and is not needed once the wait is short.

**`max_queued_requests` limits the number of requests that wait**, under one
name for the edge, for an application and for each worker group. The edge
does not count what a request holds in bytes, and a number is easier to
choose.

**The edge's is 2500 unless set, and 500 under `muructl serve`.** Under a
minute of overload in a container of 512 MB, a limit of 1,000 took muructl and
the edge to 130 MB, 750 to 111 MB and 500 to 90 MB, where the headroom of the
smallest container is 128 MB, and as many requests were answered with each. A
host has more to spare: 2,500 took the daemon's edge to 213 MB, or 239 MB over
TLS, and let in the bursts that a fast application gets through in a second
or two. Muru works nothing else out from a container's limits ([ADR
0061](0061-a-containers-limits-size-nothing-and-a-guard-watches-its-memory.md)),
and a number that changed with the container would be hard to explain. The
other two levels have no limit unless one is set.

**An application has no share of the edge's.** Muru cannot tell which
applications of a node matter, and a share would refuse requests while there
is room. The operator who has the problem sets `[app.NAME.limits]`.

**Only a request that would wait is looked at.** One that finds a slot is
served whatever the queue. Of the limits over a request the group's is tried
first, so that what is counted is the narrowest one that was reached. A
request sent again after its worker closed the connection unread was let in
before, and is not refused. A request for a group with no worker waits like
any other and counts, and when it is refused the group is woken all the
same.

**The reasons are told apart.** `queue_full` is a request refused because a
number was reached, which more memory and a higher limit would help.
`queue_too_slow` is one that the workers were too far behind for, refused on
arrival or after its shortened wait, which only more workers help. One that
waited for the whole queue timeout is `queue_timeout`, which was `queue_full`
until now. All are 503 with `Retry-After: 1`. 429 would say that the one client had sent too much.

**A refused request counts as demand.** The controller takes a rise in the
refusals of a group, for whatever reason, as a request in its queue. So a
group whose requests are all refused, by an application's or the edge's limit
that others have filled, still grows.

**The requests that wait for a managed server's instance to start stay as
they are,** at 256 for each server with the reason `upstream_starting`. They
wait for something else, for as long as a server takes to start, and have
no worker group.

### Consequences

- Good: what an overload can take of the edge's memory is known, and is
  small unless someone asks for more.

- Good: in an overload most clients hear at once that they should come back,
  and those let in wait for a second and not for five.

- Bad: a group whose requests all wait for more than a second and whose
  clients are content with that, as a batch job that keeps 50 requests open
  to a few threads is, now has some refused where all were served. It needs a
  longer queue timeout.

- Bad: a burst of more requests than the number, over what the workers hold,
  is refused in part, where all of it was answered if the workers could do so
  within the queue timeout. A fast application that is sent such bursts has
  to raise the limit.

- Bad: requests that wait inside a worker, for the interpreter or for an
  event loop that has taken as many as its concurrency lets it, are not in the
  edge's queue, and none of this shortens their wait.

- Bad: an alert or a script that looks for `queue_full` for an overload now
  has to look for `queue_timeout` too.

- Bad: a busy application can fill the edge's queue and have another's
  requests refused, until the operator limits it.

## More information

- [Section 4.18](../design/04-edge.md), [section
  7.6](../design/07-process-management.md) and [appendix
  C](../design/appendices/c-configuration-reference.md) of the
  specification.

- [ADR 0110](0110-the-application-asks-and-the-operator-caps.md), on who sets
  a limit on one request. This one is on how many there are, so an
  application's number is not a cap on its groups' and both hold.
