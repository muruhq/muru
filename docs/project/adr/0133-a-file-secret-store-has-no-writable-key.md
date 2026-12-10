---
status: accepted
date: 2026-12-10
---

# ADR 0133: A file secret store has no writable key

## Context and problem statement

ADR 0129 gave the Admin API calls that set and remove the values of a
file secret store, and let them write only a store whose table says
`writable = true`, so that an operator chooses which stores a client of
the API may change. The same record sends `muructl secret` through the
API whenever a daemon is reached, so the key governed the store's owner
at a shell too: with the daemon running `muructl secret set` on an
unmarked store was refused, and with it stopped the same command wrote
the file. Section 10.8; issue 1253.

## Decision drivers

- A key that looks like access control and is not is worse than none:
  any client of the admin socket can deploy code that runs as the
  daemon's user, which reads and writes every store, until the API has
  roles (issue 146).

- One command gives one answer for one store, whether or not the
  daemon runs.

- The plain local case, a developer's own store on a user daemon,
  takes no extra step.

- A directory another tool fills must still be safe from Muru's
  writes.

## Considered options

- Keep `writable` for the API's callers and have the local command
  always write the files itself.

- Tell callers apart by the admin socket's peer credentials, and let
  the daemon's own user write any store.

- A key that marks a store Muru must not write.

- No key: any file store is written, and the file system says which
  cannot be.

## Decision outcome

Chosen option: "no key", because the file system already holds the
only fact the key could state, and cannot disagree with itself.

- **`writable` is not a key of `[secrets.store.NAME]`.** The table
  denies unknown keys, so a daemon's file that still has it is refused
  with the usual message. There are no users in alpha.

- **`SetSecret` and `RemoveSecret` change the values of any file
  store,** and refuse an env or exec store, whose values Muru does not
  keep. `ListSecrets` no longer says whether a store is written.

- **A directory that cannot be written is refused when the write is
  tried.** A write or a removal that fails with `EROFS`, `EACCES` or
  `EPERM` is refused with a message that names the store and its
  directory and says who cannot write it: the daemon's user through
  the API, the user running the command when `muructl secret` writes
  the files itself.

- **The operator keeps Muru out of a directory by the directory.** A
  store that Vault Agent, a sync job or a mounted Kubernetes Secret
  fills is mounted read-only, or owned by another user with no write
  permission for the daemon's.

- **An existing directory's owner bits are left alone.** The helper
  made every store's directory mode 0700 at each write, which gave
  back the write permission its owner had taken away. It now makes a
  directory that is not there with mode 0700, and for one that exists
  only removes the group's and others' bits.

- **The routing of `muructl secret` stands** as ADR 0129 has it:
  through the API when a daemon is reached, on the files with the same
  helper when none runs.

- **Who may set which secret** is for the Admin API's roles and remote
  access (issues 146 and 814), not a key of a store.

### Consequences

- Good: `muructl secret set` works on a file store as declared, with
  or without the daemon running, and the guides lose a line that was
  there only to make it work.

- Good: a refusal names what to mend, the directory, in place of a
  bare system error.

- Bad: a directory another tool fills that the daemon's user can write
  is written when a call names it. A key that marks such a store can
  be added if a setup turns up where permissions cannot do it.

- Bad: a file with `writable` must drop it. The hosting site's file
  does (muruhq/muru-hosting issue 96).

## More information

Section 10.8 and appendices A, B and C. Issues 1253 (this record) and
1228. Supersedes the `writable` key of
[ADR 0129](0129-the-admin-api-sets-the-values-of-a-writable-file-store.md),
whose other decisions stand.
