---
status: accepted
date: 2026-12-03
---

# ADR 0104: A tool built on Muru is a muructl command by its name, and keeps its settings beside Muru's

## Context and problem statement

A tool that extends the workflow around a Muru project, such as a client
of a hosting control plane, had no way to be part of `muructl`:
`muructl hosting` was an unrecognized subcommand, so the tool was a
second command, found and learned apart, although its user is working on
the same project with the same settings. Such a tool also needs
settings of its own for a project, and a project's settings refuse a
table Muru does not know: `[tool.muru.hosting]` is an unknown field. A
project that uses `pyproject.toml` can give the tool a table of its own
there, and a project that uses `muru.toml` had no such place. How does
a tool become a command of muructl, and where do its settings for a
project belong? Section 13.14, issue 1145.

## Decision drivers

- A tool need not be Python, and muructl is a binary: nothing can be
  loaded into it.

- A built-in command must never be shadowed by a file on `PATH`.

- A tool installed into the same environment as muructl should be found
  without a change to `PATH`.

- The tool must be able to run the same muructl it was run by, and know
  its version.

- Every key of a file Muru reads is Muru's, checked and refused when
  unknown (ADR 0051): a mistyped table is reported, never ignored.

- What a project's settings hold is recorded in a release and sent to a
  daemon. A tool's settings are not the application's.

## Considered options

For becoming a command:

- `muructl NAME` runs an executable `muructl-NAME`, found beside
  muructl and then on `PATH`.

- Plugins as Python entry points.

- The tool's commands built into muructl.

For the settings:

- A convention with nothing reserved in Muru's tables: a
  `[tool.muru-NAME]` table in `pyproject.toml`, and a `muru.NAME.toml`
  file beside a `muru.toml`.

- A reserved table Muru ignores: `[tool.muru.ext.NAME]`, and
  `[ext.NAME]` in a `muru.toml`.

## Decision outcome

Chosen option for becoming a command: an executable named
`muructl-NAME`, because it needs no registration, works for a tool in
any language, and is what users of other command line tools with
external subcommands expect. It is looked for beside the muructl that
was run, and beside the file that muructl links to when it is a
symbolic link, then on `PATH`. The lookup is made only for a first
argument that is not a command of muructl's, so a built-in always wins.
muructl execs the command, so its streams, signals and exit status are
its own, and tells it `MURUCTL`, `MURUCTL_VERSION`, and, when the
current directory is a project, `MURU_PROJECT` and `MURU_PROJECT_FILE`.

Chosen option for the settings: the convention, because it keeps
Muru's tables strict and keeps a tool's settings out of what Muru
validates, records in a release and sends to a daemon. In
`pyproject.toml` the `tool` table already gives each tool a table by
its name, and `[tool.muru-NAME]` sits beside `[tool.muru]`. A project
that uses `muru.toml` has chosen a file of Muru's settings alone, and
the tool's go in a file named as `muru.local.toml` is: `muru.NAME.toml`
beside it. `MURU_PROJECT_FILE` tells the tool which of the two the
project uses, so it does not repeat Muru's rule for which file wins.

A reserved table was rejected because it makes one table of Muru's file
something Muru does not check, where a mistyped `[tool.muru.ext]` key
and a mistyped tool name are both silent; because the table would
travel with the settings into release records, `muructl render` and
exports unless every reader stripped it; and because the tool gains
nothing it cannot have from a table or file of its own.

### Consequences

- Good: `muructl hosting deploy` is the tool, with its own help, beside
  `muructl run` and `muructl deploy`, and `muructl help` lists it.

- Good: a tool installed into the environment muructl is in is found
  with nothing on `PATH`.

- Good: Muru's settings stay strict, and a tool's settings never reach a
  daemon.

- Bad: a project that uses `muru.toml` has one more file for each tool
  with settings.

- Bad: a command Muru adds later takes its name from an external
  command of the same name. The changelog names each new command, and
  the external one stays reachable as `muructl-NAME`.

- Bad: `local` cannot be an external command's name, since
  `muru.local.toml` is Muru's own file.

- Bad: the lookup beside muructl trusts the directory muructl is
  installed in, as running muructl from it already does.

## More information

Issue 1145, raised from muru-hosting, whose command line tool is
`muructl hosting`. Section 13.14 of the specification. ADR 0051 for
whose a file's keys are. Section 13.15 and issue 1146 for the project's
settings as JSON, which a tool reads in place of the files.
