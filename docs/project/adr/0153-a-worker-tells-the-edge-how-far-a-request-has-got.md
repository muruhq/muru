---
status: accepted
date: 2026-12-25
---

# ADR 0153: A worker tells the edge how far a request has got, and what CPU time it has used, while it runs

## Context and problem statement

[ADR 0149](0149-a-worker-tells-the-edge-which-thread-a-request-is-on.md)
gave the worker link a THREAD frame, which names the application thread of
a request that has been on it for 200 ms with no response head. It says
nothing of why the request is slow: the worker knows how long it waited
for a thread, for the GIL and for the event loop, and the edge has that
with the response head alone, which a stuck request has not sent. An ASGI
request behind a blocked event loop sent nothing at all (issue 1451). And
nothing said whether a request that is in its application computes or
waits. THREAD was in no release.

## Decision drivers

- The figures of a request in flight must compare with those of its record,
  so they have the names and meanings the response head gives them.

- What tells of a request that holds the GIL or the event loop may need
  neither.

- A quick request must cost nothing.

- An overloaded worker, where many requests are slow at once, must not be
  made slower by telling of them.

- A worker and an edge of different versions must work together, also while
  two edges have connections to one worker.

## Considered options

- Leave it to `muructl requests --detail`, which asks the workers.

- More frames beside THREAD, one for each thing to tell.

- One frame that replaces THREAD and is the whole of what there is to say.

## Decision outcome

Chosen option: "one frame that replaces THREAD", PROGRESS, under THREAD's
number 17. The decisions of ADR 0149 on the order of the frame and of a
handoff, on when a request is on its thread, and on what `--detail` asks
for stand.

- **It is a snapshot.** Each frame replaces the one before, so an absent
  thread means that the request is on none, and nothing has to be put
  together from several frames.

- **The stage is said outright,** since a stretch that is absent can also
  be one that the request does not go through.

- **The 200 ms count from when the worker received the request,** not from
  when a thread took it, which leaves out a request no thread has taken.

- **It is sent again as the stage or the thread changes, until the head.**
  Sent once, a request seen at `gil` would be shown there for as long as
  it runs.

- **A request on an application thread is told of again though nothing has
  changed,** at 500 ms, 1 s and every second, for its CPU time: the
  difference between two readings says whether it computes. This goes on
  after the head, since a request can be stuck in its body. It is bounded
  by the number of threads. A request on the event loop is not told of
  again, since there may be thousands and the CPU time of the loop is not
  one request's.

- **The CPU clock is read from outside the thread,** by the task that looks
  over the requests, so a thread in C code that never returns is read like
  any other. The thread ends its clock under a lock before it ends itself.

- **A PROGRESS frame does not keep a response from being idle.** Otherwise
  one that is stuck in its body would never reach the response idle
  timeout, its worker telling of it every second.

- **Which edge takes the frame is kept for each connection.** While an edge
  takes the place of an older one, both have requests at the worker.

- **WatchRequests tells of every frame,** also one whose CPU time is what it
  was, since that is what says that the request waits.

### Consequences

- Good: a listing says which requests wait for the GIL, for the event loop
  or for a thread, and which compute, without asking a worker.

- Good: a worker that is killed leaves the edge with the last reading of
  the CPU time of each request it had.

- Bad: a request that is slow in its application costs a frame a second
  while it holds a thread.

- Bad: a reading is up to a second old, and one that finds the request's
  output channel full waits for the client to read.

- Bad: an overloaded worker uses more CPU. One worker and one edge on Linux,
  with 1,000 connections and an event loop blocked for 400 ms of every
  500 ms, so that every request is told of, used 51.3% of a core with
  PROGRESS and 47.4% without it, over four rounds. That is 12 microseconds
  for each request, which had two frames. Throughput, at 2,680 and 2,706
  requests a second, and the median response time, at 460 and 464 ms, are
  the same within the difference between rounds.

- Updates at least 100 ms apart, in place of 25 ms, used 51.5% of a core in
  the same measurement, so the shorter time was kept: the cost is in the
  first frame of each request, not in the updates.

- 24 requests that wait on 24 threads, each told of every second, cost
  0.25% of a core: 0.88% was used with the frames and 0.63% without.

## More information

Sections 5.2, 5.3, 5.5, 6.14, 11.7 and 11.12, issues 510 and 1451. Which
request holds the event loop is left to issue 1304.
