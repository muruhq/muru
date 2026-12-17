---
status: accepted
date: 2026-11-30
---

# ADR 0096: A project declares places by name and each way of running binds them

## Context and problem statement

An application often needs directories that are neither its source nor
one of the places Muru provides (`data:`, `media:`, `uploads:`,
`static:`, ADRs 0072 and 0073): data sets, reports, model files,
libraries of reference material. The only way to name one was an
absolute path, written again in every setting that needed it
(`sendfile_roots`, a static entry's `dir`) and copied by hand into an
environment variable for the application. That put one machine's layout
into the project, and it is why a root of `../reports` was written at
all (issue 1027). How does a project say which directories it needs
without saying where they are, and how does each way Muru runs say
where they are? Sections 4.9, 8.7 and 13.8; issue 1030.

## Decision drivers

- The project's shared settings name no machine's paths, so they mean
  the same under `muructl run`, `muructl serve` and the daemon, and an
  exported release applies on another node.

- A directory is named once, and every setting and every process that
  needs it refers to that name.

- A place that must be supplied is refused at start when it is not,
  with a message that says how to supply it, and a misspelled name is
  caught rather than read as a path.

- Naming a directory never widens what is served: only media is served
  from the data directory, whatever name leads there.

- Nothing new for the application to import: it works outside Muru.

## Considered options

- Absolute paths wherever a directory is needed, as before.

- Variables substituted into settings (`${REPORTS}/archive`).

- Named places: declared in the project, bound by each way of running,
  referred to as `NAME:` and `NAME:SUBDIR` in the form the places Muru
  provides already have.

## Decision outcome

Chosen option: "Named places", because it is the only one that keeps
the project's settings free of paths while leaving one obvious spot for
each machine's paths, and it extends a form configuration already has.
Substitution would make every setting a template and say nothing of
which directories a project needs.

**Declaring.** `[tool.muru.places]` (a `muru.toml`'s `[places]`) holds
one entry for each place: a string is its default, a table is `{ default
= ..., create = ..., mode = ... }`, and `{}` declares a place with no
default, which every way of running must bind. A default is a place
reference or a relative path in the source, never an absolute path. A
name is a lower-case identifier (`[a-z][a-z0-9_]*`); `source`, `media`,
`static`, `data`, `uploads`, `header` and `unix` are reserved. An
identifier followed by a colon is always a place reference, and one
that names no place is an error rather than a path; a path with a colon
in its first component is written `./x:y`.

**Binding.** A binding says where a place is and replaces the default;
it is an absolute path, a relative path or a place reference, or a
table `{ path = ..., create = ..., mode = ... }`.

| Where | Bound by, each over the one before | A relative binding is taken from |
| --- | --- | --- |
| `muructl run` | `[tool.muru.run.places]` (place references and relative paths in the project only), `[places]` in `muru.local.toml`, `--place NAME=DIR` | the project; the file's directory; where the command runs |
| `muructl serve` | `[serve.places]` in the project's file or the settings file, `MURU_SERVE_PLACE_NAME`, `--place NAME=DIR` | the project |
| The daemon | `[places]` in the daemon's configuration file, shared by every application, then `[app.NAME.places]` in a file `muructl apply` reads, for every release of the application | the file's directory |

A binding is the application's, shared by its releases as the data
directory is; a default in the source resolves against each release's
own source. An operator may bind a place the project does not declare,
for a static entry or an `env` value the operator adds. A bound place
that nothing declares and no setting uses is refused, with the closest
declared name. The daemon's machine-wide `[places]` are exempt, since
one application's place is not another's, and under the daemon an
application's binding is refused only when no release of the
application declares or uses it, so a binding one release still needs
does not block the next.

**Resolving.** Bindings replace defaults first, and each place then
resolves its reference, so the order they are written in does not
matter; a cycle is refused, naming the chain. What follows `NAME:` may
not climb out with `..`. A reference to a place is resolved when a
release starts, and when it is created under the daemon, so a moved
binding is followed by the releases started after it.

**Rule 3: absolute paths only in bindings.** A release's
`sendfile_roots`, a static entry's `dir`, `--sendfile-root`, `--static`
and a place's default refer to a place or are relative in the source.
An absolute path there is refused, naming the place to declare instead.
An upstream's `sendfile_roots` are the exception: an upstream belongs
to no project and is the operator's configuration already, so its roots
are absolute, relative to the file, or references to the daemon's
machine-wide places.

**Serving.** Naming a place does not serve it: a place is served only
when `sendfile_roots` or a static entry's `dir` refers to it, and the
check of what may be served (`check_served`) runs on the resolved
path. `data:` and `uploads:` may be a place's default or binding, so
the application is given a directory there by name, and such a place is
refused as a root or a static directory.

**In processes.** `MURU_PLACE_NAME`, the name in upper case, is set to
each place's absolute path for the host, its workers, commands and
services. Muru alone sets the variables: under `muructl run` and
`muructl serve`, which keep their environment, every inherited
`MURU_PLACE_*` is removed first. An `env` value may be `{ place =
"NAME" }` or `{ place = "NAME:SUBDIR" }`, wherever an `env` table is
allowed, for a library that reads a variable of its own. There is no
Python accessor: it could only read the variables.

**Making the directory.** `create` is `no` (the default: a missing
directory is refused at start), `dir` (the directory alone) or
`parents`. `mode` is set with a `chmod` on each directory Muru makes;
an existing directory is left as it is. On a binding each key replaces
the declaration's. Under a root daemon whose applications run as their
own users the directory is made by a process running as the
application's user, never by root on the user's behalf, so a link in a
directory the user controls cannot lead root to make a directory
elsewhere.

### Consequences

- Good: a project's settings name no machine's paths, and `deployment
  export` writes place references and the application's bindings.

- Good: one name reaches `sendfile_roots`, static entries, `env` values
  and the application's environment.

- Good: a place that must be bound fails the start with what to write.

- Bad: a project that named an absolute root or static directory must
  declare a place and bind it, in two files rather than one.

- Bad: a relative directory whose first component is a lower-case
  identifier followed by a colon is now read as a place reference and
  must be written `./x:y`.

- Bad: under a root daemon, making a place's directory runs `mkdir` and
  `chmod` as the application's user, so both must be on the node.

## More information

Issue 1030, following 1027 (a relative directory that leaves the
source). Sections 4.9, 8.7 and 13.8, appendices C and D. A value built
from a place and other text is issue 1031. Left out: a Python accessor
for the places, which waits for a need.

ADR 0099 declares values by name in the same way, set beside each
table that binds places, and makes what resolves named places a core
that both use (`muru_config::named`). Nothing of this record's
decision changes.

The column of the binding table that says where a relative binding is
taken from, and that the serve table takes an absolute path, are
superseded by
[ADR 0107](0107-a-place-binding-is-checked-by-where-it-is-written.md):
a relative binding is the project's on every option and in every file
of a project, with no `..`, and an absolute path is taken only where
one machine says it, in an option, a variable or `muru.local.toml`. The
rest of this record stands.
