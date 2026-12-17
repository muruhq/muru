# How scaling decides

Each [worker group](../howto/worker-groups.md) has a scaling policy. In
`static` mode, the default, its worker count stays as set. In `spare` or
`target` mode the daemon, or [`muructl serve` in a
container](../howto/containers.md#scaling-inside-the-container), looks at
the group each second, forks more workers from the host as demand rises
and drains them, slowly, as it falls. The [scaling
guide](../howto/scaling.md) has the settings.

## What you see

`muructl scale status` shows each group as the autoscaler sees it. Here
a group of four-thread workers has had requests waiting for a thread:

```text
$ muructl scale status shop
shop@r3
GROUP        WORKERS      SLOTS      IDLE    QUEUE-P95     REAPS      POLICY
default      2 -> 6       8/8        1.75    under 1 s     0/6        spare 1-8 workers, 1-3 idle
  workers: cpu 4%, gc 0%, gil wait p95 under 0.5 ms, loop lag p95 -
  diagnosis: I/O bound with exhausted slots; for the next release, more threads per worker, or more concurrency for an ASGI application
  last: scaled out to 6: short by 2.50 workers for 5004ms (1s ago)
```

`WORKERS` is the workers serving and the count the group is being
brought to, and `REAPS` the drains in the last hour. Below the row are
what the workers report, the diagnosis and the latest decision.

Each decision is a `scaling.decision` event with its reason:

```text
$ muructl events
    41 10:14:07 info     scaling.decision     shop@r3                  default: scale out from 2 to 6 workers: short by 2.50 workers for 5004ms; diagnosis: I/O bound with exhausted slots; for the next release, more threads per worker, or more concurrency for an ASGI application
    57 10:41:12 info     scaling.decision     shop@r3                  default: scale in from 6 to 5 workers: at least 4.00 idle workers over the last 600s, over max_spare 3; diagnosis: idle
```

## Capacity is counted in slots

A worker offers slots, the requests it can run at once: its threads for
WSGI, its event loop's concurrency for ASGI. Each second the edge
reports, for each group, the busy slots, the requests waiting for one,
and how long requests waited. The autoscaler decides from these.

`IDLE` is spare capacity in worker equivalents: free slots over the
slots one worker offers. Workers still starting count as capacity on the
way, so a group does not ask again while they fork. Waiting requests
count as slots wanted, so a group with a queue reads as short, and
`IDLE` can be negative.

## Growing

The mode says when a group is short:

- **`spare`** keeps `min_spare` idle worker equivalents in hand, and
  grows by what is missing.

- **`target`** keeps the share of busy slots under `slot_utilization`,
  70% by default. It grows to the count that carries the load at the
  target, by at least one worker.

In either mode a group with `wait_p95` set is also short while the 95th
percentile of its requests' waits is over that limit. The waits are those
in the edge's queue for a worker, and those on a worker's event loop for
the loop to start the request.

A worker with an event loop offers up to 1000 slots and runs Python on
one core, so its slots say little about its load. The slots that open
WebSockets and event streams hold are not load, though they do run out.
Such a worker is in use by the share of its slots that requests hold or by
the share of a core it uses, whichever is larger. `target` mode holds that
share to `slot_utilization`, with the slots of open connections counted.
In `spare` mode the group is short once its idle workers fall more than a
tenth of a worker under `min_spare`, or once open connections and requests
have taken 90% of its event loops' slots.

A group grows once it has been short for the whole `scale_out_window`,
5 seconds by default, and no sooner than a window after its last
scale-out. A step adds at most `max_step_up` workers, 4 by default, and
never passes the ceiling. While requests keep waiting, each step soon
after the last doubles it, within those bounds.

## Shrinking

A group drains one worker at a time, and only when all of these hold:

- over the whole `scale_in_window`, 10 minutes by default, it had more
  than it needed at every moment: more than `max_spare` idle worker
  equivalents in `spare` mode, or a peak that fewer workers carry at the
  target in `target` mode. In `spare` mode, no request for
  `idle_reap_after`, 10 minutes, counts too;

- the 95th percentile of its requests' waits over the same window is not
  over `wait_p95`, when that is set;

- no scale-out in the last `hold_after_growth`, 5 minutes, and no drain
  in the last `reap_interval`, a minute;

- every worker is older than `min_lifetime`, 15 minutes or 30 times the
  time new workers took to become ready, whichever is longer;

- the group stays at or above its floor.

The drained worker finishes its requests and exits. A group may drain
`churn_budget` workers an hour, 6 by default. After that it stops
scaling in for the hour, with a `churn_budget.exhausted` warning, and its
scale-in window doubles until no drain is left in the last hour.

## Floors, ceilings and overrides

A group's floor is its policy's `min_workers` and its ceiling its
`max_workers`. These change the count for a while:

- **Schedules and overlays** can raise the floor and the ceiling, hold
  scale-in, or set a cap with `cap_workers`; the highest floor and
  ceiling and the lowest cap win. `muructl scale --min` and `--cap` set
  one for a while. A group climbs to a floor in steps of `max_step_up`,
  and a release taking a share of the traffic, as a canary does, gets
  that share of the floor, rounded up.

- **A cap** wins over every floor, and a group above it drains the
  excess at once.

- **A pin**, `muructl scale --processes`, fixes the count until
  `muructl scale --unpin`.

- **`advisory = true`** makes the autoscaler report what it would do,
  as `advisory: would scale out ...` events, without acting.

## Sharing the node

The daemon's `[daemon.budget]` caps the workers, memory and CPU cores
the releases on the node hold between them. Each scale-out is admitted
against what is left, applications with a higher `priority` first, and
given as many workers as fit. A group given fewer shows `held at` on its
`last` line, raises a `scaling.denied_by_budget` warning, and asks again
after another window. Running workers are never stopped for another
application's scale-out. While the node is over its memory budget,
retained releases make way, oldest first. See [the node's
budget](../howto/scaling.md#the-nodes-budget).

## Scaling to zero

A group with `min_workers = 0` drains its last worker by the same slow
rules, once it has been wholly idle for a window. The host stays. The
next request waits at the edge, the group gets a worker at once, and
the request costs a fork:

```text
default: scale out from 0 to 1 workers: a request is waiting for a group scaled to zero
```

A request waits up to its queue timeout, 5 seconds by default, and is
answered 503 if no worker is ready by then. With `host_idle_timeout`,
the host stops too once every group of the release has been at zero for
that long (`release.idle`), and the next request starts it again
(`release.woken`), waiting through the application's import.

## The diagnosis

The diagnosis says what to change in the release itself. Every
`check_interval` of the [memory policy](../howto/memory.md), 5 seconds
by default, the workers report their CPU, their time in garbage
collection, their waits for the GIL and their event loop's lag. With the
slots and the queue wait, these name the first bottleneck that applies,
such as `GIL bound`, `I/O bound with exhausted slots` or `a few heavy
requests`, or else `idle` or `within capacity`.

The diagnosis never changes the count. It suggests a change for the
next release, such as more threads per worker for a group waiting on
I/O. [Watching and overriding](../howto/scaling.md#watching-and-overriding)
lists each diagnosis and its trigger.
