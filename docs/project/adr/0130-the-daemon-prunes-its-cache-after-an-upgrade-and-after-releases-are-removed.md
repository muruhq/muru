---
status: accepted
date: 2026-12-09
---

# ADR 0130: The daemon prunes its cache after an upgrade and after releases are removed

## Context and problem statement

ADR 0113 has the daemon keep a set number of releases without being
asked, and left the cache out: runtime libraries for versions of Muru
other than the running one and downloaded Pythons no release uses were
removed only by `muructl cache prune`, run by hand. A node nobody logs
into, a hosted site inside a storage limit or a user daemon left running
for months, keeps them until someone runs the command. When does the
daemon prune its cache, and how is it told to? Section 13.8; issue
1202.

## Decision drivers

- Nothing changes for a daemon that does not ask.

- What a prune removes is the same however it is started.

- A prune runs when something can have gone stale, and not otherwise.

- A failure to prune fails nothing else.

## Considered options

- A key in `[daemon]`, `prune_cache`, with a prune at a start as
  another version and after releases are removed.

- A schedule, as a cron expression.

- A command an application or the node declares, run on a schedule.

## Decision outcome

Chosen option: "`prune_cache` with a prune at the two moments", because
the cache goes stale at those moments only. An upgrade leaves the
runtime libraries of the version before, and a removed release may have
been the last user of a Python or of a runtime library. A schedule
either runs when nothing changed or leaves a stale cache until it comes
round, and a declared command runs as a user that cannot reach a system
daemon's admin socket, or belongs to one application when the cache is
the node's.

The daemon knows it starts after an upgrade by the version of the
daemon that last ran, which the state store keeps and every start
writes, whatever the setting. A state directory with no version
recorded counts as upgraded: it was last run by a Muru that kept no
record, or by none, where a prune finds nothing.

Every path that removes a release tells one task, which waits for the
lock that applies and removals hold and then prunes once, so an action
that removes many releases is followed by one prune. An application
removed is among those paths, though the issue names only the removal
of releases, since its releases go with it.

The prune is the one `muructl cache prune daemon` makes. A prune that
removed something is a `cache.pruned` event with what went, the bytes
given back and why it ran, raised by the PruneCache handler too; a
failure is a `cache.prune_failed` warning.

### Consequences

- Good: a node states one key and its cache stays as small as its
  releases allow.

- Good: a prune by hand and one by policy are recorded the same way.

- Bad: a setting turned on by a reload prunes nothing until the next
  removal or upgrade; `muructl cache prune daemon` does it at once.

- Bad: the state store gains a table for what the node remembers of
  itself, and its schema a version.

## More information

Specification sections 13.8 and 9.1. ADR 0113. Issues #1202 and #1257.
