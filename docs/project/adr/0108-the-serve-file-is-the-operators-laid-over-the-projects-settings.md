---
status: accepted
date: 2026-12-04
---

# ADR 0108: The serve file is the operator's, laid over the project's settings

## Context and problem statement

`muructl serve --config FILE`, or `MURU_SERVE_CONFIG`, named a project
settings file read in place of the one beside the code (ADR 0051). The
file a Kubernetes ConfigMap mounts therefore had to restate the whole
project: its entrypoint, mounts, worker groups, static entries, places
and commands. An application that added a mount or a place to its own
file was served without it until the mounted file was changed as well,
and a mounted file could change which application an image ran. The
person who writes that file operates one deployment and wants to change
a handful of settings of it. What does the file hold, and how does it
combine with the project's settings? Sections 13.8 and 13.9; issue
1158.

## Decision drivers

- The application's settings are stated once, in its own file, and
  hold wherever the image runs.

- An operator changes one setting, or one item of a list, without
  restating the rest.

- `muructl run` already has this shape: `muru.local.toml` is one
  machine's file, read over the project's settings.

- A mounted file must not be able to change what the image is: its
  entrypoint's mounts, its groups, its commands.

- A path an operator writes may be a volume's, anywhere on the
  machine.

## Considered options

- The serve file is an overlay: it holds serve's settings and one
  deployment's bindings, and is read over the project's.

- Keep the file as a whole project settings file and add a second,
  overlay file beside it.

- Keep the file as it was and have operators use only variables and
  options for single settings.

## Decision outcome

Chosen option: "The serve file is an overlay", because it makes the
mounted file small and keeps the application's settings in one place.
Two files leave the replacing one with the problem it had, and nothing
known needs it: an image that wants different project settings is
built with them. Variables and options alone cannot say a full static
entry or a table of places and vars in a form a person reviews, and
they are what a ConfigMap of settings is mounted to avoid.

The layers of `muructl serve`, lowest first, are the defaults, the
project's file with its serve table, the serve file, the
`MURU_SERVE_*` variables and the options. The serve file has no default
location and is read only when `--config` or `MURU_SERVE_CONFIG` names
it. It holds:

| Part | Holds |
| --- | --- |
| `[serve]` | Any key of the serve table, with `entrypoint`, `interface`, `factory`, `preload`, `hooks` and `name`, since a variable already sets each |
| `[places]`, `[vars]` | Bindings and values by name, over the serve table's |
| `[[static]]` | Full static entries, laid by path prefix |
| Top level | `tracing`, `lazy_imports`, `import_report` and `[[instrumentation]]`, as in `muru.local.toml` |

Everything else is refused with a message that says where it belongs.
`[env]` is among what is refused: an operator sets a variable on the
container, and names it in `pass_env` when `clean_env` is on, so the
file adds no second way to set one.

A setting with one value is replaced by a higher layer. A list is
combined by what it holds:

| Setting | How a higher layer combines with a lower one |
| --- | --- |
| `timeout`, `memory` | By name, at every layer |
| Static entries | By path prefix, at every layer, an entry replaced whole |
| `pass_env`, `access_log_exclude` | The serve file adds to the project's list; a variable or an option gives the whole list |
| `trusted_proxy`, `services` | Replaced |
| `[places]`, `[vars]` | By name |

The lists of names add between the two files because the operator
extends what the application's author already said, and a variable or
an option replaces them because a single value cannot take an item
away. The proxies and the services are each a statement of the whole
set.

Three further changes follow from the file being one machine's own.

- **Static entries are full entries in a file.** The serve table takes
  `[[tool.muru.serve.static]]` with every key of `[[tool.muru.static]]`
  in place of its `static = ['PREFIX=DIR']` list, and the serve file
  and `muru.local.toml` take `[[static]]`. `--static` and
  `MURU_SERVE_STATIC` keep the short form.

- **An absolute directory is allowed where one machine says it.** A
  static entry's `dir` may be absolute in the serve file, in
  `muru.local.toml`, and on `--static` and `MURU_SERVE_STATIC` of
  `muructl run` and `muructl serve`, as ADR 0107 has it for a place
  binding. A place binding in the serve file is checked as one
  machine's too. A relative path in the file is the project's, never
  the file's directory's.

- **The interpreter is no key of the serve table.** `--python` and
  `MURU_SERVE_PYTHON` name it, as `--python` does for `muructl run`. A
  `python` key in the serve table or the serve file is refused, as
  `run_dir` and `runtime_dir` are (issue 1169): where a command runs
  and with which interpreter is said of one invocation, and `python` in
  the project's own table stays the version the application needs.

A command run for the project reads the serve file only when it takes
serve's way (section 13.8), from the same option or variable. Under the
run's way `--config` is refused and the variable is passed over, as the
other `MURU_SERVE_` variables are.

### Consequences

- Good: a mounted file holds only what the deployment changes, and a
  change to the application's own settings takes effect without it
  being touched.

- Good: `muructl run` and `muructl serve` have the same shape, a
  project's file and one machine's file over it.

- Good: a mounted file cannot change the mounts, groups or commands of
  the image it is mounted into.

- Bad: a file written for the earlier meaning is refused, since it
  holds the project's tables. No release has been made with users to
  move.

- Bad: an image cannot be given a different whole project file at run
  time. It is rebuilt, or the project is mounted where `--chdir`
  names.

- Bad: how a list combines differs by setting, which a person has to
  look up. `--print-config` names each layer that gave part of a list.

## More information

Specification sections 4.9, 9.12, 13.8 and 13.9. Supersedes the part
of [ADR 0051](0051-configuration-flags-variables-and-files-say-whose-they-are.md)
that made the file `--config` names on `muructl serve` a project
settings file read in place of the one beside the code; what that
record says of the daemon's `--config`, of `--print-config` and of the
variables' names stands. Builds on
[ADR 0107](0107-a-place-binding-is-checked-by-where-it-is-written.md)
for which paths may be absolute. Issue #1158.
