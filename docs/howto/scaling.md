# Scaling

A worker group has a fixed number of processes unless it is given a
scaling policy. With one, the daemon, or [`muructl serve` in a
container](containers.md#scaling-inside-the-container), watches what the
edge reports for the group each second, forks more workers when they are wanted and drains them
slowly when they are not. Workers fork from the preloaded host, so a new
one costs a fork rather than an import and is serving within seconds.

## Spare mode

Spare mode keeps some idle workers in hand, like Apache's prefork module:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
processes = 2
threads = 4

[tool.muru.scaling]
mode = "spare"
min_workers = 2
max_workers = 12
min_spare = 1
max_spare = 4
```

The group starts with `processes` workers, never fewer than `min_workers`.
Idle workers are counted in worker equivalents: free slots (threads, or an
event loop's concurrency) over the slots a worker offers, with workers
still starting counted as capacity on the way and requests waiting at the
edge counted as slots wanted. A group whose workers serve both WSGI and
ASGI has threads and an event loop, and is as busy as the busier of the
two. When fewer than `min_spare` idle workers
remain for `scale_out_window` (5 seconds by default), the group grows by
what is missing, up to `max_step_up` (4) at a time and never past
`max_workers`. While requests queue at the edge, or are refused because [as
many wait as may](timeouts.md#how-many-requests-may-wait), the group is saturated and
the signals cannot say how much more is wanted, so each step soon after
the last doubles the previous one, still bounded by `max_step_up`.

A sudden rise in load can have some requests refused before the new workers
are there. Once no request has had a worker promptly for half of
`queue_timeout`, 2.5 seconds by default, a request [may wait for less
time](timeouts.md#when-the-workers-are-behind), and that is sooner than
`scale_out_window` ends. A longer `queue_timeout` for the group lets them wait
until it has grown.

A worker with an event loop is counted differently, as [scaling an
ASGI group](#scaling-an-asgi-group) describes.

Scale-in is slow on purpose. One worker is drained when, over the whole
`scale_in_window` (10 minutes), more than `max_spare` workers were idle at
every moment, or no request arrived for `idle_reap_after` (10 minutes).
Never within `hold_after_growth` (5 minutes) of a scale-out, never more
than one per `reap_interval` (60 seconds), never below `min_workers`, and
never a worker younger than `min_lifetime` (15 minutes, or 30 times the
measured time to ready, whichever is longer). `max_spare` must be at least
`min_spare + 2`, so the two thresholds cannot chase each other.

## Target mode

Target mode tracks how busy the group's slots are, and for a group with
an event loop [the CPU its workers use](#scaling-an-asgi-group) as well:

```toml
[tool.muru.scaling]
mode = "target"
min_workers = 1
max_workers = 8
slot_utilization = 0.6
wait_p95 = "100ms"
```

The group grows when more than `slot_utilization` of its slots (70 percent
by default) have been busy for `scale_out_window`, or when its requests
waited longer than `wait_p95` over that window, to the count that would
carry the load at the target. It shrinks by one worker when the peak over
`scale_in_window` could be carried by fewer workers at the target, under
the same slow rules as spare mode.

## The wait limit

`wait_p95` is a limit on how long requests wait before they run, and
works in spare mode and in target mode. It is off unless set. A request
waits in two places:

- in the edge's queue, for a worker with a free slot;

- on a worker's event loop, for the loop to start it, behind requests
  that are running Python there. A request handed from WSGI to ASGI
  waits for the loop the same way.

The limit covers both. Over each `scale_out_window`, Muru takes the 95th
percentile of the waits in the queue and of the waits for a loop, and the
group grows while either is above `wait_p95`. The decision says which:

```
scale out from 2 to 3 workers: wait p95 under 250 ms for the workers' event loops, over the limit of 100 ms for 5s
```

A group does not scale in while the 95th percentile of either wait, over
the whole `scale_in_window`, is above the limit, however few of its slots
are busy. A rare slow wait does not hold the workers of a quiet group.

Set the limit to a wait that more workers can bring about. They make it
rarer for a request to land behind one that computes for a long time, and
do not shorten the wait of a request that does. A group whose limit is
out of reach grows to `max_workers` and stays there.

## Scaling an ASGI group

An event loop offers 1000 slots by default, its `concurrency`, and runs
Python on one core. Fifty requests that compute take 5 percent of a
loop's slots and all of its core, and a thousand idle WebSockets take
all of its slots and none of its core. So a group whose workers have an
event loop is not scaled by its slots alone:

- **Open connections are not load, but their slots run out.** An accepted
  WebSocket or an event stream (a response of type `text/event-stream`)
  may do no work, and holds one of its worker's slots until it closes.
  Target mode counts every slot taken, so a group grows when connections
  and requests together pass `slot_utilization`. Spare mode leaves the
  connections out of its count of busy workers, so that a few of them do
  not add a worker, until 90 percent of the event loops' slots are taken.
  The group is then short. Neither mode drains a worker when the others
  would not have the slots for the connections held.

- **Both modes read the CPU the workers use.** A worker is in use by
  the share of its slots that requests hold or by the share of a core it
  uses, whichever is larger. A worker whose loop computes without pause
  uses a whole core and is fully in use, whatever its free slots.
  Requests that await, such as calls to a database, use little CPU, and
  the slots cover those.

- **In target mode, `slot_utilization` is the target for that larger
  share.** At the default of 0.7, the group grows when more than 70 percent
  of its slots are taken, or its workers use more than 70 percent of a core
  each. It does not shrink below the workers that carry the CPU in use at
  that share.

- **In spare mode, the idle workers are what is left of each core.** The
  group is short once they fall more than a tenth of a worker under
  `min_spare`, so one request in flight that awaits does not add a worker
  to a group of one.

`min_spare` is a number of workers, so it leaves a smaller share idle as
the group grows. With `min_spare = 1`, a group of 4 is kept about 75
percent in use at most, and a group of 10 about 90 percent, where a
request that computes holds up many others. For a large group, raise
`min_spare` with the size, set `wait_p95`, or use target mode, which keeps
the same share free at any size.

A group that holds thousands of idle connections may not need more
workers, only more slots: raise `concurrency` for it. [Long-lived
connections and their
places](../performance/wsgi-and-asgi.md#long-lived-connections-and-their-places)
says what each costs.

The CPU is that of the whole worker process. On a free-threaded
interpreter, a worker whose threads compute beside its loop can use
several cores, and reads as fully in use once it uses one.

```toml
[tool.muru]
entrypoint = "shop.asgi:application"
processes = 2

[tool.muru.scaling]
mode = "target"
min_workers = 2
max_workers = 8
wait_p95 = "50ms"
```

`muru_slots_held_open` in the [metrics](metrics.md) is the number of a
group's loop slots that open connections hold, and `muructl scale
status` shows the waits and the workers' CPU that the decisions read.

## The churn budget

Each worker group has a `churn_budget` of reaps per hour (6 by
default), counted over its own scale-ins and set in its `scaling`
table, the release's for the default group. When a group's is spent,
its scale-in is suspended until the hour passes, a
`churn_budget.exhausted` warning naming the group is raised, and its
scale-in window is doubled until no reap remains in the last hour. The
release's other groups go on scaling in. Timeout kills and recycles do
not count against it.

## Scale to zero

A spare or target group with `min_workers = 0` drains its last worker
once it is idle, by the usual slow scale-in rules: in spare mode once no
request has come for `idle_reap_after`, in target mode once nothing was
busy over the scale-in window. The host stays, so the next request waits
at the edge while one worker forks from it, and is then served:

```toml
[app.docs.release.r3.scaling]
mode = 'spare'
min_workers = 0
max_workers = 4
idle_reap_after = '15m'
```

The wake is a `scaling.decision` event, `scale out from 0 to 1 workers: a
request is waiting for a group scaled to zero`. The [node's
budget](#the-nodes-budget) does not hold a wake back for its workers
limit: a wake that takes the node over it says so (`over the node's
budget of 6 workers`), and the retained releases that hold workers are
stopped, oldest first, until the node is back under the limit. Its
memory limit applies to a wake as to any scale-out, the retained releases
making way first. A request waits for its worker up to the
queue timeout of the `[limits]` table, and is answered 503 with the
reason `cold_start_timeout` if none has started by then.

With `host_idle_timeout`, the host stops too once every group of the
release has been at zero for that long, and the next request starts it
again, waiting through the application's import. The budget treats this
wake as the one above: the host starts whatever the workers limit, once
its memory fits.

```toml
[app.docs.release.r3.scaling]
mode = 'spare'
min_workers = 0
max_workers = 4
host_idle_timeout = '1h'
```

`host_idle_timeout` goes in the release's own scaling table, and every
worker group of the release must have `min_workers = 0`.

When a deploy replaces such a release, it is retained without workers in
a group whose `min_workers` is 0, so it holds none of the node's budget
for them, and `muructl release list` notes that a rollback to it forks a
worker. A release whose host had already stopped is retained as it is,
noted as idle: a rollback to it waits for its import, as the next request
would. `--retain-workers` on the deploy keeps that many workers in every
group instead. The events are
`release.idle` when the host stops and `release.woken` when a request
starts it, and `muructl release list` shows the release as ready, idle.
gRPC calls are matched by the services a worker registered, so a gRPC
mount needs at least one worker to be reached.

## Groups and the declared release

A policy on the release applies to its default group. Each named group has
its own, static unless given one:

```toml
[app.shop.release.r42.scaling]
mode = "spare"
max_workers = 12

[app.shop.release.r42.groups.reports]
paths = ["/reports"]
processes = 1
threads = 1
scaling = { mode = "target", max_workers = 6, slot_utilization = 0.8 }
```

A declared table replaces the source's `[tool.muru.scaling]`. The spare
and target modes need `max_workers`; `min_workers` defaults to 1, and 0
[scales the group to zero](#scale-to-zero) when idle; `processes` must
not be over `max_workers` and is raised to `min_workers` when below it.
In static mode the table takes no other key, so a key that does nothing
is never written by mistake. `muructl deployment export` writes the resolved
policy with every key.

## Scheduled capacity

Schedules on an application keep capacity ready for load that is known
in advance:

```toml
[[app.shop.schedule]]
name = 'black-friday'
start = '2026-11-27T00:00'
end = '2026-11-30T23:59'
timezone = 'America/New_York'
min_workers = 24
max_workers = 48
warm_up = '30m'
scale_in = 'hold'
freeze_deploys = true

[[app.shop.schedule]]
name = 'weekday-mornings'
cron = '0 8 * * mon-fri'
duration = '4h'
timezone = 'Australia/Sydney'
min_workers = 6
```

| Key | Effect |
| --- | --- |
| `name` | The schedule's name, unique within the application |
| `start`, `end`, or `cron`, `duration`, with `timezone` | The window, one-off or recurring, read as an [overlay's schedule](overlays.md#activating) is |
| `group` | The worker group; the default group without it |
| `min_workers` | The floor: the group has at least this many workers during the window |
| `max_workers` | The ceiling: the autoscaler may grow the group this far during the window |
| `cap_workers` | The cap: the group has at most this many workers during the window (see [capping a group](#capping-a-group)) |
| `warm_up` | How long before each window the floor already applies, such as `30m` |
| `scale_in` | `hold` keeps the group from scaling in during the window; `normal`, the default, leaves it to the autoscaler |
| `freeze_deploys` | Refuse deploys and rollouts of the application during the window (see [deploy freezes](rollouts.md#deploy-freezes)) |

The group grows to the floor in batches of `max_step_up` workers, each
once the batch before it is ready. A floor above the group's
`max_workers` raises the ceiling with it, and a static group's count
rises to the floor. When schedules overlap, the highest floor and the
highest ceiling apply, and scale-in is held if any of them holds it.
After the window, the group scales in by the autoscaler's usual slow
rules, and a static group goes back to its count one worker per reap
interval. While a canary or a traffic split gives a release part of the
application's requests, the release gets that share of the floor,
rounded up.

Each schedule is an [overlay](overlays.md) named `APP.NAME`, so `muructl
overlay list` shows it with its next window, and `muructl overlay
activate` and `end` start or stop it by hand. The events are
`schedule.activated` and `schedule.expired`, with the warning
`schedule.end_refused` when the edge refuses the configuration a
schedule's end returns to, and the floor's scale-outs are
`scaling.decision` events. An `[overlay.NAME]` table sets the same
capacity on an application with `apps.NAME = { min_workers = 24,
max_workers = 48 }`, beside its other changes.

A floor for a while, without declaring a schedule:

```console
$ muructl scale shop --min 8 --for 3h
muru: shop default kept at 8 workers or more until 2026-11-02T08:00:00Z
$ muructl scale shop --group reports --min 2 --max 4 --until 2026-11-02T18:00 --timezone Australia/Sydney
```

This makes a temporary overlay, `shop:scale` or `shop:scale:reports`,
which the next such command for the group replaces, `muructl overlay end`
ends early, and which is forgotten once it ends. `muructl apply` leaves it
alone and `muructl deployment export` does not write it.

## Capacity on a condition

The autoscaler decides how many workers a group needs from the group's
own signals, every second. A [condition](conditions.md) sets the bounds
it works within, at the pace of minutes, through an
[overlay](overlays.md#by-a-condition) that sets capacity: the overlay is
active while the condition fires, and its `apps.NAME` keys are those of
a schedule.

Warming one application because another is busy. The storefront's
traffic reaches the API a little later, and the API's autoscaler reads
only the API's own group, so a condition on the storefront raises the
API's floor before its traffic arrives:

```toml
[condition.storefront-busy]
when = "request_rate{app='storefront'} > 200"
for = "1m"
clear_when = "request_rate{app='storefront'} < 100"
clear_for = "10m"

[overlay.api-warm]
trigger = { condition = 'storefront-busy' }
apps.api = { min_workers = 8 }
```

Holding capacity while something is wrong. While the payments upstream
is down, the shop's requests fail fast and its slots look idle, which
would let the autoscaler reap workers or scale the group to zero just
before the traffic comes back. A condition on the upstream's health
raises the floor and holds scale-in until it recovers:

```toml
[condition.payments-down]
when = "upstream_healthy{upstream='payments'} < 0.5"
for = "30s"
clear_when = "upstream_healthy{upstream='payments'} >= 1"
clear_for = "5m"

[overlay.shop-hold]
trigger = { condition = 'payments-down' }
apps.shop = { min_workers = 4, scale_in = 'hold' }
```

Taking load off a struggling database. When the database slows down,
requests hold their slots longer, the slots look busy and the autoscaler
adds workers, which send it more queries at once. A [cap](#capping-a-group)
while the database is the bottleneck keeps the extra requests waiting at
the edge, where the queue timeout and the error pages answer them:

```toml
[condition.db-struggling]
when = "latency{app='shop',phase='application',quantile='0.95'} > 2 and capacity_utilization{app='shop'} > 0.9"
for = "2m"
clear_when = "latency{app='shop',phase='application',quantile='0.95'} < 0.5"
clear_for = "5m"

[overlay.shop-cap]
trigger = { condition = 'db-struggling' }
apps.shop = { cap_workers = 6 }
```

An overlay's capacity combines with schedules and other overlays as
[scheduled capacity](#scheduled-capacity) does: the highest floor and
the highest ceiling apply, the lowest cap, and scale-in is held if any
of them holds it. `muructl scale status` names the overlay on the
group's line. After the
overlay ends, the group scales in by the autoscaler's usual slow rules.
The overlay's `min_active`, `cooldown` and `max_per_hour` keep a
condition that hovers near its threshold from changing capacity often.

A condition should not raise capacity on a signal that more workers do
not improve, such as an application's error rate or the latency of a
slow database: scaling out on it adds load without fixing the cause. A
cap suits such a signal.

## Capping a group

`cap_workers` in an overlay or a schedule caps a group: while it applies,
the group has at most that many workers, whatever its policy's
`max_workers` and whatever the autoscaler would choose.

```toml
[overlay.reports-make-room]
trigger = { condition = 'shop-denied' }
apps.reports = { cap_workers = 1 }

[condition.shop-denied]
when = "scaling_denied{app='shop'} >= 1"
for = "1m"
clear_when = "node_memory_available > 2000000000"
clear_for = "10m"
```

- A group above a new cap drains its excess workers at once, rather
  than one per reap interval, and these drains do not count against the
  [churn budget](#the-churn-budget). Each finishes the requests it has,
  as in any scale-in. The decision is a `scaling.decision` event, `scale
  in from 4 to 1 workers: capped at 1 worker by reports-make-room`.

- A static group's count is capped too, and returns to it once the cap
  ends.

- The cap wins over a floor: a schedule's or an overlay's `min_workers`
  above the cap is lowered to it, and so is the policy's own
  `min_workers`. `muructl apply` warns of a floor and a cap on the same
  group that can be active together. Across overlays and schedules, the
  lowest cap applies.

- A pin stands as it is: a pinned group keeps its count until it is
  unpinned, and then the cap applies.

- While a canary or a traffic split gives a release part of the
  application's requests, the release gets that share of the cap,
  rounded up, and at least one worker.

- After the cap ends, the group grows again as its signals ask, and a
  floor or a static count is reached in batches of `max_step_up`.

- In one overlay, `cap_workers` does not go with `max_workers`, and a
  `min_workers` beside it must not be above it.

`muructl scale status` shows the cap below the group's line, as
`capped: at most 1 worker from reports-make-room`.

A cap for a while, by hand, such as one making room on the node for
another application's deploy, which is refused when the node's budget
has no room for its new release:

```console
$ muructl scale reports --cap 1 --for 30m
muru: reports default capped at 1 worker until 2026-11-02T08:00:00Z
muru: reports default is at 1 worker
$ muructl deploy shop /srv/shop
$ muructl overlay end reports:cap
```

`--cap` waits until the group is at or under the cap before it returns,
and with `--no-wait` returns at once. It makes a temporary overlay,
`reports:cap` or `reports:cap:GROUP`, apart from the floor `--min`
makes, which the next `--cap` for the group replaces, and which is
forgotten once it ends. It ends by itself, it applies to whichever
release serves, and `muructl overlay list` shows it beside the other
overlays.

## The node's budget

The `[daemon.budget]` table of the daemon's configuration file caps what
the releases on the node hold between them:

```toml
[daemon.budget]
workers = 32
memory = '12GB'
cpu = 6
```

| Key | Limit |
| --- | --- |
| `workers` | Worker processes, and managed server instances, across every release |
| `memory` | Memory for the hosts, their workers, managed server instances and services |
| `cpu` | CPU cores the workers use |

Each limit is off when it is left out, except that `memory` and `cpu`
default to the limits of the daemon's own cgroup when it has them, as in
a container or under a systemd unit with `MemoryMax=` or `CPUQuota=`:
`memory` to `memory.max` less a headroom of 10% (at least 128MB), and
`cpu` to the quota of `cpu.max`. These are read at each decision, so a
resize of the container applies to the next one, and a value in the
file wins. A node with no memory limit from either has no memory
budget at all, which [`muructl doctor`](doctor.md#a-node-with-no-memory-limit)
warns of. `muructl daemon reload` picks up a change to the file. A
worker counts at its group's `memory.hard_limit` when one is set, else
at what its group's workers measure, its proportional set size and the
CPU it uses, and before any has reported at the group's
`memory.soft_limit`, else at the mean of the node's workers.
On Linux each host counts at its own memory too. A [managed
server](managed-servers.md#memory)'s instance and a
[service](services.md#memory)'s count at their `memory.hard_limit` when
one is set, else at what their process groups measure, else at their
`memory.soft_limit`, and as nothing before any of those is known.
`muructl daemon status` shows what is held:

```console
$ muructl daemon status
...
budget   27 of 32 workers, 9.8GB of 12GB memory, 3.1 of 6 cores
```

A limit taken from the cgroup says where it came from:

```
budget   1.2GB of 1.8GB memory, 1.4 of 2 cores (memory from memory.max 2.0GB less 205MB of headroom, cpu from cpu.max 200000 100000)
```

A scale-out, including the climb to a schedule's floor, is given as many
of the workers it asks for as still fit. When several groups want more at
once, applications with a higher `priority` go first:

```toml
[app.shop]
priority = 10
```

The priority is 0 when it is not set, and may be negative. A group given
fewer workers than it asked for stays at what it was given, shown as
`held at` in `muructl scale status`, and asks again once its rule has held
for another scale-out window. Each new shortfall is a
`scaling.denied_by_budget` event. Workers already running are not stopped
to make room for another application, a pin is not limited by the budget,
and an advisory policy reports without it.

### Room for replacing workers

A worker is [replaced](recycling.md#how-many-at-once-and-in-which-order)
by starting its replacement beside it, so a group runs one worker over
its count for the length of each replacement, or as many as its
`max_surge`. The budget holds that room: each group of each release
that takes traffic is granted a surge allowance of its `max_surge`
workers, or as many of them as the budget has room for, and what is
granted counts as held, as `muructl daemon status` shows:

```
budget   3 of 3 workers, 1 worker held for swaps
```

Allowances are granted before scale-outs, the applications with a
higher `priority` first, and are worked out again every second, so a
changed limit, a resized container, a scale-out or a move of traffic
changes them for the next replacement. A node with many groups holds a
worker's worth of its budget for each of them; `max_surge = 0` on a
group gives its share back, and its workers then stop before their
replacements start.

A group granted less than its `max_surge` replaces fewer workers at
once. Granted none, a recycle stops the old worker first when the
group's `max_unavailable` allows it, and otherwise waits for room,
with a `worker.swap_waiting` event that names the limit:

```
worker.swap_waiting  shop@r1  worker 1 (pid 13027) waits to be replaced (served 1027 requests (max_requests 1000)): the node's worker budget has no room for another worker of the group default over its count
```

A worker that has to be replaced, one past its hard timeout or over
its hard memory limit, is not held back: with no allowance it stops
first and its replacement starts once it has exited.

A release that takes no traffic, one held for a preview or kept warm
for a rollback, is granted no allowance whatever its `max_surge`, and
its workers stop before their replacements start whatever its
`max_unavailable`. A held release with one worker does not answer a
preview for the moment its worker is replaced. `muructl release show`
says when a release or a group has less than its `max_surge`:

```
swaps        max_surge 1, max_unavailable 0 (the new worker starts first); no surge allowance now, since the node's worker budget has no room
```

On a node with no budget every group that takes traffic has its
`max_surge`. A release's host keeps the allowances it was last given
while the daemon is stopped or being upgraded. Under `muructl run` and
`muructl serve` there is no budget for this, and a group has its
`max_surge`.

### Releases and the budget

Before a release starts for a deploy, a rollout or a traffic policy, its
memory is estimated from the application's serving release, else from
its `memory.soft_limit`. When it fits only with the retained releases
gone, they are stopped, oldest first; when it does not fit even then, the
deploy is refused with a `scaling.denied_by_budget` event and no release
is recorded. A rollback, and the releases the daemon starts again after a
restart, are not held back. Nor is a [wake from zero](#scale-to-zero) by
the workers limit: a node may hold more releases at zero than it has
workers for, and none of its workers is set aside for them. A wake that
takes the node over the workers limit stops retained releases, oldest
first, until it is back under, and until then other releases' scale-out
is refused. While the node is over its memory budget, retained releases
are stopped, oldest first.

A release can start with fewer workers than it is declared with:

```console
$ muructl deploy shop /srv/shop-2 --hold --initial-processes 1
muru: release shop@r2 is ready and held: not serving
```

`--initial-processes N` is the count each worker group of the release
starts with, and the count the deploy is checked against the budget at.
`--initial-processes NAME=N` gives one [worker group](worker-groups.md)'s,
over the release's; a group whose `processes` is lower than the
release's count starts at its own. The count must be at least 1 and no
more than the `processes` the group is declared with, which the release
keeps as its own count: `muructl release show` gives both, as `4
processes of 3 threads; 1 to start with and while it takes no traffic`.

While the release takes no share of its application's traffic, each
group stays at its initial count, whatever its `processes` or its
scaling policy says. A [pin](#watching-and-overriding) moves a group
meanwhile, and the group returns to its initial count when the pin is
lifted. Once the release takes traffic, from a rollout's first step, a
promotion or a deploy without `--hold`, each group is brought to its
`processes`, or sized by its scaling policy from its `min_workers` up,
and the workers that takes are admitted by the budget as any scale-out
is. A release started again later, after a rollback to one that had
stopped say, starts at its initial count again and grows the same way.
The option is for a release of workers, and is refused with `--server`.

When a new release at full size does not fit beside the one that
serves, the application is upgraded a step at a time: see
[upgrading in place on a host with limited memory](upgrading-in-place.md).

A retained release counts against the budget with the workers it keeps.
After a [rollout](rollouts.md) is rolled back or aborted, its candidate
is kept for 10 minutes beside the release a rollback goes to, so the
application holds one more retained release meanwhile. Wherever retained
releases make way, the candidate goes first, ahead of every rollback
target.

`muructl apply` warns of a release, a schedule or an overlay whose floor
would not fit the budget as it stands, and each window that raises a
floor is checked again ahead of time, from the start of its `warm_up` or
15 minutes before it, whichever is earlier, with a `schedule.over_budget`
event when it would not fit.

## Watching and overriding

```console
$ muructl scale status shop
shop@r42
GROUP        WORKERS      SLOTS      IDLE    QUEUE-P95     REAPS      POLICY
default      3 -> 5       12/12      -1.00   under 250 ms  0/6        spare 2-12 workers, 1-4 idle
  workers: cpu 12%, gc 0%, gil wait p95 under 1 ms, loop lag p95 -, handoff wait p95 under 50 ms
  diagnosis: I/O bound with exhausted slots; for the next release, more threads per worker, or more concurrency for an ASGI application
  last: scaled out to 5: short by 1.00 workers for 5s (2s ago)
reports      1            0/1        1.00    -             0/6        target 1-6 workers, 80% of slots busy
  workers: cpu 2%, gc 0%, gil wait p95 under 1 ms, loop lag p95 -
  diagnosis: idle
```

`scale status` shows the application's serving release, and another
when it is named, as `muructl scale status shop@r43`. When a route splits its traffic, by its own
policy or an [overlay](overlays.md)'s pin or split, a `traffic:` line
below the release says its share of each such route, such as `traffic:
none, shop-root sends 100% to r43 (overlay cutover-r43)` for a serving
release the route keeps traffic from; a capacity schedule's floor then
goes to the releases by their shares.

`WORKERS` shows the workers the edge routes to and, while they differ, the
count the group is being brought to. The `workers` line is what the
group's workers report about themselves each second, taken over a few
seconds of their reports: their CPU time per second as a share of what a
worker can use (one core with the GIL, a core per thread on a
free-threaded interpreter without it), the share of their time spent in
garbage collection, the 95th percentile wait of a thread for the GIL when
it has work to run, and the 95th percentile lateness of an ASGI worker's
event loop, which beats twice a second. The CPU time counts every thread
of the process, including C code that releases the GIL and Muru's own
threads, so it can pass what a worker can use; it is shown as at most
100%. Until a worker has reported twice, its figures read `-`.

For a group whose requests run on an event loop the line also has
`loop wait p95`, after the loop lag: the 95th percentile of the time
the group's requests waited on their worker's event loop before the
application started, over the last `scale_out_window`. It is the `loop`
phase of [`muru_request_phase_seconds`](metrics.md#where-a-requests-time-goes),
which the edge measures for every request.

The 95th percentiles here and in `QUEUE-P95` come from histograms, so
each is the upper bound of the bucket the percentile fell in: `under
250 ms` means between the bucket below and 250 ms, and `over 5 s` (for
the queue, `over 300 s`) means past the largest bucket. `IDLE` is in
worker equivalents, to two decimal places.

The `diagnosis` line names what holds the group back and what to change
in the next release:

| Diagnosis | When | Suggested |
| --- | --- | --- |
| memory bound | a worker within 10% of its soft memory limit | fewer threads per worker, or a higher memory limit |
| throttled by the cgroup's CPU quota | the CPU quota of the cgroup the workers run in stopped it in 5% or more of the last minute's periods, and the group has work | a higher [CPU quota](containers.md#a-cpu-quota-that-stops-the-container); more workers under the same quota are throttled more, though below the limit they can [shorten response times](containers.md#more-workers-than-cpus) |
| paused by garbage collection of short-lived reference cycles | 10% or more of the workers' time spent collecting, with each young collection freeing 100 objects or more on average | break the cycles, or use `weakref` for the references back |
| paused by garbage collection | 10% or more of the workers' time spent collecting, freeing fewer | fewer long-lived objects created after the fork, or `gc.freeze()` once the worker has warmed up (see [debugging](debugging.md)) |
| CPU bound on the event loop, with requests waiting on it | loop wait p95 of 10 ms or more, queue wait p95 of 1 ms or less, and each worker using 80% of a core or more | more processes, or the requests that compute moved off the event loop, to WSGI or to a worker group of their own (see [requests waiting on the event loop](#requests-waiting-on-the-event-loop)) |
| event loop held by blocking code | loop lag p95 of 100 ms or more | await blocking calls, or run them in a thread |
| GIL bound | GIL wait p95 longer than the workers' [switch interval](../how-it-works/process-models.md#the-gil-switch-interval): `under 10 ms` or more with Python's own 5 ms. A wait of half a millisecond or less never counts | more processes with fewer threads each |
| CPU bound | CPU at 80% or more of what a worker can use | more processes, up to the node's cores |
| requests handed to WSGI wait for a thread | handoff wait p95 of 100 ms or more | more threads for the requests [handed over](handoff.md#from-asgi-to-wsgi), or a mount for the paths that are |
| waiting for the workers' first report | 80% or more of the slots busy, before the workers have a CPU figure | |
| I/O bound with exhausted slots | 80% or more of the slots busy, CPU lower | more threads per worker, or more concurrency |
| the edge is behind | the edge's own loop lag p95 is 100 ms or more over the scale-out window, the group has work, and no row above accounts for it | more CPU for the edge; until then its lateness is in every request's times |
| a few heavy requests | queue wait p95 of 100 ms or more with under half the slots busy | a worker group of their own for the slow paths |
| idle | under 10% of the slots busy and no queue | |
| within capacity | anything else | |

The first that applies is the diagnosis. While a schedule sets capacity, a
line below the group's says so, as `scheduled: 24-48 workers, no
scale-in from shop.black-friday`. `IDLE` is the idle worker
equivalents, negative when the group is short. `REAPS` is the churn budget
used in the last hour, with `halt` while scale-in is suspended.

Every decision is a `scaling.decision` event with its reasons and the
diagnosis, and `muru_workers_desired`, `muru_scaling_decisions_total`
and `muru_churn_reaps_total` are in the [metrics](metrics.md) beside
`muru_workers_ready`, with each worker's CPU time as
`muru_worker_cpu_seconds_total`, its GIL waits and event loop lag as
the `muru_gil_wait_seconds` and `muru_loop_lag_seconds` histograms, and
its garbage collections as the `muru_gc_` families.

### Requests waiting on the event loop

The edge sends an ASGI worker as many requests at once as its
`concurrency` allows, 1000 by default. A request that awaits a
database or another service leaves the loop free while it waits, so a
worker holds hundreds of them at once and `concurrency` is rarely
reached.

A request that runs Python without awaiting keeps the loop for as long
as it runs. The requests the worker already holds wait behind it on the
loop, each for the ones ahead of it. The edge has handed them over, so
its queue is empty and `QUEUE-P95` stays in its lowest bucket. The wait
is in the `loop` phase, and the `loop wait p95` of the `workers` line
rises with it. The autoscaler grows such a group by the CPU its workers
use, and by `wait_p95` when that is set, as [scaling an ASGI
group](#scaling-an-asgi-group) describes.

More processes make the waits rarer. To end them, keep the requests that
compute off the event loop that serves the rest: [ASGI with handlers that
compute](../performance/wsgi-and-asgi.md#asgi-with-handlers-that-compute)
gives the ways to do that.

Each worker counts the requests it has scheduled on its loop whose
tasks have not started. `muru_worker_loop_waiting` is the count as of
its last report, which it makes each second, and
`muru_worker_loop_waiting_max` the most there were over its last five
reports; [`muructl status --processes`](daemon.md#the-processes)
shows the latter in brackets beside the worker's loop lag.

`concurrency` decides where such requests wait:

| `concurrency` | Where requests wait | What follows |
| --- | --- | --- |
| high, as the default is | on the event loop of the worker they were sent to | a request stays behind its worker's backlog while another worker is free; `loop wait p95` shows the wait, and the autoscaler acts on it through `wait_p95` and the workers' CPU |
| near what a worker runs at once | at the edge, in the group's queue | a request goes to the first worker with a free slot; `QUEUE-P95` and the queue depth show the wait, and the autoscaler acts on them |

An application whose requests mostly await I/O needs the high value: a
low one leaves the loop idle while requests queue at the edge. A low
value suits only a group in which every request computes, such as a
[worker group](#groups-and-the-declared-release) for the computing paths
alone. Where some requests compute and others await, it shortens the
waits at some loads, lengthens them at others, and limits every request
that awaits.

A pin overrides the autoscaler:

```console
$ muructl scale shop --processes 6
muru: shop@r42 default pinned to 6 workers
$ muructl scale shop --group reports --processes 2
muru: shop@r42 reports pinned to 2 workers
$ muructl scale shop --unpin
muru: shop@r42 default unpinned; the autoscaler decides again
```

The group is brought to the pinned count and left there, through daemon
restarts, until it is unpinned or the release stops. A pin on a scaled
group must not be over its `max_workers`; a static group can be pinned to
any count. With `advisory = true` in the policy the autoscaler decides and
reports as `advisory: would scale ...` events without acting, so windows
and thresholds can be tuned before they move anything.
