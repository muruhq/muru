---
status: superseded in part by ADR 0147
date: 2026-12-17
---

# ADR 0146: A group with an event loop scales by its waits and its CPU

## Context and problem statement

The autoscaler read a group's load from its slots (sections 7.2 to
7.4). Target mode grew a group when more than `slot_utilization` of its
slots were busy, or when the wait in the edge's queue passed
`queue_wait_p95`. Spare mode counted idle workers as free slots over
the slots a worker offers.

A worker with an event loop offers 1000 slots by default and runs
Python on one core. Its slots are wrong as a measure in both
directions (issue 1364):

- Fifty requests that compute are 5 percent of a loop's slots. They
  wait on the loop behind one another, and never at the edge, which
  hands requests over until the 1000 are taken. Neither mode saw the
  group fall behind. The wait on the loop was measured, as the loop
  phase (issue 1291), and used only for the diagnosis.

- With `min_spare = 1`, one request in flight left 0.999 of a worker
  idle, which is under 1, so the first request added a second worker.

- An idle WebSocket or event stream takes a slot for hours and does no
  work (issue 1362). A group holding many of them read as busy.

## Decision drivers

- An application should not need to know where its requests wait.

- A group of idle connections must not grow, and a group whose
  requests wait must not shrink.

- No new protocol between the edge and the worker. Holding requests at
  the edge until a loop can start them was measured for issue 1378 and
  was not kept.

- Spare mode should mean something for a loop without a setting.

## Considered options

- A second target, `loop_wait_p95`, beside `queue_wait_p95`.

- One limit on both waits.

- For spare mode: read the CPU a worker uses as how much of its loop is
  taken, or leave spare mode as it was and document `min_spare = 0`.

- For target mode: also read the CPU, or leave it to `wait_p95`.

- For scale-in: hold the workers while the wait was over the limit at any
  observation in the window, or while the 95th percentile over the whole
  window is.

## Decision outcome

Chosen option: "One limit on both waits", with the CPU read in spare and
target mode and open connections left out of the busy slots.

- **`wait_p95`** replaces `queue_wait_p95` and works in spare and
  target mode. It limits the 95th percentile, over the scale-out
  window, of the waits in the edge's queue and of the waits for the
  workers' event loops. The two are separate histograms, so each is
  compared with the limit, and the group is short while either is over
  it. The setting is renamed because it no longer names the queue
  alone, and there is no compatibility to keep in alpha.

- **No scale-in while requests wait.** A worker is not drained while the
  95th percentile of either wait, over the whole scale-in window, is over
  the limit. Holding it for any observation in the window was built first
  and kept a quiet group from ever shrinking: an observation covers five
  seconds, and in the few requests of those the 95th percentile is the one
  longest wait.

- **Open connections are not load.** The edge already counts accepted
  WebSockets and event streams apart for the choice of a worker (ADR
  0145), and now samples the count as `muru_slots_held_open`. The
  scaler takes it out of the busy slots. The connections still keep a
  group from being read as wholly idle.

- **Both modes read the cores a worker uses.** For a group with a loop
  side, a worker is in use by the larger of the share of its slots that
  requests hold and the share of a core it uses. A loop that computes
  without pause has nothing spare.

  - **Spare mode** counts its idle workers from that. The group is short
    once they are more than a tenth of a worker under `min_spare`.

  - **Target mode** holds that share to `slot_utilization`, both to grow
    and to shrink. Left to the slots, a group whose loops computed without
    pause never grew without `wait_p95`, and was drained for holding few
    slots. The CPU of a worker that held nothing over the window does not
    keep a group from scaling to zero.

### Consequences

- Good: a group whose requests compute on event loops grows in both
  modes with no setting, and does not shrink while they compute or wait.

- Good: requests handed from WSGI to ASGI count, since their wait for
  the loop is in the loop phase (issue 1377).

- Good: idle connections neither grow a group nor let its last worker
  be drained.

- Bad: `queue_wait_p95` in a configuration is now refused as an unknown
  key.

- Bad: the cores are those of the whole worker process, averaged over
  the group between two reports a second or more apart. A worker that
  also runs threads reads as more in use than its loop alone is, and a
  worker that just started may add the CPU of its start for one report.

- Bad: without a GIL a worker can use several cores, and reads as fully
  in use once it uses one, whether the loop or the threads beside it use
  it. Such a group grows sooner than it needs to.

- Bad: a new worker has no CPU figure until its second report, and the
  others are read as they were before it took any of the load, so a group
  that grows fast can go a worker over, and drains it later.

- Bad: the tenth of a worker of slack is a judgement, not a
  measurement. A group of one whose loop uses over a tenth of a core
  grows to two.

- Bad: a long poll is an ordinary request to the edge (ADR 0145), so
  many of them still read as busy slots.

## More information

Issues 1364, 1362, 1377 and 1378. Sections 7.2 to 7.4.
