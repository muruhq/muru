---
status: accepted
date: 2026-12-06
---

# ADR 0119: The daemon keeps a store of sources, filled through the admin API

## Context and problem statement

A release's source was a directory on the daemon's machine, read as
given. A caller that is not on that machine, a control plane or a CI
job, had no way to give a release its code, and muru-hosting ran a
service of its own beside each daemon to unpack an archive where the
daemon could read it. A caller on the machine had the opposite trouble:
the directory it named was its working tree, so every release made from
it, an earlier one a rollback returns to among them, ran whatever the
tree held at the moment a worker started. ADR 0105 settled what the
archive of a project's source is. How does the daemon take one, where
does it keep it, who may write to it and when does it go? Section 8.9;
issue 865.

## Decision drivers

- A release made from an uploaded source runs that code for as long as
  the release exists.

- A retried upload is harmless, and an unchanged tree costs nothing to
  deploy again.

- Nothing to clean up by hand, and nothing left by an upload that is
  refused or abandoned.

- One application's release user never reads another application's
  code.

- An archive from an untrusted caller writes nowhere but its own tree.

- A file that names a directory still means what it meant.

## Considered options

Where a source is kept:

- `STATE/sources/APP/DIGEST`, a store for each application.

- `STATE/sources/DIGEST`, shared by every application.

Who may write to the stored tree:

- Nobody: read-only, owned by the daemon's user, readable by the
  release's.

- The release's user, as a directory given by path is.

A source no release uses:

- The daemon removes it once it is an hour old, at start and after each
  removal of releases.

- The upload and the deploy are one call.

- A command removes them.

How a deploy names one:

- A field of its own, `stored_source`, and `source = { stored = "..." }`
  in an applied file.

- A prefixed string in the `source` field.

The size limit:

- A key in the daemon's file, 1 GiB when not set.

- No limit under a user daemon.

The archive:

- Not kept beside the tree.

- Kept, so the digest can be checked again.

The command line:

- `muructl release list` and `release show` include a release's stored
  source, and `muructl source stored [APP]` lists the store.

- A `muructl source store` group with `list`, `show` and `remove`.

## Decision outcome

Chosen: the first option of each, as issue 865 recommended.

**A store for each application.** It is read and removed as the
application's releases are: `muructl app remove` clears it with the
application, and the count of releases using a source never crosses
applications. A shared store would have to be readable by every release
user that might use a tree.

**Read-only.** Directories are 0555 and files 0444, or 0555 when the
archive marks them executable, owned by the daemon's user. They are
readable by all, as a built environment under `STATE/envs` is, which is
what lets a release user other than the daemon's read them; the state
directory's own mode is what keeps other users of the machine out.
A release that writes beside its code, Django's default `db.sqlite3`
being the common one, fails at the write. A writable copy would give
each release a database of its own and a rollback would bring old data
back without a word.

**Unused after an hour.** A source is removed at once with the last
release that names it, and its bytes are counted in what that removal
reports. One that no release names, because its deploy failed or never
came, goes an hour after it was last stored or asked for. The clock is
the modification time of the source's record, which an upload of a
digest already held sets again, so a deploy that follows a check of an
old unused source is not raced by the sweep. One call for upload and
deploy would have no unused sources, and could not serve `PlanDeploy`
or an applied file.

**A field of its own.** A path and a digest are told apart by where
they are written. `sources:sha256:...` in the directory's field would
sit beside `source:`, which is already a place's prefix.

**1 GiB, by a key.** `max_source_size` holds the archive and the
unpacked tree to one figure, checked as the bytes arrive and as the
tree is written. A user daemon has the same rule.

**The archive is not kept.** The tree is read-only, so it remains what
the digest names, at half the disk.

**No command removes a source.** The daemon does, by the two rules
above.

Details fixed by the implementation:

- The upload is one client-streaming call, `StoreSource`: a header
  (application, digest, size, the directory packed from) and then the
  bytes. A header with `check` set asks whether the digest is held and
  stores nothing, so a caller with an unchanged tree sends no archive.

- An upload is spooled and unpacked in `.incoming-PID-N` inside the
  application's store and renamed into place, so a tree is whole or
  absent. Whatever ends the upload removes the directory, and a daemon
  that starts removes those an earlier one left.

- The unpacker refuses absolute paths, `..`, a path repeated or passing
  through a link, a link whose target is absolute or leads out of the
  tree, and every entry that is not a regular file, a directory or a
  symbolic link, hard links included. Modes are not taken from the
  archive beyond the owner's execute bit.

- A record, `DIGEST.json` beside the tree, holds what the listing
  shows, so the store needs no table in the state store and a source is
  known by what is on disk.

- A release records the digest, and its source directory is the stored
  tree, so builds, workers, commands, the plan and the export read it
  as they read any source.

### Consequences

- Good: a release made from a stored source is fixed, and a rollback to
  it runs its code.

- Good: remote callers need no helper beside the daemon; muru-hosting's
  `Sources` service can go.

- Good: the disk a source takes is listed and returns without anyone
  asking.

- Bad: a project that writes into its own directory does not run from a
  stored source until it writes to its data directory.

- Bad: a tree deployed as two applications is stored twice.

- Neutral: the call is reached over the admin API's Unix socket alone
  until the network listener of issue 146.

## More information

Related: [ADR 0105](0105-a-projects-source-is-packed-as-a-plain-tar-of-its-files-alone.md),
[ADR 0113](0113-the-daemon-prunes-to-keep-releases-when-a-release-takes-the-traffic.md).
`muructl deploy --snapshot` (issue 1206) is the first caller.
