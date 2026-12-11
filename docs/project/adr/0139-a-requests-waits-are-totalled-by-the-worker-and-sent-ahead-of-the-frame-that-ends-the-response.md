---
status: accepted
date: 2026-12-10
---

# ADR 0139: A request's waits are totalled by the worker and sent ahead of the frame that ends the response

## Context and problem statement

ADR 0138 has the worker say, on every response head, where a request's
time went before the head. A request also waits after its application
has started: for the GIL, through garbage collections, and for its
worker's event loop. `muru_gil_wait_seconds`, `muru_loop_lag_seconds`
and `muru_gc_pause_seconds` (sections 7.3 and 11.1) are each worker's,
cumulative and reported every memory interval, so they say a worker is
contended and not which requests paid. A development run's record
(section 11.7) holds the figures for one request, on a RECORD frame
sent only when the request head asks for it, so never in production.
Issue 1289 asks for totals for every request on the `End` frame, and
leaves open what the accounting costs (issue 518).

Three things had to be decided: what is counted, how the totals reach
the edge given that most responses end without an END frame, and
whether the accounting is always on.

## Decision drivers

- The figures go on every request's access log line, so they are
  totals for every request, not samples.

- The edge completes a request's record as it reads the frame that
  ends the response, and hyper may drop a body of declared length
  before anything after that frame is read.

- No change to what a client sees: a response with no body stays one
  with no body.

- A cost under 1 percent, or the accounting becomes a setting.

## Considered options

For the carriage:

- Always end a response with an END frame, and carry the totals in it.

- A flag on the frame that ends the response, saying an END frame with
  the totals follows it.

- A TOTALS frame before the frame that ends the response.

For the accounting: always on, a release setting, or one request in N.

## Decision outcome

- **What is counted.** `gil_wait_us` and `gil_waits`: the waits the
  worker measures on the request's behalf where it hands the
  interpreter back to application code, which is what
  `muru_gil_wait_seconds` and the record's `gil_wait` already count: a
  thread taking the request, and each wake of its task on the event
  loop. `gc_pause_us`: the collector's time between the request head
  being decoded and the response's end, read from the totals the
  worker keeps anyway. `loop_held_us`: for a request on the event
  loop, from the worker scheduling its task, or a wake of it, to the
  loop running it. The GIL and loop totals include the wait at the
  request's start, which is its `gil` or `loop` phase as well, as the
  record's `gil_wait` includes `gil_wait_first`.

- **`loop_held_us` is the request's own waits for the loop, not the
  heartbeat's stretches.** The record's `loop_held_stretches` are the
  stretches of the request in which the loop's twice-a-second
  heartbeat ran late. They are kept only once a record has been asked
  for, they miss a hold no beat fell due in, and they count the time
  the request itself held the loop. Timing each wake the worker
  schedules for the request, from `call_soon_threadsafe` to the
  resolver running, is exact, is the request's own, and costs two
  clock reads a wake. It does not see a wait behind a wake the worker
  did not schedule, as when the application awaits a socket of its
  own while another request holds the loop: that shows in
  `muru_loop_lag_seconds` and not here.

- **A GIL wait in the middle of the application's bytecode is not
  counted.** The interpreter takes the GIL from a running thread
  without telling anything outside it. Issue 1289 says a request waits
  "every time another thread takes it"; the worker can count only the
  waits it sees. The guide says so. A WSGI request is handed the
  interpreter once, so its total is its `gil` phase, whatever its
  threads contend for while the application runs, and the two
  histograms of a WSGI group have the same count and sum. The time a
  request's thread was off the CPU inside the application, its wall
  time less the thread's CPU time, would bound that wait from above
  and would also hold every sleep and every read of a socket, so it
  would be another figure under another name, and is not added here.

- **One figure for all a request waited.**
  `muru_request_wait_seconds`, labelled app, release and group, is
  the request's queue time, its `pickup` phase, its GIL total and its
  loop total, the `gil` and `loop` phases standing in where the worker
  sent no totals. It is observed for every request a worker served,
  zero included. The collector's time is left out, since part of it is
  the request's own work.

- **The GIL figures are a sign, and are described as one.** The
  issue's "over its whole length" promised more than the worker sees,
  and the family's help text, the guide, the specification and the
  dashboard's and toolbar's labels say instead where the wait is
  measured: once for WSGI, as its thread picks the request up, and for
  ASGI at the start and at each wake of its task. A rising value says
  the GIL is contended; the time lost is inside `handler`, and the
  worker's `muru_gil_wait_seconds` and CPU back it up. The names stay.
  A figure for the time a request's thread was off the CPU in the
  application was offered and declined.

- **"Delay" names the waits before the application is called.** The
  compact access line's field, the toolbar's badge and its columns say
  `delay` for the `pickup`, `gil` and `loop` phases added up: how long
  the request waited inside its worker before the application was
  called. It is inside the application time and has no queue in it.
  "Wait" is left to `muru_request_wait_seconds` alone, which is the
  queue, the delay and an ASGI task's later waits.

- **Zeros are observed, in buckets from 1 µs.** A request that did not
  wait counts in every bucket, so a histogram's count is the count of
  the requests it applies to and the bucket at 1 µs is those that did
  not wait.

- **A TOTALS frame before the ending frame**, kind 16, whose payload
  is an `End` with fields 5 to 8 alone; a response that ends with an
  END frame carries them in it, as the issue describes, and so does
  the END that stands in for a head. Ending every response with an END
  frame would turn a RESPONSE frame with the END flag, which the edge
  answers with an empty body, into a streamed body of unknown length,
  and a flag for a frame that follows would have the edge read past
  the end of every response, in each of the places it reads one,
  before it could complete the record. A frame ahead of the end is
  read by the loops the edge already has, and goes in the same write
  as a small last frame, so it costs no system call.

- **The edge asks for it.** Hello gains `totals` (field 14), which the
  edge sets, as it sets `holds`: an edge from before the frame would
  take it as a frame out of place.

- **Always on.** The measured cost is below the 1 percent the issue
  set, so there is no setting.

### The cost

Measured as in ADR 0138, with the build of that decision between the
two: the CPU time of the whole server over the requests served, the
median of 11 runs of 100,000 requests.

| Case | Before either | With the phases (ADR 0138) | With the totals as well | Totals against before |
| --- | --- | --- | --- | --- |
| WSGI, a 14-byte response, 1 thread | 79.37 µs | 79.65 µs | 79.06 µs | -0.40% |
| ASGI, the same response | 159.39 µs | 165.21 µs | 160.79 µs | +0.88% |
| WSGI, 1 ms of Python a request, 4 threads (5 runs of 20,000) | 571.30 µs | 573.27 µs | 564.99 µs | -1.10% |

The runs of one build vary by 6 to 18%, so the method resolves no
cost here: the build with the totals measured under the one without
them in all three cases, which is the spread and not a saving.

Counted, the totals add no clock reading to a WSGI request: the wait
for the GIL as it starts is the reading the `gil` phase already takes,
and the collector's time is a counter the worker keeps. An ASGI
request adds two readings, 40 ns, for each wake the worker schedules
on its event loop. Every response adds four atomic loads, a TOTALS
frame of 6 bytes and a payload of up to about 14 in the write that
ends the response, one more frame for the edge to decode, and up to
three more histograms observed. That is under the 1 percent of a
request's cost at which the issue asked for a setting.

### Consequences

- Good: a request's line and three histograms say what it waited for,
  in production.

- Bad: about 20 more bytes a response on the link, and one more frame
  for the edge to decode.

- Bad: the totals stop at the response's last frame, so what a WSGI
  application's `close()` waits for after a response of declared
  length is not in them, and a response cut short has none.

- Bad: a third to a half more histogram series a group again: four
  histograms of 21 buckets, up to 96 series, of which the buckets at 1
  and 5 µs are 8 and `muru_request_wait_seconds` 24.

## More information

Issues 1289, 518 and 507. Sections 5.2, 5.3 and 11.1 of the
specification. ADR 0138 for the phases and the clock.
