---
status: accepted
date: 2026-12-06
---

# ADR 0122: A managed HTTP release can be deployed as a snapshot

## Context and problem statement

ADR 0120 refused `muructl deploy --snapshot` for a managed HTTP release
(`--server`): a snapshot holds no `.venv` and its environment is built
from `uv.lock`, and a managed server had no environment built for it,
so a snapshot would hold the code and nothing to run it with. Issue
1215 gives a managed server an environment chosen as a workers
release's is: the source's `.venv`, or one built from `uv.lock` under
`build.when`. Should a managed server now be deployed as a snapshot?
Sections 9.9 and 9.18; issue 1209.

## Decision drivers

- A deploy of a managed server should get what a snapshot gives a
  workers release: a release that does not change when the directory
  does, and a rollback that runs its code.

- What runs is what the lock installs, as for every snapshot.

- Muru does not try to protect a user from every mistake in a command
  it does not interpret.

## Considered options

- Keep the refusal.

- Allow the snapshot, with its environment built from the lock, and
  check that the command names something the lock installs.

- Allow the snapshot, with its environment built from the lock, and
  check nothing of the command.

## Decision outcome

Chosen: "allow the snapshot and check nothing of the command", as
issue 1209 decided on 2026-12-06.

A snapshot of a managed server is made as any snapshot is. The deploy
sets `build.when = "always"`, the daemon builds the environment from
the snapshot's `uv.lock` into `STATE/envs/APP/RELEASE`, and the
release runs on it: the environment's `bin` is first on the instances'
`PATH` and `VIRTUAL_ENV` names it, so a bare `gunicorn` in the command
runs the copy the lock installed.

Muru does not check the command. A server missing from the lock, or a
command written `.venv/bin/gunicorn` that the stored copy does not
hold, fails to start, and the release's log says why. A command is a
template that may name a place, a variable or a wrapper script, so a
check would either refuse commands that work or let through ones that
do not.

The other refusals of a snapshot stand for every kind of release: a
source with no `uv.lock`, a lock that the pack leaves out, and
`--build never` or `when = "never"` in the project's build table.

This supersedes the point of ADR 0120 that refused a managed HTTP
release as a snapshot. The rest of ADR 0120 stands.

### Consequences

- Good: a managed server deployed from a working directory is fixed,
  and a rollback to it runs its code.

- Good: the server and its dependencies are those the lock names, as
  for every snapshot.

- Bad: a project whose server is not in its lock deploys and then
  fails to start, rather than being refused before anything is stored.

## More information

Related: [ADR 0120](0120-muructl-deploy-snapshot-deploys-a-stored-copy-of-the-source.md),
which this supersedes in part. Issues 1209 and 1215.
