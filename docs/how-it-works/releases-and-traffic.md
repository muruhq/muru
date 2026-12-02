# Releases and traffic policies

Under the daemon, a deploy never changes the application that is
serving. It makes a new release, which starts beside the serving one,
and the edge decides for each request which release answers it.

## A deploy makes a release

```console
$ muructl deploy shop /srv/shop
muru: release shop@r2 is ready and serving
$ muructl release list shop
RELEASE                  STATE      SERVING  WORKERS          COMMIT             DISK SOURCE
shop@r2                  ready      yes      2 (2x8)          -                14.0MB /srv/shop
shop@r1                  retained            1 (2x8)          -                14.0MB /srv/shop
                         warm until 10:24 UTC; a rollback to it is instant
```

A release is the application's source with the settings fixed when it
was made: the entrypoint, the interpreter, the workers, the environment
and the rest. A release never changes, so new code or a new setting
makes a new release, with the next id: `r1`, `r2` and so on. Each
release has a host of its own, which imports the application, and
workers forked from it, so two releases can run side by side with
different code, settings or Python. [Three kinds of
configuration](configuration.md#where-a-releases-settings-come-from) says
where a release's settings come from.

## The life of a release

```mermaid
stateDiagram-v2
  [*] --> pending
  pending --> building : environment built from the lock
  pending --> starting
  building --> starting
  starting --> warming : imported, workers forking
  warming --> ready : workers ready, the edge has it
  starting --> failed
  warming --> failed
  ready --> failed : the host exited
  failed --> starting : restarted, if serving
  ready --> draining : out of traffic
  draining --> retained : drained, kept warm
  draining --> stopping
  retained --> ready : rollback
  retained --> stopping : window over, or superseded again
  stopping --> stopped
  stopped --> starting : rollback
```

`muructl release list` shows each release's state. A release is
`ready` once every worker group has its workers ready and the edge has
been given the release, so a release that `muructl release wait`
reports as ready can take a request at once. Traffic moves to it only
then. A release that fails to start is
`failed`, with the reason below it in the list, and the release before
it goes on serving. A serving release whose host exits is `failed` too,
and the daemon starts it again.

The release that served is `draining` while its requests finish, then
`retained`: kept warm for 30 minutes with its host and one worker in
each group (none in a group whose `min_workers` is 0). `muructl
rollback` within that window moves traffic back to it at once, and its
groups grow back by forking from the host. An application keeps one
retained release, so the next deploy stops the one before. A stopped
release can still be rolled back to: the rollback starts it again and
moves traffic when it is ready. [The daemon](../howto/daemon.md#releases)
gives the commands and the flags that change the window.

## What keeps a release running

A release runs while it is:

- the application's serving release;

- held, deployed with `--hold`, until a promotion;

- named in a route's traffic policy, for a share (even 0) or a client
  class, by an active overlay, or by an overlay's warm-up;

- a rollout's candidate;

- in its sticky grace, after it leaves a sticky route;

- retained, within its window.

When none of these holds, it drains and is retained, as after a deploy.

## Moving traffic

Moving traffic between running releases, a rollback to a retained one
included, changes only where the edge sends requests, and restarts no
process.

- **A deploy** moves all traffic to the new release once it is ready.

- **Hold and promote**: `muructl deploy --hold` starts a release with
  no traffic, previews check it, and `muructl rollout bluegreen` moves
  all traffic to it.

- **A canary**: `muructl rollout canary` gives the release a growing
  share, judged at each step.

- **A split or a cohort**: a route's `traffic` table gives releases a
  share of clients, or a [client class](../howto/client-classes.md) a
  release of its own. A share of 0 is a dark launch, reached by preview.

- **Routes on different releases**: a route whose policy gives one
  release 100% stays on it while deploys move the others.

### Which release a request reaches

The edge matches the request to a route, which names an application,
and takes the first of these that applies:

1. **A preview.** A `Muru-Preview` header or `muru_preview` cookie
   carrying a release's id and its preview secret, from `muructl
   preview`, reaches that release: the serving one, one the policy
   names, or a held one. This works on any route.

2. **A client class** that the policy's `classes` gives a release.

3. **A sticky cookie.** With `sticky = true`, the `muru_release` cookie
   brings a client back to its release while that release still serves
   the route or is in its sticky grace (10 minutes by default).

4. **The split.** The client's key, by default the `muru_id` cookie the
   edge issues, is hashed with the route's salt to one of 10,000
   buckets. Each release in the split owns a range of them, the newest
   at the top.

5. **The serving release**, for everything else.

A client's bucket depends only on its key and the salt, so it is the
same on every request and in every edge process, and a client in a
canary at 10% is still in it at 50%. A route's salt is its host and
path unless it names one, so two routes split the same clients
differently. [Traffic between releases](../howto/traffic.md) covers the
policy's keys and previews.

## Rollouts and their gates

```console
$ muructl rollout canary shop@r2 --steps 10,50 --hold 5m --wait
muru: rollout 1 of shop@r2 started against r1: step 1 of 2: 10% for 5m
muru: rollout 1 running step 2 of 2: 50% for 5m
muru: rollout 1 promoted: every step passed its gates
```

Each step gives the candidate its share on the application's routes,
and is judged on the requests served since then against the baseline,
the release serving the rest. A gate fails only when the candidate is
over its limit and worse than the baseline, so a fault both share, such
as a database outage, does not roll it back. The request gates wait
for `--min-requests` in the step; a worker crash or timeout kill, or a
failed probe, counts at once.

A failing gate rolls back at once. The candidate leaves traffic and is
kept for 10 minutes for its logs and workers to be looked at, beside
the retained release, which stays warm. `muructl rollout status` shows
where a rollout stands, and the events run from `rollout.started` to
`rollout.completed` or `rollout.rolled_back`.
[Rollouts](../howto/rollouts.md) lists the gates and commands.

## Overlays

An overlay is a named piece of configuration laid over routes and
applications while it is active: a read-only site during a backup, a
maintenance page, a switch to a release at a set time, more workers for
a busy hour. It is turned on by hand, by a schedule, by a
[condition](../howto/conditions.md) or by a webhook. The configuration
underneath is not edited, so when the overlay ends the routes are as
they would have been without it. While one pins or splits a route's
traffic, a rollout of the application waits.

Two overlays may set the same field only with different priorities,
and the higher one's value stands. One with `freeze_deploys` refuses
the application's deploys and rollouts unless overridden; rolling back
is never frozen. `muructl deployment show --effective` shows the
configuration with the active overlays applied, and which set what.
[Overlays](../howto/overlays.md) says what an overlay can change.

A rollout's current share, a `muructl scale` pin, and a floor or cap
from `scale --min` or `--cap` are left out of `muructl deployment
export`, so applying a file does not undo them. [Three kinds of
configuration](configuration.md#deployments) describes the files.

## Two releases, one database

During a canary, a split, a sticky grace or a preview, and for the
moments of a switch, two releases serve requests against the same
databases, caches and queues. Muru does not make that safe. A change to
shared state has to work with both: a migration that adds before it
removes (expand, deploy, then contract once no release uses the old
form), and cache entries and message formats both releases can read.
[Database migrations](../howto/migrations.md) shows the steps.
