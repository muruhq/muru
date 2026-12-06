---
status: accepted
date: 2026-12-05
---

# ADR 0112: muructl deploy reads the application's table of the file beside its source

## Context and problem statement

A file for `muructl apply` kept beside a project's code is named
`muru.deploy.toml` (ADR 0079), but only `muructl apply -f` read it, when
named. `muructl deploy` took the application's name as a required
argument and its settings from flags, and what only an applied file
holds had no home under it: a place or a value the project declares
with no default is bound in `[app.NAME.places]` and `[app.NAME.vars]`,
which no flag sets, and the settings `muructl app set` makes are
recorded nowhere beside the project. Going from `muructl run` to a
daemon was therefore not `muructl up` and `muructl deploy`. What does
`muructl deploy` read, and from where? Sections 9.1 and 10.4; issue
1200.

## Decision drivers

- A project deploys with `muructl deploy` and no arguments.

- What the deployment needs is recorded in a file beside the project,
  and not typed at a terminal.

- A file means one thing however it is read: `muructl apply` and
  `muructl deploy` must not disagree about a table both take.

- A deploy never removes what it did not make, and never leaves
  something it made that nothing would remove.

## Considered options

- `muructl deploy` reads the `deployment` key and its own application's
  table of the `muru.deploy.toml` in the source directory, and refuses
  the rest.

- `muructl apply` defaults to `./muru.deploy.toml`.

- `--place` and `--var` flags on `muructl deploy` and `muructl app set`.

- `muructl deploy` applies the whole file, hosts and routes included.

## Decision outcome

Chosen option: "`muructl deploy` reads the `deployment` key and its own
application's table", because it gives the bindings and settings a
recorded home under the command a developer uses, and takes from the
file only what a deploy can own. A default file for `apply` does
nothing for `deploy`. Flags bind a place at a terminal, where nothing
records it. Applying the whole file would have a deploy create hosts
and routes it cannot say when to remove, and a development host name
carried to production would switch the daemon to routing by name and
cut the real one off; local names come from the automatic `.localhost`
names instead (issue 1198).

The daemon writes the table as an apply without `--prune` of the key
and the table alone would, before it makes the release, so the
ownership rules, the checks and the wording are the apply's own. The
table states the application's settings in full, as under an apply
(ADR 0082), and the release is resolved from the deploy's flags, the
file's table, the source's `[tool.muru]` and the defaults.

A release table is refused, with `serving`: a deploy makes its own
release, and an `apply --prune` of the same file would remove every
release a deploy made, since the file does not declare them. A table
of another application is refused naming both. Hosts, routes,
upstreams, services, overlays, client classes, rate limits and
conditions are refused until it is settled how a deploy would prune
them.

The application's name is optional, worked out from the project as
`muructl run`, `muructl serve` and `muructl open` work it out. One
argument that is a directory and not a valid application name is the
source, so `muructl deploy ../blog` deploys that project.

`-f FILE` reads another file and `--no-file` none, for a production
deploy from a project whose file is for local use.

### Consequences

- Good: `muructl up` and `muructl deploy` take a project from
  `muructl run` to a daemon, places and values with no default
  included.

- Good: the file `muructl deploy` reads is one `muructl apply` takes
  unchanged.

- Bad: a setting made with `muructl app set` is removed by the next
  deploy that reads a file leaving it out. `muructl app set` says so.

- Bad: a file with release tables, written by `muructl render`, cannot
  be used with `muructl deploy`; it is for `muructl apply`.

- Bad: the file's table is written before the release starts, so a
  release that fails to start leaves the application's settings as the
  file has them.

## More information

Specification section 10.4 and appendix A. Builds on
[ADR 0079](0079-the-daemons-configuration-and-deployments-are-separate-documents.md)
for the file's name and format,
[ADR 0080](0080-named-deployments.md)
for ownership and
[ADR 0082](0082-files-and-commands-on-the-same-application.md) for a
file stating a table in full. Issues #1200, #1198 and #1201.
