---
status: accepted
date: 2026-12-04
---

# ADR 0107: A place binding is checked by where it is written

## Context and problem statement

A project declares named places and each way of running binds them
(ADR 0096). What a binding could hold depended on where it was written,
and the answers followed no one rule. `muructl run --place NAME=DIR`
took a relative `DIR` from the directory the command ran in while
`muructl serve --place` took it from the project. A relative binding
was described as a directory of the project, yet `../out` was taken on
both options, in `MURU_SERVE_PLACE_NAME`, in `muru.local.toml` and in
the serve table. And `[tool.muru.serve.places]`, committed with the
project, took an absolute path where `[tool.muru.run.places]`, in the
same file, refused one. In the code each source of bindings was read as
one of two kinds, a table committed with the project or anything at
all, and only the run table was the first. What may a binding hold, and
what is a relative one relative to? Sections 4.9 and 13.8; issue 1159,
found in the sweep of relative paths that issue 1156 started.

## Decision drivers

- One rule for a relative path about a project: it is the project's,
  on an option, in a variable and in a file, as every other path option
  of `muructl run` and `muructl serve` has it.

- A table committed with the project is read on every machine, so it
  names no machine's path.

- One machine's statement about a project can name a directory
  anywhere on that machine.

- The daemon's own files are no project's, and their directory is
  where the operator keeps what they refer to.

## Considered options

- Three checks, by where the binding is written, with the project as
  the base of everything said about a project.

- Only make `--place` agree: `muructl run --place` takes a relative
  directory from the project, and nothing else changes.

- Leave it and document what each source does.

## Decision outcome

Chosen option: "Three checks", because it gives a person one rule to
learn and it is the rule the other path options already follow. Making
only `--place` agree fixes the one outright inconsistency and leaves
the rest as uneven as it was, and documenting it keeps an option with
two meanings.

A binding is checked in one of three ways:

| Check | Relative path | `..` | Absolute path | For |
| --- | --- | --- | --- | --- |
| In the project | from the project | refused | refused | a table committed with the project, read on every machine |
| In the project, or absolute | from the project | refused | accepted | one machine's statement about a project: an option, a variable, `muru.local.toml` |
| Any | from the file's directory | accepted | accepted | the daemon's own files, whose directory is not a project |

Where each applies:

| Where the binding is written | Base | Check |
| --- | --- | --- |
| `[tool.muru.places]` default | the source | in the project |
| `[tool.muru.run.places]` | the project | in the project |
| `[tool.muru.serve.places]`, and `[serve.places]` in a file `--config` names | the project | in the project |
| `[places]` in `muru.local.toml` | the project | in the project, or absolute |
| `muructl run --place` | the project | in the project, or absolute |
| `muructl serve --place` | the project | in the project, or absolute |
| `MURU_SERVE_PLACE_NAME` | the project | in the project, or absolute |
| The daemon's `[places]` | the file's directory | any |
| `[app.NAME.places]` in a file `muructl apply` reads | the file's directory | any |

Under every check `NAME:SUBDIR` is a place reference, kept as written
and never joined to a directory; what follows the colon has no `..` and
is not absolute; and a relative directory with a colon in its first
part is written `./x:y`. `..` is refused by component, so `sub/../out`
is refused although it stays in the project. A refusal says what to
write instead: an absolute path for an option, a variable or
`muru.local.toml`; `MURU_SERVE_PLACE_NAME` or `--place` for the serve
table; `muru.local.toml` or `--place` for the run table.

Refusing `..` on a binding is for uniformity and not for safety: a
binding does not travel with a release, and an absolute path reaches
the same directory. The serve table loses nothing a container needs,
since the variable and the option are set where the image's layout is
written, in the Dockerfile and the manifest.

`[serve.places]` in a file `--config` names could be read as one
machine's statement, since that file is often the operator's. It is
checked as the serve table is until what that file is for is settled
(issue 1158).

### Consequences

- Good: a relative binding means one directory on every option and in
  every file of a project, and `--place` means the same on `muructl
  run` and `muructl serve`.

- Good: a table committed with the project names no machine's path,
  the serve table as the run table.

- Bad: `--place reports=../shared`, for data in a neighbouring
  directory, becomes an absolute path.

- Bad: a serve table that bound a volume by its absolute path binds it
  with `MURU_SERVE_PLACE_NAME` or `--place` instead.

- Bad: `muructl run --place NAME=DIR` with a relative `DIR`, run from
  another directory than the project's, names a different directory
  than it did.

## More information

Issue 1159. Sections 4.9 and 13.8, appendix C. The check is
`muru_config::places::Paths`. This record supersedes two parts of
[ADR 0096](0096-a-project-declares-places-by-name-and-each-way-of-running-binds-them.md):
the column of its binding table that says where a relative binding is
taken from, and that the serve table takes an absolute path. The rest
of that record stands. The rule for every other relative path on a
muructl command line is in section 13 (issue 1160).
