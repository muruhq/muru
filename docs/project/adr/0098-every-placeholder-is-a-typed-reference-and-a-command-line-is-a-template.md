---
status: accepted
date: 2026-11-30
---

# ADR 0098: Every placeholder is a typed reference, and a command line is a template

## Context and problem statement

Muru filled `{name}` placeholders in five kinds of configuration, each
by code and rules of its own: a command's inputs in its `run` and `env`
(ADR 0041), a service's `{index}` and `{run_dir}` in its `command`,
`env` and probe addresses (ADR 0091), a managed HTTP server's `{bind}`,
`{socket}` and `{port}` in its `command` (section 9.9), an exec secret
store's `{key}` (section 10.8), and beside them the typed references of
an `env` template, `${place:NAME}` and `${env:NAME}` (ADR 0097). A
command's and a service's `env` were the two tables where a plain
string was not literal, a brace had to be doubled in some settings and
not in others, and a command line could not name a place or a variable
at all. How is a value that only one kind of configuration knows
written, and what is a command line? Sections 8.7, 9.9, 9.12, 9.17 and
10.8; issue 1039.

## Decision drivers

- One way to write a value that Muru puts in, so that what is learned
  in one table holds in the next.

- A plain string in an `env` table means the same in every `env`
  table.

- A command line names a place and a variable as a variable's template
  does, without a shell.

- No secret is put where another user of the machine can read it.

- One reader and one resolver in the code, so that a rule is changed in
  one place.

## Considered options

- Keep the brace forms, and add `${place:...}` and `${env:...}` to
  command lines beside them.

- Typed references everywhere, `${KIND:NAME}`, with the brace forms
  still read for a time and warned about.

- Typed references everywhere, and the brace forms not read.

## Decision outcome

Chosen option: typed references everywhere, with the brace forms not
read, because two forms side by side are what this removes, and Muru is
in alpha with no installation to carry across.

**The prefixes.** Each kind of configuration has a prefix for what only
it knows, beside `place` and `env`:

| Prefix | Names | Where |
|---|---|---|
| `${input:NAME}` | an input of a declared command | the command's `run` and `env` |
| `${service:index}`, `${service:run_dir}` | an instance's index and its own directory | a service's `command`, `env`, `readiness` and `liveness` |
| `${server:bind}`, `${server:socket}`, `${server:port}`, `${server:index}` | an instance's address in the server's form, its socket, its port and its index | a managed HTTP server release's `command` |
| `${store:key}` | the key asked for | an exec secret store's `command` |

A prefix used where it does not belong is refused, saying where it
belongs. A name a prefix does not have is refused with those it has. A
project's own variables are to take a prefix of their own in the same
way (issue 1042).

**A command line is a template.** Every argument of a command's `run`,
of a service's `command` and of a managed server's `command`, the
program included, is a template, implicitly, since a list of strings
has no table form. So is each address and each argument a service's
`readiness` and `liveness` probe with. The rules are those of an `env`
template (ADR 0097): `${place:NAME}`, `${env:NAME}`, the prefix of its own, `$$` for a `$`, and any other `$`
refused when the configuration is read. `${env:NAME}` is a variable of
the environment the process starts with, its own `env` table included.
One that is not set is refused when the process is prepared, as in a
variable's template. What Muru sets for the one process (`PORT`,
`MURU_HTTP_BIND`, `MURU_SERVER_INDEX`, `MURU_SERVICE_INDEX`,
`MURU_SERVICE_RUN_DIR`, `MURU_COMMAND`, `MURU_COMMAND_INPUTS`) is not
among them: the prefixes are how those values are named.

**A place by its name alone.** `${place:NAME}` takes a place's name
and nothing else, in a variable's template and in a command line
alike. A directory in the place is text after the reference,
`${place:data}/exports/${input:day}.csv`, which reads as the path it
makes. The `${place:NAME:SUBDIR}` form of ADR 0097 goes: with anything
after the name the reference names no place and is refused as any
other name that is not one is. The places Muru provides are named the
same way. Outside a template nothing changes: `NAME:SUBDIR` is still
how `sendfile_roots`, a static entry's `dir`, a place's default and
binding and the `env` value `{ place = "NAME:SUBDIR" }` name a
directory in a place.

**Braces mean nothing.** `{name}`, `{{` and `}}` are text wherever they
are written. There is no check for a brace form left behind: a command
written the old way passes its braces to the program.

**No secret on a command line.** A secret input in `run` is refused as
before, and so is `${env:NAME}` in an argument where NAME is a secret,
of the process's own table or of one under it. A process that needs a
secret takes it from its environment.

**In `env`.** A plain string is literal in every `env` table. A
command's table has one more value form, `{ input = "NAME" }`, the
input's value as the whole value, which is the only way a secret input
reaches a variable; `${input:NAME}` in a command's template and
`${service:index}` and `${service:run_dir}` in a service's are resolved
in the pass that resolves places and variables. A template that refers
to a variable whose value is a secret is refused whichever table makes
it one, the table's own or one under it.

**The exec store** takes `${store:key}` and `$$` and nothing else: the
daemon runs its command with no release, so there is no place and no
environment of one to refer to.

**Shown as written.** Listings, records and exports hold a command line
as written. What a process was started with is its resolved line.

**A managed server's flags.** A command that names none of
`${server:bind}`, `${server:socket}` and `${server:port}` has the
profile's flags appended, as one that named none of the brace forms
had. `${server:index}` is no address and does not count.

**One code path.** `muru_config::templates` reads every template
(`Template::read`, with a `Scope` saying what it takes) and resolves
both a table's variables (`Resolver`) and a command line (`arguments`)
from one set of references (`References`). `fill_placeholders` in
muru-config and the expander in the controller's `commands` are
removed.

### Consequences

- Good: one syntax, one set of rules and one implementation for every
  value Muru puts into configuration.

- Good: a command line can name a place and a variable, which before
  needed a shell or a wrapper script.

- Good: a brace needs no doubling anywhere, so JSON and format strings
  in arguments are written as they are.

- Bad: a `$` in an argument is written `$$`, which every `sh -c`
  command with a shell variable in it has to do.

- Bad: every project, node file and daemon file that used a brace form
  has to be edited, and one that is not fails as its program sees the
  braces, not with a message from Muru.

- Bad: a secret that an earlier table gives can no longer be copied
  into a service's or a command's variable by a template, which the
  resolver let through before.

## More information

Issue 1039, following ADR 0097 and issues 1031 and 1034. It supersedes
the placeholder sentences of ADR 0041 and ADR 0091, widens the scope
of ADR 0097 and removes its `${place:NAME:SUBDIR}`; its other rules
for a template stand. Sections 8.7, 8.7.1 and
8.7.2, 9.9, 9.12, 9.17 and 10.8. Error page templates, which the edge
renders for each request, are issue 1043.

The issue also names the tracing file's `path`, with `${process:pid}`
for `{pid}`. That path is a setting of wrapture's own configuration
file, which wrapture reads and fills itself with its own placeholders;
Muru's `tracing` setting names the file and reads none of it. Nothing
of Muru's fills it, so it is left as it is, and whether Muru should
take it over is issue 1049.

ADR 0099 adds the prefix for a project's own values, `${var:NAME}`,
taken wherever this record's templates are read but in an exec secret
store's command.
