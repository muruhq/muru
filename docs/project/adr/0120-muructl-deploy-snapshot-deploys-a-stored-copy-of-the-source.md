---
status: superseded in part by ADR 0122
date: 2026-12-06
---

# ADR 0120: muructl deploy --snapshot deploys a stored copy of the source

## Context and problem statement

`muructl deploy` on the daemon's machine names the source directory,
and the release runs from it in place. For a working directory that
means a release is not a fixed thing: a template, a static file or a
module first imported later changes under the serving release when it
is edited, a rollback returns to an earlier release's settings and the
directory's present code, and `muructl restart` runs edited code or not
by `preload`. The daemon on a developer's machine is best used as a
staging environment is, for work that is finished, while the next piece
of work goes on in the same directory under `muructl run` or a detour.
The daemon now stores sources (ADR 0119). How does a deploy from a
directory use the store? Section 9.18; issue 1206.

## Decision drivers

- A release made this way does not change when the directory does, and
  a rollback to it runs its code.

- What is deployed is what `muructl source pack` packs, so a local
  deploy and one from another machine agree.

- What runs is what the snapshot holds, its dependencies included.

- Deploys that work today keep working.

- One `muru.deploy.toml` serves `muructl deploy` and `muructl apply`.

## Considered options

The name: `--snapshot`; `--pack`; `--checkpoint`; `--copy`.

Where the key goes: the top of `muru.deploy.toml`; the `[app.NAME]`
table; the project's `[tool.muru]`; the daemon's file.

The default: off; on whenever the source has a `uv.lock`.

The environment: always built from `uv.lock`; the directory's `.venv`
used in place; the `.venv` copied with the source.

How the source reaches the daemon: muructl packs and uploads through
`StoreSource`; muructl copies files into the state directory; the
daemon is given the directory and packs it.

Relative paths: the project's own from the stored source and the deploy
file's from its directory; everything from the stored source.

`muructl apply` and the key: accepted and ignored; refused; apply packs
each declared release's source.

## Decision outcome

Chosen: the first option of each, as issue 1206 recommended.

**`--snapshot`, `--no-snapshot` and the key `snapshot`.** The word says
what is got: the source as it was. `--pack` names the means, and
`--checkpoint` reads as saved process state.

**At the top of `muru.deploy.toml`.** Like `deployment`, the key says
how `muructl deploy` treats the project. It is no setting of the
application, which `muructl app set` could make and an apply would
read.

**Off by default.** A project with no `uv.lock` cannot be deployed as a
snapshot, so on by default would stop deploys that work. On by default
for a project with a lock is the likely end, to be looked at once the
option has been used.

**The environment is built from the lock.** The deploy sets
`build.when = "always"`, and the release records it. A source with no
lock is refused, naming `uv lock`, and so are `--build never` and a
build table that says `never`. The directory's `.venv` holds the
project as an editable install, so with a `src` layout the release
would import the directory's code and the snapshot would hold code that
is not what runs.

**muructl packs and uploads.** It is the path a deploy to another
machine takes (issue 1148). The daemon sets the copy's owner and modes,
so a system daemon's release user can read it, and the daemon needs no
access to the directory.

**The project's paths from the copy, the file's from its directory.**
A place's default and a `[[static]]` directory are the project's code
and go with the release. A binding in `muru.deploy.toml` is one
machine's statement and keeps the rule every applied file has.

**`muructl apply` ignores the key** and says so on `--dry-run`. An
apply deploys the releases a file declares, each with the source it
names, and a declared release can name a stored source itself.

Three points go beyond what the issue settled:

- **A managed HTTP release is refused as a snapshot.** A release made
  with `--server` has no environment built for it, so a snapshot would
  hold no server to run. The refusal names `--no-snapshot`, and
  issue 1209 asks whether such a release should have one built.

- **A `[[static]]` directory that the snapshot does not hold refuses
  the deploy.** The issue asked that the dry run name what the ignore
  files leave out where a `[[static]]` entry or a place points into
  it. For a `[[static]]` entry the release would be made and every
  request for its files answered as not found, so the deploy is
  refused, real or dry, naming `include` of `[tool.muru.pack]` and
  `static:`. A place's default left out is a warning, since the place
  may be bound for the application.

- **The dry run stores nothing, by a field of the plan's own.**
  `PlanDeploy` takes the directory and `planned_source`, the digest the
  source would be stored under, plans from the directory and reports
  the release under the stored tree's path. Storing in order to plan
  would make a dry run change the daemon.

Details fixed by the implementation:

- muructl packs to a temporary file, asks whether the daemon holds the
  digest with `StoreSource`'s `check`, and sends the archive in 1 MiB
  pieces only when it does not.

- The checks that need no daemon, the lock, the build mode and the
  kind, are made before the pack is sent, so a refused snapshot stores
  nothing.

- `muru.deploy.toml` is among the files packed, so a change to it gives
  a new digest. It is small, and leaving it out would make the pack
  differ from `muructl source pack`'s.

### Consequences

- Good: a release from a working directory is fixed, and a rollback
  returns to its code.

- Good: a deploy goes through what a release needs: everything is in
  what is packed, and the environment is what the lock says.

- Good: an unchanged tree deployed again stores nothing.

- Bad: each snapshot release builds an environment, where a deploy in
  place could use the directory's `.venv`.

- Bad: a project that writes into its own directory fails as a
  snapshot until it writes to its data directory.

- Neutral: two ways to deploy a directory, chosen by a key.

## More information

Related: [ADR 0119](0119-the-daemon-keeps-a-store-of-sources.md),
[ADR 0105](0105-a-projects-source-is-packed-as-a-plain-tar-of-its-files-alone.md),
[ADR 0112](0112-muructl-deploy-reads-the-applications-table-of-the-file-beside-its-source.md).

The refusal of a managed HTTP release as a snapshot is superseded by
[ADR 0122](0122-a-managed-http-release-can-be-deployed-as-a-snapshot.md):
a managed server has an environment built from the snapshot's
`uv.lock` and can be deployed as one. The rest of the record stands.
