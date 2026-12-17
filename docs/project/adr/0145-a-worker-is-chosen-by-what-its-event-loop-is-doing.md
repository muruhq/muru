---
status: accepted
date: 2026-12-17
---

# ADR 0145: A worker is chosen by what its event loop is doing

## Context and problem statement

The edge sent a request to the worker of its group with the most places
free on the count the request would take (sections 4.5 and 5.1, ADR
0048). For a request that runs on a thread that is the right question:
a worker has a few threads, and a free one will run the request at
once. For a request that runs on an event loop it is not. A loop offers
up to 1000 places of `concurrency`, which never run out and say nothing
of whether the loop is busy, and a place is taken alike by a request
that computes and by an event stream or a WebSocket that stays open and
idle for hours.

So a worker that had just replaced another, among workers holding 500
idle streams each, was sent every new request until it held 500
requests itself (issue 1362). On a server of 4 workers holding 80
streams, with one worker replaced, 16 clients making requests at once
had 400 of 400 answered by the new worker.

## Decision drivers

- A request that computes should go to the loop with the least to do,
  whatever the loops hold that is idle.

- Connections that stay open should still spread over the workers, so
  no worker ends with all of them and the memory and descriptors they
  take.

- The edge knows little of a request before it sends it. It can tell a
  WebSocket once the worker accepts it, and an event stream only from
  the response head (`text/event-stream`). A long poll looks like any
  slow request until it ends.

- No setting, no table of paths and no cost a request is predicted to
  have: those are the wider idea of issue 550, which stays open.

## Considered options

- Keep choosing by the places free.

- Take the connections that stay open out of `concurrency` altogether,
  so that the places free say how many requests a loop has.

- Count the connections that stay open apart from the other requests on
  a loop, and choose by the other requests first.

## Decision outcome

Chosen option: "Count the connections that stay open apart", because it
answers the choice without changing what `concurrency` bounds.

- For each worker the edge keeps two counts of what its event loop
  holds: its ordinary requests, and its connections that stay open. A
  request on the loop is an ordinary one until its WebSocket is
  accepted or its response head is an event stream's, and from then it
  is a connection that stays open. A long poll stays an ordinary
  request. A request handed from a thread to the loop (section 6.14)
  joins the loop's counts when the edge reads its DETACH frame, and one
  handed the other way leaves them.

- A request whose mount runs on the event loop goes to the worker with
  the fewest ordinary requests on its loop. Workers level on those are
  told apart by the fewest connections that stay open, which is what
  spreads new streams and WebSockets, since each is an ordinary request
  only until it is accepted. Workers level on both are taken in turn.

- A worker with no place free for the request is never preferred to one
  that has one, whatever the two hold, and a request that finds no
  place free anywhere waits as before for the first to free (section
  4.5).

- A connection that stays open still takes its place of the loop's
  `concurrency`, or of its mount's own, or among its mount's
  `max_connections`. What bounds them is not changed here (issue 1358).

- A request whose mount runs on threads is chosen for as before, by the
  places free. A stream held on a thread holds the thread, so there it
  is load like any other.

- A mount on threads with `handoff = "asgi"` hands requests to the
  event loop, and those are not held to the loop's `concurrency`: the
  view's thread is free once it has handed the request over, and the
  next request can follow it (issue 1376, section 6.14). The edge
  cannot tell before it sends a request that it will be handed over,
  so it holds no request back for the loop's sake, which would hold the
  mount's plain WSGI requests as well. It does two smaller things. A
  side's busy count includes the requests over its bound, so the
  metrics and the status say what a loop holds and not only that it is
  full. And among the workers with a thread free for such a mount, one
  whose loop has a place free comes before one whose loop is full. HELLO
  already says which mounts on threads take websocket scopes, which is
  exactly those with `handoff = "asgi"`, so the edge needs nothing new
  from the worker to know them.

Taking open connections out of `concurrency` would have changed what
the setting means and how many connections a worker takes, which issue
1358 is to decide with the default itself.

### Consequences

- Good: a worker that is new among workers holding streams takes its
  share of the requests and no more. On the server above, 141 of 400
  went to the new worker and between 81 and 91 to each of the others.

- Good: nothing to configure, and nothing in the link protocol changes.

- Bad: requests that arrive one at a time, each ending before the next,
  find the workers level with no ordinary request each, and all go to
  the worker holding the fewest open connections until those are level
  too. None of them waits for it, since that worker has nothing else to
  do, but the requests are not shared out evenly meanwhile.

- Bad: an event stream counts as an ordinary request until its response
  head arrives, and a long poll for as long as it is open.

## More information

Issue 1362. Sections 4.5 and 5.1 of the specification. ADR 0048 for the
counts a request is held against. Issue 550 for choosing by what a path
costs, and issue 1358 for the default `concurrency`.
