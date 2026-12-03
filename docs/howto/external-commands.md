# Adding a command to muructl

A tool built on Muru can be one of muructl's commands. `muructl NAME`,
for a `NAME` muructl does not have itself, runs an executable called
`muructl-NAME`, so a tool that deploys a project to a hosting service,
or wraps a team's own conventions, is used as `muructl hosting deploy`
beside `muructl run` and `muructl deploy`. The tool can be written in
any language: it is found by its name alone.

## How a command is found

`muructl NAME` looks for an executable file named `muructl-NAME`:

1. in the directory of the `muructl` that was run, so a tool installed
   into the same environment as `muructl` is found whatever `PATH` holds.
   When that `muructl` is a symbolic link, the directory of the file it
   links to is looked in next;

2. then in each directory of `PATH`, in order.

The first one found runs. A command of muructl's own is never looked
for: `muructl deploy` is muructl's whatever `muructl-deploy` exists.

A name is made of letters, digits, `-` and `_`, and starts with a letter
or a digit. `local` cannot be an external command's name.

## What the command is given

Everything after `NAME` is passed to the command as it was typed, so
`muructl hosting deploy --help` runs `muructl-hosting deploy --help`.
`muructl help NAME` runs `muructl-NAME --help`.

The command takes muructl's place as the process: its standard input,
output and error are the terminal's or the pipe's, a signal reaches it
directly, and its exit status is the status of `muructl NAME`. muructl
prints nothing of its own.

Its environment is the one `muructl` was run with, and these variables:

| Variable | Set to |
| --- | --- |
| `MURUCTL` | The path of the `muructl` executable that ran the command |
| `MURUCTL_VERSION` | That muructl's version, as `muructl --version` prints it, such as `1.0.0` |
| `MURU_PROJECT` | The directory the command was run in, when it is a project: it has a `muru.toml`, or a `pyproject.toml` with a `[tool.muru]` table |
| `MURU_PROJECT_FILE` | The project's settings file, the `muru.toml` or the `pyproject.toml`, when the directory is a project |

`MURU_PROJECT` and `MURU_PROJECT_FILE` are not set when the directory is
not a project. The project's settings are not checked first, so a
command is run for a project whose settings have a mistake.

A command that needs to run muructl runs the one `MURUCTL` names, so it
uses the muructl it was run by and not another on `PATH`:

```sh
#!/bin/sh
# muructl-hosting: check the project loads before uploading it.
"$MURUCTL" check --json > check.json || exit 1
```

## Listing the commands

`muructl help` lists the external commands it finds below its own, each
with the executable that would run:

```
External commands:
  hosting  /home/shop/.venv/bin/muructl-hosting
```

A name that is neither muructl's nor an external command's is an error,
which suggests the near names of both.

## Where a command keeps its settings

A project's settings files are Muru's own, and a key Muru does not know
is refused, a table named for another tool included. A command keeps
the settings a project gives it beside Muru's, in a place named for the
command:

| The project's settings are in | The command's settings are in |
| --- | --- |
| `[tool.muru]` in `pyproject.toml` | A `[tool.muru-NAME]` table in the same `pyproject.toml` |
| `muru.toml` | A file `muru.NAME.toml` beside it |

`MURU_PROJECT_FILE` says which of the two the project uses. Muru reads
neither the table nor the file, and neither is part of a release.

```toml
# pyproject.toml
[tool.muru]
entrypoint = "shop.wsgi:application"

[tool.muru-hosting]
site = "shop"
```

## A name muructl has too

When a version of muructl has a command of its own with the name of an
external command, muructl's own runs, and the external command no
longer runs as `muructl NAME`. The changelog names each command
muructl gains. An external command stays reachable as `muructl-NAME`.
