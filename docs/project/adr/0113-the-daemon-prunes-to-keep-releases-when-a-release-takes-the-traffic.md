---
status: accepted
date: 2026-12-05
---

# ADR 0113: The daemon prunes to keep_releases when a release takes the traffic

## Context and problem statement

Muru never removed a release on its own: `muructl release prune --keep
N` did when asked. Every deploy adds a release with its environment,
bytecode and log, so a site deployed to often fills its volume unless
somebody prunes. A hosting control plane called PruneReleases itself
after each deploy, which is policy held outside the daemon, repeated by
every client and one more call that can fail after a deploy succeeded;
a developer deploying from a working directory under a user daemon has
nobody to do it at all. Where is the number of releases to keep said,
and when is it applied? Section 9.1; issue 1157.

## Decision drivers

- Nothing changes for a daemon that does not ask.

- The releases a prune never takes stay exactly those: one rule, however
  the prune is started.

- A project can carry its own number, and a node can give every
  application one.

- A failure to prune never fails a deploy.

## Considered options

- `keep_releases` on the application and as a node default, applied by
  the daemon after a release takes all of the application's traffic.

- A scheduled command of the application that runs `muructl release
  prune`.

- One retention table for releases, logs and the cache together.

## Decision outcome

Chosen option: "`keep_releases` on the application and as a node
default", because it is the smallest setting that removes the need for
a caller, and it reuses the prune there is. A scheduled command works
only under a user daemon, travels with every release and prunes on a
clock when the moment that matters is a deploy. A table for all three
waits on a trigger for the cache, which no deploy gives; the cache is
split out (issue 1202).

The number is `keep_releases` in `[app.NAME]`, kept with the
application's settings, and in `[daemon]` beside `keep_command_runs`.
The application's stands over the node's. It means what `--keep` means:
the newest N beside the serving, rollback, running and referenced
releases.

It is applied when a release has taken all of an application's
traffic, and again when a release of an application that serves stops.
The second trigger is needed because the release a switch replaces is
still retained or stopping when the traffic moves, so a prune at that
moment alone would always be one deploy behind.

The daemon calls its own PruneReleases handler, without `--force`, and
then removes orphaned logs. Logs go with the releases because a log
without its release is what fills a volume next, and an operator who
set a number has already said how much history to keep.

### Consequences

- Good: a node or a project states the number once, and every way a
  release comes to serve honours it.

- Good: the rules and the events of a prune are the same by hand and
  by policy.

- Bad: releases are removed without a question asked, once the setting
  is made. The default is to remove nothing.

- Bad: the orphaned logs removed are the node's, not only the
  application's, since that is what the existing prune of them does.

- Bad: the number counts beside the protected releases, so `keep_releases
  = 0` still leaves the serving and rollback releases.

## More information

Specification section 9.1 and appendix C. Issues #1157 and #1202.
