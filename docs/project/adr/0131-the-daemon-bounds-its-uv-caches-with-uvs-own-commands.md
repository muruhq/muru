---
status: accepted
date: 2026-12-09
---

# ADR 0131: The daemon bounds its uv caches with uv's own commands

## Context and problem statement

The daemon builds every release's environment with a uv cache of its
own for each user releases run as, and nothing removed anything from
one, so it grew for the life of the node: every dependency bump leaves
the version before, and `uv cache prune` keeps it. A hosted site inside
a storage limit and a user daemon beside the user's own uv cache both
pay for that. How does the daemon keep a cache within bounds, and how
does it know what to remove? Section 8.2; issue 1257. ADR 0130 prunes
the rest of the cache.

## Decision drivers

- Nothing changes for a daemon that does not ask.

- The daemon does not depend on how uv lays its cache out, which
  changes between uv versions.

- What a kept release needs should not be downloaded again at every
  deploy.

- A cache is never cleaned under a build.

- A site that wants a hard bound can have one.

## Considered options

- A table `[daemon.uv_cache]` with a mode (keep, prune by what kept
  locks name, or a cache for each build), a size and an age, all
  carried out with `uv cache clean` and `uv cache prune`.

- One key that runs `uv cache prune` after releases are removed.

- Removing the cache's files with a single link directly.

- A whole clean after every removal.

## Decision outcome

Chosen option: "a table with a mode, a size and an age", because each
of the others fails a driver. `uv cache prune` alone keeps old versions
of packages, so it does not stop the growth. Removing single-link files
is exact and edits uv's layout. A whole clean after every removal makes
every deploy download everything under `keep_releases`, which
`per-build` gives more simply to a site that wants it.

Only uv changes a cache. The daemon reads it, by walking it and reading
link counts, to know how much only the cache holds, which is both what
`max_size` limits and what a clean gave back.

What a clean by lock removes comes from a record. As each build on a
shared cache begins the daemon records what its lock names; a clean
takes the packages that builds of gone releases named at versions no
build of a kept release names. The issue reads the locks of the
releases as they are removed. The record was chosen over that because
a removed release's source may already be gone when the clean runs, a
clean that fails is tried again at the next removal with nothing lost,
and a clean by hand has something to work from: under `keep`, removals
leave their builds recorded, and `muructl cache prune daemon --uv`
cleans what they left. A release built before the record was kept has
none, and the limits bound what it leaves.

Each cache has a lock that builds share and a clean holds alone, taken
by a build before it creates the cache's directory. uv is never given
`--force`.

The cache of one build is beside the environment, in the application's
directory of environments, and not under `uv-cache`, so that it is on
the environment's file system whatever is mounted where.

`uv cache clean NAME` was checked with uv 0.13.5: it removes wheels
built from source distributions and from git dependencies, and leaves
the clone of a git repository and packages downloaded only as build
requirements. Those go with a whole clean.

### Consequences

- Good: a node chooses between fast deploys within a bound and the
  least disk, and a node that sets nothing is unchanged.

- Good: the bytes an event reports are those given back, not uv's
  figure.

- Bad: `uv cache clean NAME` takes every version of a package, the one
  a kept release uses among them, so the next build that needs it
  downloads it again. The environments keep their files.

- Bad: with `offline = true` a build installs only from the cache, and
  what was cleaned cannot be installed again there.

- Bad: a walk of the cache after each build and each removal, where a
  size is set.

- Bad: a shared cache from before `per-build` was chosen stays until
  cleaned by hand.

## More information

Specification sections 8.2 and 13.8. ADR 0130. Issues #1257 and #1202.
