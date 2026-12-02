---
status: accepted
date: 2026-11-30
---

# ADR 0097: An env value is a template only when it says so

## Context and problem statement

A value in an `env` table was text as written, a secret reference
(section 10.8) or the path of a place (ADR 0096). Nothing let a value be
built from other values: a directory inside a place with more after it,
a search path with a place in front of what was there, a URL from a
host name another variable holds. How is such a value written, what may
it refer to, and what happens when what it refers to is missing?
Section 8.7; issue 1031.

## Decision drivers

- A value written as text today means the same tomorrow. Values with a
  `$` in them are common: generated keys, passwords, regular
  expressions.

- A mistake in a reference is found when the release is deployed or
  started, never passed through to the application as text.

- A value never ends up with a part silently missing: an empty entry in
  `PATH` or `PYTHONPATH` means the current directory.

- A secret's value is never copied into another variable by a setting
  that cannot know how it must be encoded there.

## Considered options

- Expand `${...}` in every `env` string, as a shell does.

- A table form, `{ template = "..." }`, whose references say what kind
  of thing they name: `${place:NAME}`, `${env:NAME}`.

- Forms for one purpose each: `{ join = [...] }` for a search path,
  `{ prepend = "..." }` for adding to a variable that may be unset.

## Decision outcome

Chosen option: the table form with typed references, because a plain
string stays literal and each reference says where its value comes
from.

**Form.** `NAME = { template = "TEXT" }`, a table form of an `env`
value beside `secret` and `place`, allowed wherever an `env` table is:
`[tool.muru.env]`, `[app.NAME.env]`, a release's and a service's, with
their precedence. In the text:

- `${place:NAME}` and `${place:NAME:SUBDIR}` are the absolute path of a
  place wherever it is bound, one the project declares or one Muru
  provides, as an `env` value's `place` names it.

- `${env:NAME}` is another variable of the environment the process
  starts with: an entry of the `env` tables, a variable Muru sets, or
  one the process inherits (under the daemon the base and `pass_env`,
  under `muructl run` and `muructl serve` what muructl was started
  with).

- `$$` is a `$`.

Any other `$` is refused, with where it is. Text outside a table is
never read as a template, and neither is `--env NAME=VALUE` or a line
of a `.env` file.

**Order.** Templates are resolved by reference, not in the order
written. A template may refer to a variable that is itself a template.
A cycle is refused, naming the variables in it.

**A reference to its own variable.** `${env:NAME}` in the template of
NAME is the value NAME would have without this entry: the entry of the
`env` table below it in the precedence, else what the process inherits.
`PATH = { template = "${place:tools}/bin:${env:PATH}" }` so puts a
directory in front of the `PATH` there was. Muru's own additions, the
interpreter's directory first on `PATH` and the runtime library first
on `PYTHONPATH`, are made to the result, as they are to a value written
as text.

**An unset reference is refused** when the environment is built,
naming the variable and the template. A variable set to nothing is
set.

**No secrets.** There is no `${secret:...}`, and `${env:NAME}` where
NAME is a secret is refused, whether the secret is delivered as the
variable or as a file. A secret inside a larger value, such as a
password in a database URL, needs an encoding a template cannot know (a
password with `@`, `:` or `/` in it breaks a URL unless it is
percent-encoded), and keeping the whole URL as one secret covers the
need.

**When.** The form of every template, the places it names, a reference
to a secret and a cycle are checked when a release is created and when
a file is applied. Values are resolved wherever an environment is
built: at each start of a release's host, managed server instances,
commands and services under the daemon, and at each start of `muructl
run` and `muructl serve`. `muructl deploy --dry-run` shows each
template with the value it has at that moment.

### Consequences

- Good: no value written today changes meaning, and a value with a `$`
  needs no escaping unless it is a template.

- Good: a typo in a reference stops the deploy, and a missing variable
  stops the start with its name.

- Good: a place reaches a variable with text around it, which the
  `place` form alone could not do.

- Bad: a template is longer to write than `"$HOME/x"`.

- Bad: a variable that is usually unset, as `PYTHONPATH` is, cannot be
  added to with a template, since the reference to it is refused.

- Bad: a secret cannot be part of a larger value.

## More information

Issue 1031, following ADR 0096 and issue 1030. Section 8.7, appendices
C and D. Left out, each to be taken up if a need shows: a `join` form
for search paths, dropped as hard to read; a `prepend` form, which
would add the existing value and its separator only when there is one;
and secrets in a template through an encoding filter.

[ADR 0098](0098-every-placeholder-is-a-typed-reference-and-a-command-line-is-a-template.md)
widens where a template is: every argument of a command line is one,
and a command's and a service's templates take a prefix of their own.
It also removes `${place:NAME:SUBDIR}`: a reference takes a place's
name alone, and a directory in it is text after the reference. The
other rules here stand, and a string in an `env` table is still never
a template.
