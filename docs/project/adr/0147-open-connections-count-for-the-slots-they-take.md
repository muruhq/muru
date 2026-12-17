---
status: accepted
date: 2026-12-17
---

# ADR 0147: Open connections count for the slots they take, and the capacity metric reads the core

## Context and problem statement

[ADR 0146](0146-an-event-loop-group-scales-by-its-waits-and-its-cpu.md)
left the slots that WebSockets and event streams hold open out of the
busy slots, since an idle connection is not load. A slot it holds is
taken all the same. With every slot of a group's loops held by open
connections, no other request has a place, and the group did not grow:
spare mode read its workers as idle, target mode read none of its slots
as busy, and only a `wait_p95` caught the requests waiting at the edge,
which were otherwise answered 503 at their queue timeout (issue 1384).

`muru_capacity_utilisation`, which the Kubernetes guide gives an external
autoscaler, has the opposite fault. It reads slots alone, so a group
whose loops compute without pause reads as nearly idle (issue 1381).

## Decision drivers

- A group must grow before its slots run out, whatever holds them.

- One idle connection must not cost a group a worker.

- An external autoscaler that follows the guide must scale a group as
  target mode does, with no setting to know about.

## Considered options

- For target mode: leave open connections out and add a rule for a full
  group, or count every slot taken.

- For spare mode: count them as in use, or leave them out until the slots
  are nearly all taken.

- For the metric: document a second signal for event loops to give the
  autoscaler, or have the metric read the core too.

## Decision outcome

- **Target mode counts every slot taken.** For a group with an event loop,
  what is held to `slot_utilization` is the largest of the slots requests
  hold, the slots of the loop side taken by anything, and the share of a
  core a worker uses. Some hundreds of idle connections of 1000 slots do
  not grow a group, and 700 do, which is the headroom the target asks for.

- **Spare mode leaves them out until nine tenths of the loops' slots are
  taken,** those of workers on their way counted. From there a group that
  holds connections open is short. It does not drain a worker when the
  rest would have nine tenths of their slots taken by what was held over
  the scale-in window.

- **`muru_capacity_utilisation` is the larger of the slots taken and the
  share of a core used,** both averaged over 30 seconds, for a group with
  an event loop. The edge samples the slots, and the controller, which has
  the workers' reports, raises the figure. The daemon, `muructl serve` and
  a development run do the same.

The rest of ADR 0146 stands: the wait limit, the hold on scale-in, and the
core as the measure of a loop in both modes.

### Consequences

- Good: no group with an event loop runs out of slots unseen, with no
  setting.

- Good: target mode, an HPA and a KEDA scaler on the metric agree.

- Bad: the metric is no longer slots alone. The slots are still exported,
  as `muru_slots_busy` and `muru_slots_total`.

- Bad: a target group that holds many idle connections has more workers
  than their work needs. A higher `concurrency` answers that, since the
  connections cost memory and few other resources.

- Bad: nine tenths is a judgement. Connections that arrive faster than the
  last tenth lasts while a worker starts still wait at the edge.

- Bad: as in ADR 0146, the CPU is the whole process's, so a free-threaded
  worker reads as fully in use once it uses one core (issue 1383).

## More information

Issues 1384 and 1381. Sections 7.4 and 11.1 of the specification.
