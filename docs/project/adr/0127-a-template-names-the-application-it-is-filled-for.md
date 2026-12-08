---
status: accepted
date: 2026-12-08
---

# ADR 0127: A template names the application it is filled for

## Context and problem statement

A template has no typed reference to the application it is filled for.
A project's `env` template reaches the application's name only through
the variable Muru sets, `${env:MURU_APP}`, and the release as
`${env:MURU_RELEASE}`. That works only where the template is filled
inside a process's environment. A template the operator writes in the
daemon's file and the daemon fills for each application, such as the
key of `[secrets.default]`, is filled outside any process, where
`${env:...}` would mean the daemon's own environment. The commit a
release came from and the deployment that owns the application have no
variable at all. Sections 8.7.1 to 8.7.3 and 9.14; ADR 0098; issue
1246.

## Decision drivers

- One reading of a reference wherever it is written (ADR 0098): the
  same text means the same thing in a project's template and in the
  daemon's file.

- A project fills the same text however it is run, by a daemon,
  `muructl run` or `muructl serve`.

- What Muru sets in a process's environment does not grow for each
  value a template may want.

## Considered options

- `${env:MURU_APP}` in the daemon's templates too, read as the
  variable the application will be given.

- A reference of one setting's own, such as `${secret:app}` in the key
  of `[secrets.default]`.

- A typed reference `${app:NAME}`, taken wherever a template is filled
  for one application.

## Decision outcome

Chosen option: "a typed reference `${app:NAME}`", because it is the
one form that reads the same in every template and needs no variable.

- **Four names.** `${app:name}`, `${app:release}`, `${app:revision}`
  (the `commit` of the release's metadata) and `${app:deployment}` (the
  deployment that owns the application). Any other name is refused
  when the configuration is read.

- **Where.** An `env` template of the project, of the application's
  settings, of a release, of a command and of a service; every command
  line; a var's value; and the daemon's templates that are filled for
  each application. A text filled for no application, an exec store's
  command or a node's own service, refuses it.

- **No new variables.** A project that wants the revision in its
  environment writes `SENTRY_RELEASE = { template = "${app:revision}"
  }` and so chooses the variable's name.

- **No commit is an empty revision,** said by `muructl deploy`, its dry
  run, `muructl release show`, the start of a run or a serve and
  `--print-config` when a template names it. `muructl run` takes the
  commit from the project's git checkout at start, and `muructl serve`
  from `--metadata commit=COMMIT` or `MURU_SERVE_METADATA_COMMIT`, so
  an image build can pass it.

- **Without deployments,** under `muructl run` and `muructl serve`,
  `${app:deployment}` is the application's name, the deployment a
  daemon gives an application nothing else places.

- **Filled when the release starts,** as every template is. A restart
  of the same release gives the same values.

### Consequences

- Good: a cache prefix, a tracing service name and a release reported
  to an error tracker are written once in the project and are right in
  every mode.

- Good: the daemon's own templates can name the application, which
  the key of `[secrets.default]` needs (issue 1245).

- Bad: a var's value is no longer plain text once it is resolved: what
  it names of its application is filled where the var is used, since
  one release of a run follows another with the vars resolved once.

- Bad: an empty revision is a gap a project finds only by reading what
  a deploy says.

## More information

Issue 1246. Section 8.7.5, with sections 8.7.1 to 8.7.3 and 9.14. ADR
0098 (typed references), ADR 0099 (named values), ADR 0123
(deployments). Host names and the path an application is mounted at
change without a new release and are not part of this record (issue
1247).
