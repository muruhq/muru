---
status: accepted
date: 2026-12-08
---

# ADR 0128: The key of the secret default is a template

## Context and problem statement

The key of `[secrets.default]` in the daemon's file names the key a
secret is read from when nothing else binds it. ADR 0123 gave it two
placeholders, `${app}` and `${name}`, replaced as plain text. They look
like the typed references of every other template (ADR 0098) and are
not: nothing reads the key as a template, so a mistyped `${ap}` is
kept as text and makes a key no store has, which is found only when a
release fails to start, and `$$` is two dollar signs. Section 10.8;
issue 1245.

## Decision drivers

- One reading of `${...}` wherever it is written (ADR 0098).

- A mistake in the daemon's file is refused when the file is read, not
  when a release starts.

- The application is named as every template names it (ADR 0127).

## Considered options

- Keep the placeholders and refuse any other `${...}` in the key.

- A template that takes `${app:name}` and `${secret:name}`.

- A template that takes every name of `${app:NAME}`, the deployment
  among them.

## Decision outcome

Chosen option: "a template that takes `${app:name}` and
`${secret:name}`", because it is the reading every other template has
and both values are known when a key is found.

- **A scope of its own.** The key is read as a template with the scope
  `SECRET_KEY`, which takes `${app:name}`, the reference of its own
  kind `${secret:name}`, and `$$`. A reference of any other kind, a
  name neither kind has, and a `$` that begins no reference refuse the
  daemon's file when it is read and on reload.

- **The key must hold `${secret:name}`,** so that two secrets are two
  keys, as before. A file store's key has no `/` and does not begin
  with a `.`.

- **The release, the revision and the deployment are not taken.** A
  key is found when an application's settings are resolved, before
  the release it is for exists, and the same key serves each release.

- **The old form is not read.** `${app}` and `${name}` are refused as
  any other mistaken reference is, with no message of their own. There
  are no users in alpha.

### Consequences

- Good: a mistyped reference in the key refuses the file and names the
  character it is at.

- Good: one syntax in the daemon's file and a project's.

- Bad: a daemon's file that holds the old form no longer loads.

- Bad: a default cannot keep the secrets of two deployments of one
  application's name apart.

## More information

Issue 1245. Section 10.8, with section 8.7.5. Supersedes the form of
the key in [ADR 0123](0123-the-configuration-model.md); the rest of
that record stands. ADR 0098 (typed references) and
[ADR 0127](0127-a-template-names-the-application-it-is-filled-for.md)
(`${app:NAME}`).
