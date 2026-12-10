---
status: accepted
date: 2026-12-10
---

# ADR 0138: A request's phases are a second histogram family, timed on the monotonic clock

## Context and problem statement

`muru_request_duration_seconds` (section 11.1) has three phases:
`queue`, `application` and `total`. `application` runs from the edge
writing the request head to the response head coming back, so it holds
the head's crossing of the Unix socket, the wait for a thread of the
worker, the wait for the GIL, the building of the environ or scope, for
ASGI the wait for the event loop, the application itself, and the
response head's crossing back. Nothing separated them outside a
development run's record of one request, and the family's buckets start
at 1 ms, where the crossings take tens of microseconds. Measured with
the benchmark harness on a Mac mini M4, an ASGI request at 90 percent
of capacity with 1 ms of Python a request waited a median of 3.4 ms
before the application ran while the edge's `queue` read 1 µs, because
the backlog sat on the worker's event loop, inside `application`
(issues 1288 and 1299).

The questions are where the finer figures go, how the worker's reach
the edge, and what clock times a stretch that starts in one process and
ends in another.

## Decision drivers

- The autoscaler, the canary gates, conditions, the dashboard and the
  process view read `muru_request_duration_seconds`. What they measure
  must not change.

- The waits that matter appear under production load, so the figures
  are for every request, not for a recorded one.

- A handful of clock reads a request, and no lock taken on its path
  that was not taken before.

## Considered options

- More phases in `muru_request_duration_seconds`.

- A second family, `muru_request_phase_seconds`, with buckets from
  10 µs, fed by stretches the worker reports on every response head.

- The phases only in a development run's records.

## Decision outcome

Chosen option: a second family, because the first changes what every
reader of the older one measures and the third leaves production
without the figures.

- **The family.** `muru_request_phase_seconds`, labelled app, release,
  group and phase, with the phases `edge`, `transit`, `pickup`, `gil`,
  `prepare`, `loop`, `handler`, `return` and `body` of section 5.3, in
  buckets of 1, 5, 10, 25, 50, 100, 250 and 500 µs and then the older
  family's, 1 ms to 10 s. The two below 10 µs were added once the
  family was measured under load: most requests of a worker that is
  not held up wait under 10 µs for a thread and for the GIL, and the
  first bucket held nearly all of them. The request's `queue` is a
  phase of this family as well, observed with the value the older
  family observes, so a wait for a worker of under a millisecond can
  be read. `muru_request_duration_seconds` is exactly as
  it was. A phase none of a group's requests went through has no
  series.

- **How the times travel.** `RequestHead` gains `dispatched_mono_ns`
  (field 36), the edge's reading of the clock as it writes the head.
  `ResponseHead` gains the worker's stretches in microseconds,
  `transit_us`, `pickup_us`, `gil_us`, `prepare_us`, `loop_us` and
  `handler_us` (fields 8 to 13, each optional, absent when the stretch
  did not happen), and `head_sent_mono_ns` (field 14). The worker keeps
  one reading for each step in an atomic on the request and takes no
  lock for them.

- **The clock.** Both processes read `clock_gettime(CLOCK_MONOTONIC)`,
  which every process of a machine shares on Linux and macOS and which
  never steps. `std::time::Instant` cannot be sent between processes,
  and the wall clock can go back. A difference that is negative, or
  longer than a minute, is dropped: the readings were not of one clock,
  as for a worker in a time namespace of its own. Only `transit` and
  `return` depend on the two processes agreeing; the others are
  differences of one process's readings.

- **Where `handler` ends.** On the application's thread, when the
  response head is produced, and `return` starts at the same reading.
  The link's task taking the head off its channel, which is what a
  development run's record times as `to_start_response`, is later by
  the task's wake, which is Muru's and so is in `return`. That makes
  the stretches contiguous: `transit` through `return` add up to
  `application`.

- **For WSGI the head is produced when PEP 3333 has it go**, at the
  first output the application writes or yields or at its iterable's
  end, not when `start_response` is called. Issue 1288 named the call.
  An application may call `start_response` first and compute
  afterwards, and that time is the application's: ending `handler` at
  the call would put it in `return`, which is Muru's own cost, or
  leave a gap between the two. For an application that calls
  `start_response` as it returns, as the frameworks do, the two moments
  are the same.

- **A request handed between WSGI and ASGI** (section 6.14) keeps the
  marks of the interface it started on, and its `handler` runs until
  the head, whichever side produces it.

- **Where the phases do not apply.** A gRPC call's head and a managed
  HTTP server's carry no stretches. A request that fails before any
  head has the `edge` phase only: the END frame that stands in for the
  head carries no stretches.

### The cost

Measured on an Apple M-series Mac mini, release builds, CPython 3.14
with a GIL, one worker process, `oha` with 16 connections, the access
log off. The figure is the CPU time of the whole server, edge and
worker, from `wait4`, over the requests served: the median of 11 runs
of 100,000 requests each, the builds taken in turn within each round.

| Case | Before | With the phases | Difference | Spread of the runs |
| --- | --- | --- | --- | --- |
| WSGI, a 14-byte response, 1 thread | 79.37 µs | 79.65 µs | +0.35% | 6 to 9% |
| ASGI, the same response | 159.39 µs | 165.21 µs | +3.65% | 8 to 13% |
| WSGI, 1 ms of Python a request, 4 threads (5 runs of 20,000) | 571.30 µs | 573.27 µs | +0.35% | 2 to 5% |

No difference stands clear of the spread of the runs. Three earlier
runs of the same comparison, on a machine that was also compiling,
gave +1.1% and +1.2% for WSGI and -1.5% and +4.4% for ASGI, and the
build of ADR 0139, which holds all of this and more, measured under
the build before either in two of the three cases above. The method
does not resolve a cost of this size: it is under about 1% for WSGI
and under the 4% the ASGI runs vary by.

What is added is counted instead. A request takes up to eight more
readings of the monotonic clock, two at the edge and up to six in the
worker, at 20 ns each on this machine (`Instant::now` is 16 ns): 0.16
µs. The response head grows by about 25 bytes, the request head by 9.
The edge observes up to eleven histograms of 21 buckets under the
lock the request's record already takes, `connect` (issue 1294) and
`queue` among them. That is some tenths of a microsecond
against the 79 µs of CPU the smallest WSGI request costs: a handful
of clock reads, as the issue asked, and nothing to switch off.

### Consequences

- Good: one scrape says how much of a request was Muru's, how much was
  waiting and how much was the application, in production, and the cost
  of the edge and the link can be read off rather than argued about.

- Good: the older family, and everything that reads it, is untouched.

- Bad: up to eleven more histograms a group, of 21 buckets each: up
  to 264 series a group where the older family has 45. The buckets at
  1 and 5 µs are 20 of those and the `queue` phase 24.

- Bad: a worker from before this change sends no stretches, and an edge
  from before it sends no reading, so the worker's phases are absent
  until both are on this version. Nothing fails meanwhile, since the
  fields are optional.

## More information

Issues 1288 and 1299. Sections 5.2, 5.3 and 11.1 of the specification.
The user's view is the metrics guide's section "Where a request's time
goes".
