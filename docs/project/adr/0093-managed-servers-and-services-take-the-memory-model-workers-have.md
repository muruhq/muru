---
status: accepted
date: 2026-11-29
---

# ADR 0093: Managed servers and services take the memory model workers have

## Context and problem statement

A Python worker has a memory model (specification section 7.7): a
`memory` table with soft and hard limits, a size the node's budget
counts it at before and after it is measured (section 7.4), a place in
the memory guard's choice when a cgroup runs short (ADR 0061, section
13.9), and an `oom_score_adj` of 500 so the kernel's OOM killer takes a
worker before a host, the edge or the daemon (issue 624). The
instances of a managed HTTP server release (section 9.9) and of a
service (section 9.17) had none of it. Nothing measured them, the
budget admitted them as taking no memory, the guard replaced workers
that could not help when one of them grew, and the kernel, finding them
at the score they inherited, preferred a worker. ADR 0091 named this as
one of the costs of running services (issues 996, 1008 and 1014).

## Decision drivers

- One model for every process Muru supervises, so an operator learns
  one set of keys and one rule for what the guard and the kernel do.

- One place judges what follows a failure: the restart policy of ADR
  0090, with its waits, its crash loop and its giving up, as liveness
  failures already are (ADR 0092).

- No setting that the limits already imply, and no ordering that is not
  fixed for workers.

- A release must not be left with nothing in service while something
  else could have been acted on.

## Considered options

- Measure the instances and let the guard warn, leaving limits and
  action to the kernel.

- The workers' model, with what an instance cannot do left out: the
  limits on a `kind = 'http'` release and in a service's `memory`
  table, a stop judged by the restart policy, the budget sized from the
  limits, the guard acting on the largest holder of either kind and the
  same `oom_score_adj`.

- That model with a declared `expected` size for the budget, and a
  declared reclaim class (`first`, `normal`, `never`) ordering the guard
  and the kernel.

- A cgroup of its own for each release, with a hard `memory.max`, as
  issue 161 proposes.

## Decision outcome

Chosen option: the workers' model with what an instance cannot do left
out, because it gives every supervised process one model and adds no
setting a worker does not have.

- **Measured.** The daemon, or `muructl serve` and `muructl run` for
  their services, measures each instance every five seconds as the
  proportional set size of its process group, added up from
  `/proc/PID/smaps_rollup` for every process whose group is the
  instance's, in one reading of `/proc` for every instance. The group,
  because a server's own workers are in it; the proportional size, not
  the unique one a worker is measured by, because pages a server's
  workers share with each other would be left out of every unique size.
  On macOS the resident size stands in, labelled `rss`.

- **Limits.** `soft_limit`, `soft_for` and `hard_limit`, the keys of a
  worker's table, on a managed server release and in a service's
  `memory` table. `reclaim_first` is left out, since collecting garbage
  and trimming a heap need the runtime's help, and `measure` and
  `check_interval` with it, since the measure and its interval are
  fixed.

- **Over a limit.** The instance is stopped as a stop stops it, with its
  stop timeout, and the restart policy judges the exit as a failure, as
  a liveness failure is. Unlike a liveness failure, it counts as a quick
  exit only as any exit does, within `stable_after` of the start: an
  instance that reaches its limit soon after every start is crash
  looping and backs off, while one that leaks slowly is started again
  after the first wait, as a worker is recycled. Its warning event,
  `server.memory_stopped` or `service.memory_stopped`, names the size and
  the limit or the cgroup's headroom, the exit records the reason among
  the instance's last exits, and the crash loop's and giving up's events
  name the last exit's reason.

- **Budget size.** The hard limit, else what the instance measures,
  else the soft limit, else nothing until it has been measured: the
  node's mean is a worker's and says nothing of a server.

- **The guard.** Short of the headroom, the largest holder of either
  kind is acted on, one at a time: a worker replaced as before, an
  instance stopped as one over its hard limit is. A managed server
  release's only instance in service is acted on last, only once no
  worker or other holder would bring the cgroup back, since stopping it
  leaves the release with nothing in service. There is no opt-out: a
  server or service the guard would stop has otherwise only the
  kernel, which kills with no stop timeout and may take a worker
  instead.

- **The kernel.** Each instance raises its own `oom_score_adj` to 500
  between the fork and the exec, keeping a higher score, which needs no
  privilege. Hosts, relays, the edge and the daemon keep theirs.

### Consequences

- Good: a server or a service that grows is seen, counted and stopped
  like a worker, and the guard's warning no longer names workers that
  cannot help.

- Good: what the restart policy says about failures applies to memory
  as to every other failure, with nothing new to learn.

- Bad: an instance is stopped, not drained into a successor, so a
  managed server with one instance has a moment with nothing in
  service, and a stateful service loses what it held in memory. A
  server's own workers are better held by its own setting, such as
  gunicorn's `max_requests`.

- Bad: reading every process's group and its `smaps_rollup` every five
  seconds costs more on a host with many processes than a worker's
  report of its own figures.

## More information

ADR 0061 (the guard), ADR 0090 (the restart policy), ADR 0091 (services,
whose accounting this answers), ADR 0092 (liveness). Issues 996, 1008 and
1014; issue 161 for a cgroup per release, which may complement these
limits.
