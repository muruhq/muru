---
status: superseded in part by ADR 0133
date: 2026-12-08
---

# ADR 0129: The Admin API sets the values of a writable file store

## Context and problem statement

A client that operates a daemon only through the Admin API can bind a
secret to a store and key and cannot give it a value. `muructl secret`
writes a file store's directory on the daemon's own machine and
nowhere else. A control plane that reaches each daemon through the API
alone, with no shell on its machine, has no way to hand an application
a credential, and a key that is bound and has no value is found only
when the release fails to start. Section 10.8; issue 1228.

## Decision drivers

- No value in an answer, an event, a log, the state store, an export
  or a dry run.

- The daemon writes with its own rights for a remote caller, so what a
  call may reach is the daemon's to bound.

- A project is the same on a laptop, in a container and under a
  daemon: it names its secrets, and the mode binds them (ADR 0123).

- A client need not know how the operator lays out keys.

## Considered options

- Plain values in an application's settings.

- A store another system writes, such as a mounted Kubernetes Secret,
  or an exec store that asks the control plane.

- Calls of the Admin API that set, remove and list the values of a
  file store.

## Decision outcome

Chosen option: "calls of the Admin API", `SetSecret`, `RemoveSecret`
and `ListSecrets`, because the value stays in the one place Muru
already keeps it and reads it from.

- **A call names** a store and a key, or an application and a secret
  by the name its project gives it. For the second the daemon finds
  the store and key as a deploy does, from the application's binding
  and then `[secrets.default]`.

- **Only a file store marked `writable = true`** is written. The key
  is false by default and refused on an env or exec store.

- **Keys and values are checked in one helper,** for every call, a
  removal included. A value is text, not empty, with the ends of lines
  after it removed, and at most 65536 bytes, and replaces the old one
  by a rename.

- **Each change is an event,** `secret.set` or `secret.removed`,
  naming the store and the key.

- **The listing** gives each key, when it was last set and the
  applications' secrets that reach it, and for an application each of
  its secrets and where it is kept.

- **`muructl secret` uses the calls** when a daemon is reached and
  writes the files with the same helper only when none runs.

- **A deploy and its dry run refuse** a secret bound to a key of a
  file or env store that has no value, naming the secret, its
  variables and the key. An exec store is not run until the release
  starts.

- **A changed value reaches the workers with a new release.** Nothing
  starts a release's host again to read its secrets.

- **A secret the project does not name is not set this way.**

### Consequences

- Good: a control plane gives a site its credentials through the one
  interface it has, and its dry run says which the site lacks.

- Good: one path checks a key and writes a value, for the command
  line and the API.

- Bad: with a daemon running, `muructl secret set` on a store that is
  not marked writable is refused, where it once wrote the file.

- Bad: a deploy that names a secret used only by a command is refused
  until that secret has a value.

- Bad: rotating a value takes a deploy.

## More information

Issue 1228, with issues 1226, 1243, 1244, 1245 and 1246. Section 10.8
and appendix B. [ADR 0123](0123-the-configuration-model.md) (names and
bindings), [ADR 0128](0128-the-key-of-the-secret-default-is-a-template.md)
(the default's key). Roles for the calls wait for issue 146, and seeing
what changed since a release started is issue 1057.

The `writable` key, and with it the rule that only a store so marked is
written, is superseded by
[ADR 0133](0133-a-file-secret-store-has-no-writable-key.md): any file
store is written, and a directory that cannot be is refused when the
write is tried. The rest of the decision stands.
