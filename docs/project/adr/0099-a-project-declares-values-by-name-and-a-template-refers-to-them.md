---
status: accepted
date: 2026-11-30
---

# ADR 0099: A project declares values by name, and a template refers to them

## Context and problem statement

A value used in several texts of a project's configuration, a queue's
name in a service's command and in a command's arguments, a log level,
a directory built from a place, was written again in each of them. The
one way to write it once was to make it an environment variable and
refer to it as `${env:NAME}` (ADRs 0097 and 0098), which gives it to
the application and to every process it starts, whether they want it
or not, and leaves no table that says which values a project has and
which of them each environment must supply. How does a project name a
value once, and how does each way Muru runs change it? Sections 8.7.1,
8.7.2 and 13.8; issue 1042.

## Decision drivers

- A value is written once and every template that needs it refers to
  it by name.

- Naming a value gives it to no process: it reaches one only where an
  `env` entry or an argument says so.

- Each environment changes a value where it already says where the
  project's places are, with the same precedence and the same refusal
  of a name that is misspelled.

- A value an environment must supply is refused at start when it is
  not, with a message that says how to supply it.

- One implementation: the reader and resolver of templates, and the
  code that lays one way of running's tables over a project's
  declarations, are those that are there.

## Considered options

- Environment variables and `${env:NAME}`, as before.

- TOML's own means, or a preprocessor over the file.

- Named values: declared in the project, set by each way of running,
  referred to as `${var:NAME}` wherever a template is read.

## Decision outcome

Chosen option: "Named values", because it is the only one that names a
value once without giving it to every process, and it is one more
prefix of the references configuration already has (ADR 0098) with the
tables of overrides that named places already have (ADR 0096). TOML
has no reference from one value to another, and a preprocessor would
read every setting as a template, which ADR 0097 decided against.

**Declaring.** `[tool.muru.vars]` (a `muru.toml`'s `[vars]`) holds one
entry for each value, which this record calls a var. A string is its
value. `{}` declares a var with no value, which every way of running
must set, and `{ default = "..." }` is the table form of a value, as a
place's declaration has. A name is a lower-case identifier
(`[a-z][a-z0-9_]*`), as a place's is; none is reserved, since a var is
named nowhere but in `${var:NAME}`.

**A var's value is a template.** The table has no other use, so there
is no `{ template = ... }` form to ask for it. It takes
`${place:NAME}`, `${var:NAME}` and `$$`, and any other `$` is refused.
It does not take `${env:NAME}`, `${input:NAME}` or a prefix of one
process (`${service:...}`, `${server:...}`), so a var has one value
for the release, whichever of its processes asks. Vars resolve by
reference, in whatever order they are written, and a cycle is refused,
naming the chain. A var's reference to itself is a cycle of one: there
is no value below it to add to, as an `env` template has.

**Using.** `${var:NAME}` is taken wherever a template is read: a
`template` value of every `env` table (a project's, an application's,
a release's, a service's, a command's) and every command line of ADR
0098 (a command's `run`, a service's `command`, `readiness` and
`liveness`, a managed HTTP server's `command`). An exec secret store's
command takes none, since it runs with no release. A name that nothing
declares or sets is refused when the configuration is read, with the
closest name there is. A setting that is not a template (`processes =
4`, a path) takes no var: it is a typed value.

**Not a variable, and no secret.** A var is not in any process's
environment. It reaches one only as part of an `env` entry's template
or of an argument. It is plain text: listings, `--print-config` and a
dry run show its value, so a secret is never put in one.

**Per environment.** An override gives a var's value in one way of
running and replaces the declared one. It is written in a table of
strings beside the table that binds places, each over the one before,
and is a template with a declared value's rules:

| Where | Set by, each over the one before |
| --- | --- |
| `muructl run` | `[tool.muru.run.vars]`, `[vars]` in `muru.local.toml`, `--var NAME=VALUE` |
| `muructl serve` | `[serve.vars]` in the project's file or the settings file, `MURU_SERVE_VAR_NAME`, `--var NAME=VALUE` |
| The daemon | `[vars]` in the daemon's configuration file, machine-wide, then `[app.NAME.vars]` in a file `muructl apply` reads, for every release of the application |
| A project's command run by muructl on its own | the run's tables, with `MURU_SERVE_VAR_NAME` over them |

An override is the application's, shared by its releases as a place's
binding is, and the declared value is each release's own. An operator
may set a var the project does not declare, for a template the
operator adds. An override of a var that nothing declares and no
template uses is refused, with the closest declared name. The daemon's
machine-wide `[vars]` are exempt, since one application's var is not
another's, and under the daemon an application's override is refused
only when no release of the application declares or uses it. A
machine-wide var refers to other machine-wide vars and to the daemon's
machine-wide places alone, so that it has a value with no release to
ask.

**When.** Vars are resolved with the release's places each time a
process is prepared, since a var may be built from a place, and an
override changed by an apply or a reload is the value of the processes
started after it.

**One code path.** `Template::read` reads a var's value in a scope of
its own, `Scope::VAR`, and `${var:NAME}` is one more `Part`. What
resolves named places is made a core over any kind of name
(`muru_config::named`): the declarations, the overrides of one way of
running, the machine-wide ones, what the settings use, resolution by
reference with a cycle refused, and the refusals of a name that is not
declared, has no value or is set and unused. Places and vars are two
kinds of it, differing in what a value is, a directory or a text.

### Consequences

- Good: a value is written once, and a change of it in one environment
  is one line beside that environment's places.

- Good: nothing is added to a process's environment to make a value
  reachable from configuration.

- Good: a value an environment must supply stops the start with what
  to write.

- Bad: one more table and one more prefix to learn, beside `env` and
  `places`.

- Bad: an override is a template, so a `$` in a value given on a
  command line or in `MURU_SERVE_VAR_NAME` is written `$$`.

## More information

Issue 1042, following ADRs 0096 (named places), 0097 (env templates)
and 0098 (typed references). Sections 8.7.1, 8.7.2 and 13.8,
appendices C and D. The daemon's machine-wide vars are what an error
page's template could be given as an operator's values, which is with
issue 1043. Left out: a value form `{ var = "NAME" }` for an `env`
entry, which `{ template = "${var:NAME}" }` already says.
