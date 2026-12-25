# Settings for muructl run

`muructl run` takes what the application is from the project's
`[tool.muru]` table and how it serves from the flags. The flags a developer
types every time, the port, `--https`, `--host`, the reload patterns, the
access log, can live in the project too, in a table of their own, and a
developer can keep a copy of that table beside the project for one
machine alone. [Developing locally with Muru](local-development.md)
places `muructl run` beside the daemon and detours, with the files each
reads.

## The run table

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
processes = 2

[tool.muru.run]
port = 9000                     # or "auto"
https = true
https_only = false
https_port = 9443
tls_cert = "certs/dev.pem"      # relative to the project, as the flags are
tls_key = "certs/dev-key.pem"
hosts = ["shop.localhost"]
reload = true                   # the default in development mode
reload_dirs = ["shop", "templates"]
reload_include = ["**/*.html"]
reload_exclude = ["**/*.py"]
access_log = ["errors", "slow"] # the request filters whose requests are written
access_log_file = "errors.jsonl" # JSON lines in place of the terminal
access_log_exclude = ["path:/static"]
dashboard = "127.0.0.1:8082"    # or "off"
compression = false
request_cpu = false             # do not measure the CPU time of requests
toolbar = true                  # the debug toolbar on HTML pages
tracing = true                  # tracing with wrapture, for runs alone
import_report = true            # the import report of each load, for runs alone
timestamps = true               # the full UTC time in front of every line
env_file = ".env"               # variables the run starts with
clean_env = true                # start the application from a clean environment
pass_env = ["DATABASE_URL"]     # what a clean environment lets through
data_dir = "/srv/shop-dev"      # the data directory, kept between runs
```

In a `muru.toml` the same keys go in a `[run]` table at the top level.
Each key is a flag of `muructl run`, named in snake case and taking the
same values; `compression = false` stands for `--no-compression`,
`request_cpu = false` stands for `--no-request-cpu`,
`--no-toolbar` turns a table's `toolbar = true` off for one run,
`--no-tracing` turns a table's `tracing` off for one run,
`--no-import-report` turns a table's `import_report = true` off for one run,
`--no-timestamps` turns a table's `timestamps = true` off for one run,
and `--no-clean-env` turns a table's `clean_env = true` off for one run.
`pass_env` is `--pass-env NAME`, repeated for each name. With
the table above, `muructl run` on its own is the whole command in place
of:

```
muructl run shop.wsgi:application --https --host shop.localhost --port 9000 --reload-include '**/*.html' --access-log errors,slow
```

A key belongs in the table when it describes how this checkout serves
rather than what the application is. `processes`, `threads`, the
timeouts, the memory policy and the static directories describe the
application and stay in `[tool.muru]`. `--bind`, `--public` and
[`--tunnel`](tunnel.md) stay
on the command line, so that serving beyond loopback is something typed
each time; so do `--python` and `--chdir`, which describe the machine and
the invocation, `--single` and the link flags, and `--max-body-size`,
`--websocket-max-message-size` and the request timeouts of `--timeout`,
which are [caps on what the
application asks](timeouts.md#the-operators-caps) and no part of the
project.

The table applies whenever the project is found: as the argument, with
`--chdir`, or in the current directory, with an entrypoint on the command
line too. The daemon ignores it, so `muructl deploy` of the project
neither reads nor rejects it, and so does `muructl serve`, which has its
own `[serve]` table.

`muructl run --print-config` prints the settings the run would use and
exits: the application's settings, then the `[run]` table, each with
where it came from, in the shape of the project's file. A relative path
the run reads for the project, such as `data_dir` or `env_file`, is
shown as the absolute path it names. It ends with the
interpreter the run would use, and an interpreter the run could not use
is refused here as the run would refuse it.

```text
$ muructl run --print-config --threads 2
# The settings this muructl run would use, and where each came from.
# The project's settings are read from ./pyproject.toml.

entrypoint = "shop.wsgi:application"    # [tool.muru] in ./pyproject.toml
processes = 1                           # default
threads = 2                             # command line
...

[run]
port = 8123              # [tool.muru.run] in ./pyproject.toml
access_log = "errors"    # [run] in ./muru.local.toml
reload = true            # default
...

# The interpreter is Python 3.13.1 (cp313) at ./.venv/bin/python (the project's .venv).
```

`muructl project show` prints the project's own settings, as its file
has them and with nothing a flag, `muru.local.toml` or a default adds,
and `muructl project show --json` prints them as JSON, for a script or
[a command of your own](external-commands.md#reading-the-project).

While the run serves, `muructl deployment show --effective` from the project
directory lists the settings it runs with, each with where it came from,
the `[run]` table's as `run.port` and so on. `muructl serve` answers the
same way, with its own table's as `serve.listen`.

## Your own machine: muru.local.toml

A `muru.local.toml` beside the project's `pyproject.toml` or `muru.toml`
holds a `[run]` table with the same keys, for the machine it is on:

```toml
[run]
port = 9100
dashboard = "off"
```

Its `[run.limits]` table holds this machine's
[caps](timeouts.md#the-operators-caps) on what the application asks for
a request, beneath `--max-body-size`, `--websocket-max-message-size`
and `--timeout`:

```toml
[run.limits]
max_body_size = "2GB"
request_deadline = "30m"
```

The project's own run table takes no `limits`. Beside the `[run]` table
it takes only the `when` key of `[build]`,
[`[[instrumentation]]`](instrumentation.md#listing-the-modules) entries,
which come before the project's, [`tracing`](tracing.md#tracing-on-one-machine),
which takes the place of the project's, a [`[places]`](#named-places)
table, a [`[vars]`](#named-values) table,
[`[[static]]`](static-files.md#one-machines-entries) entries, each in
place of the project's static entry with the same path prefix or added
to them, [`[[client_class]]`](client-classes.md#under-muructl-run)
rules, each in place of the project's client class of the same name or
added before them, and
[`[[request_filter]]`](request-filters.md#where-filters-are-defined)
tables, each in place of the project's request filter of the same name or
added to them. Any other key is refused with a
message naming the committed file where the application's settings
belong. It is never committed: `muructl run` says once per run that it is
using the file, and if the project's `.gitignore` does not cover it, the
start-up line says so. Its `instance` key names the daemon the
checkout's other commands reach (see [running more than one
daemon](named-instances.md#reaching-an-instance-from-a-checkout)), which
is the only key `muructl deploy` reads from it.

## Opening the application in the browser

`--open` opens the application in your browser once the run first
answers, and not again when it reloads:

```console
$ muructl run --https --open
```

From another terminal, `muructl open` in the project directory opens the
application of the run serving it, and `muructl open --dashboard` its
dashboard:

```console
$ muructl open
muru: opened https://localhost:8443/
muru: 1 other address: muructl open --list
$ muructl open /admin/
$ muructl open --dashboard
$ muructl open --dashboard --request 01J9Z6T2W3
```

The URL is https when the run serves HTTPS, under its first `--host`
name, else `localhost`, on the port it is bound to. `--https` and
`--http` choose the scheme, and refuse one the run does not serve.
`--print` prints the URL and opens nothing, `--list` prints every URL
the application can be reached at, best first, with how each was
chosen, and `--json` with either prints them as JSON. `--request ID`
opens a request's page on the dashboard, as the `Muru-Request-Link`
header names it.

`muructl open APP` opens an application on a daemon instead, with the
URL worked out from the daemon's routes, virtual hosts and listeners:
the application's default route first, a virtual host's canonical name
before its other names, and HTTPS before HTTP. `--route`, `--host` and
`--listener` choose among them. A virtual host's name may be another
machine's, as `shop.example.com` usually is the production server's, so
a name ending in `.localhost` comes first, a name that resolves to an
address the listener is bound on, or to loopback for a listener on every
address, is kept, and any other is left out; `--any-name` keeps them.
When none is left, `muructl open` says which names it left out and why,
and offers `http://127.0.0.1:PORT/`, which reaches the listener's
default host. With no APP, the application is the project's, by its
`[project]` name.

A default host with no names of its own is reached by each listener's
address, `localhost` for a loopback or wildcard listener, and a static
route whose `fallback` is the application counts as a route to it. A
host whose names are all patterns, such as `*.shop.test`, has no name a
URL can carry: give it a `canonical` name, or pass one with `--name`.
`--name NAME` builds the URL from that name, which must reach a host
that routes the application, as the daemon picks hosts, so
`muructl open shop --name alice.shop.test` opens
`http://alice.shop.test:9080/` for a host named `*.shop.test`, or
chooses one tenant among several.

The browser is the program `$BROWSER` names, then `open` on macOS, and
on Linux `wslview` under WSL, `xdg-open` or `gio open`, given the URL as
an argument. On Linux with no display, in an SSH session with no
`$BROWSER`, or with no launcher found, `muructl open` prints the URL and
says it could not open a browser; in an SSH session the address is the
remote machine's, so opening it from your own needs port forwarding.

## Variables from a .env file

`muructl run --env-file FILE`, or `env_file` in the run table or in
`muru.local.toml`, gives the run the variables of a `.env` file. A
relative path is the project's. A file is only read when one of these
names it: a `.env` beside the project is not picked up by itself.

```sh
# Lines starting with # and blank lines are skipped.
DEBUG=1
export DATABASE_URL=postgres://localhost/shop
SECRET_KEY='not a real one'     # a comment
GREETING="line one\nline two"
```

- A line is `NAME=VALUE`, with an optional `export` in front.

- An unquoted value ends at the end of the line, or at a `#` with a
  space before it.

- A single-quoted value is taken literally.

- A double-quoted value takes the escapes `\"`, `\\`, `\$`, `\n`, `\r`
  and `\t`.

- A value is never expanded, so `$HOME` stays as it is written. A quoted
  value ends on its own line.

A line that cannot be read stops the run, naming the file and the line
number. The file's values override `[tool.muru.env]`, which overrides
the environment `muructl run` was started with, or what a [clean
environment](#a-clean-environment) lets through of it. The file is read
when the run starts, so a change to it takes a restart.

`muructl run --print-config` shows the file as the layer it came from,
as the absolute path it names, and names the variables it sets, without
their values:

```text
[run]
env_file = "/home/me/shop/.env"    # [run] in ./muru.local.toml
...

# .env sets DEBUG, DATABASE_URL, SECRET_KEY. Over [tool.muru.env]: DEBUG.
```

`muructl check --env-file FILE` reads the same format, for settings the
import needs. `muructl deploy` and `muructl serve` do not read one.

## A clean environment

A run passes the environment of the shell that started it on to the
application, for convenience: a project runs with nothing to list. With
`clean_env = true` the application starts from a clean environment
instead, and `pass_env` lists the variables of the shell it is given.
This is the recommended way to set a project up:

```toml
[tool.muru.run]
clean_env = true
pass_env = ["DATABASE_URL", "SENTRY_DSN", "AWS_*"]
```

The application's host and workers, the project's commands and its
services then start with:

1. `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, every variable that
   begins `LC_`, `TZ` and `TMPDIR`, each when the shell has it;

2. the variables `pass_env` names, a name ending in `*` standing for
   every variable that begins with it;

3. what the project declares in `[tool.muru.env]`, and the run's `.env`
   file over it;

4. what [Muru sets](../reference/environment-variables.md).

A later item takes precedence over an earlier one. Nothing else of the
shell reaches them, so the project states what it takes from outside
and runs as it does under a daemon, which starts every release this
way (see [variables from outside the
project](environment.md#variables-from-outside-the-project) for the
daemon's side).

`muru.local.toml` may set `clean_env` for this machine, and its
`pass_env` is added to the project's, for what one developer's tools
need:

```toml
# muru.local.toml
[run]
pass_env = ["SSH_AUTH_SOCK", "PYDEVD_*"]
```

`--clean-env` turns the setting on for one run, `--no-clean-env` turns
a file's setting off, and `--pass-env NAME` adds a name and may be
repeated.

- A name that begins `MURU_`, and `*` alone, are refused when the run
  starts. A name the shell does not hold passes nothing.

- `pass_env` without `clean_env` changes nothing, and `--print-config`
  says the list is not applied.

- A [template](environment.md#templates) that refers to a variable of
  the shell with `${env:NAME}` is refused at start unless `pass_env`
  names the variable.

- `muructl` itself keeps the environment it was started with:
  `MURU_STATE_DIR`, uv's settings and a proxy for a download are read
  as before, and a build, the reload, HTTPS and `muructl debug attach`
  are not changed.

The run says so when it starts, and `--print-config` shows both
settings with the lists joined:

```text
clean environment: 4 variables passed by pass_env
```

```text
[run]
clean_env = true    # [tool.muru.run] in ./pyproject.toml
pass_env = ["DATABASE_URL", "SENTRY_DSN", "AWS_*", "SSH_AUTH_SOCK", "PYDEVD_*"]    # [tool.muru.run] in ./pyproject.toml, then [run] in ./muru.local.toml
```

Under a clean environment [`muructl debug
inspect`](debugging.md#inspect) shows the value of each variable that
was passed.

## The data directory

A run gives the application a [data directory](data-directory.md) for
the files it keeps from one run to the next, such as a SQLite database,
as `MURU_DATA_DIR`, with `MURU_MEDIA_DIR` and `MURU_UPLOADS_DIR` beneath
it, and a directory for built static files as `MURU_STATIC_DIR`. Both
are in your user state directory, `runs/NAME-HASH` under
`~/.local/state/muru` on Linux and `~/Library/Application Support/muru`
on macOS (or under `MURU_STATE_DIR` when it is set), where `NAME` is the
application's name and `HASH` comes from the project's path, so two
checkouts of one project keep apart. Nothing is put in the project,
which a database could otherwise be committed from by mistake. The run
prints where they are when it starts, and `muructl status` shows them
while it runs.

A relative `MURU_STATE_DIR` is taken from the directory the command runs
in, so `MURU_STATE_DIR=muru/state muructl run` in a project keeps the
run's directories in `muru/state` there, and the application and every
command the run starts see the same absolute path. The same variable in
a shell names a different place after a `cd`, as `MURU_CACHE_DIR`,
`MURU_LOG_DIR` and `MURU_RUN_DIR` do.

`--data-dir DIR`, or `data_dir` in the run table or `muru.local.toml`,
puts the data directory somewhere else, a relative one in the project;
the static directory stays in the run's own. The run reads it at start,
so a change takes a restart. A project's command run with no run up,
`muructl command run` or `muructl exec`, reads `data_dir` from the run
table and `muru.local.toml` too, and uses the same directory.

## Named places

The directories a project declares in `[tool.muru.places]` are
[named places](places.md), and a run says where each is on this
machine. `[tool.muru.run.places]` in the project's file gives every
checkout a directory in the project, `[places]` in `muru.local.toml`
replaces it for this machine, and `--place NAME=DIR` replaces both for
one run:

```toml
# pyproject.toml
[tool.muru.places]
datasets = {}

[tool.muru.run.places]
datasets = "tests/sample-datasets"
```

```toml
# muru.local.toml
[places]
datasets = "/Volumes/research/datasets"
```

```
muructl run --place datasets=/tmp/datasets
```

A relative path is taken from the project in all three, whichever
directory the command runs in, and has no `..` in it. `muru.local.toml`
and `--place` take an absolute path as well. The run table is
committed, so an absolute path there is refused. The run prints each place when it
starts and gives the application `MURU_PLACE_DATASETS`. A run with a
place that has no default and no binding does not start, and says which
place to bind.

## Named values

The values a project declares in `[tool.muru.vars]` are [named
values](environment.md#named-values), and a run may set each for this
machine. `[tool.muru.run.vars]` in the project's file sets one for
every checkout, `[vars]` in `muru.local.toml` replaces it for this
machine, and `--var NAME=VALUE` replaces both for one run:

```toml
# pyproject.toml
[tool.muru.vars]
queue = "shop-default"
broker = {}

[tool.muru.run.vars]
broker = "redis://localhost:6379/0"
```

```toml
# muru.local.toml
[vars]
broker = "redis://localhost:6380/0"
```

## Secrets

A [secret](secrets.md) the project names is the variable of the same
name in the environment `muructl run` has, the `.env` file's among it:
`DB_PASSWORD` for `DB_PASSWORD = { secret = "db_password" }`, and
`API_KEY_FILE` for one delivered as a file. `[secrets]` in
`muru.local.toml` binds a name to another variable or to a file on this
machine, and `--secret NAME=env:VARIABLE` or `--secret NAME=file:PATH`
does it for one run:

```toml
# muru.local.toml
[secrets]
db_password = { env = "SHOP_DB_PASSWORD" }
api_key = { file = "/home/me/.config/shop/api-key" }
```

The run says where each value comes from as it starts, and
`--print-config` lists the same. A secret with no value does not let
the run start.

```
muructl run --var queue=shop-experiment
```

The run prints each value when it starts. A run with a value that is
declared as `{}` and set nowhere does not start, and says which value
to set.

## What wins

Highest first: a flag, then `muru.local.toml`, then `[tool.muru.run]`,
then the defaults. Lists add across the layers, so `hosts` in the table,
`hosts` in the local file and `--host` on the command line are all
served; the reload patterns, the access log excludes and `pass_env` add
the same way.
A boolean a file turns on has a flag to turn it off for one run:
`--no-reload`, `--no-https`, `--no-https-only` and `--no-clean-env`.

## Services

`muructl run` starts the project's [services](services.md#in-development)
that start automatically beside the application. `--no-services` turns
that off for one run, `services = false` in the run table or in
`muru.local.toml` for good, and `--services worker` picks some.

## Reload

A development run reloads on change without a flag: it watches the
project and starts a new release when a source file changes, and the
start-up line says so beside the directories and patterns watched.
`--no-reload` turns it off for one run, and `reload = false` in the run
table or in `muru.local.toml` for good; `--reload` turns it back on over
a file that turned it off. Under `--public` the run does not reload
unless `--reload` is given, and the daemon never reloads.

Files that `.gitignore` names are not watched, including what the
`.gitignore` files of a repository the project sits in name. A project
kept in a directory that the repository around it ignores as a whole,
such as another repository's scratch directory, is watched by its own
`.gitignore` alone, and the start-up line says so. When no file in the
watched directories matches the patterns, the start-up line says that no
change reloads the run.

The settings files are watched whatever the patterns say:
`pyproject.toml`, `muru.toml` and `muru.local.toml`. A change to one reads the project's settings
again, and the new release starts with them: `preload_modules`,
`import_report`, `lazy_imports`, `tracing`, `preload`, the hooks, the
mounts and groups, the worker timeouts, the limits on a request and the
[`requests` rules](request-settings.md), and the rest of what a release
takes. Settings that are not usable, such as a file that does not parse,
leave the current release serving, and the terminal says why.

The run table's settings (the port, HTTPS, the dashboard, the reload
patterns, the access log, the toolbar and the rest, apart from
`tracing` and `import_report`, and with its `limits`) and `python` apply only as the run starts. A change to one of them is named on a line of its own,
once, against the file it changed in, and the run keeps the value it
started with until it is restarted:

```
muru: reloading, ./pyproject.toml changed
muru: pyproject.toml changed port; restart the run for it to take effect
muru: switched to release r2
```

A setting given on the command line wins over the files, so a change to
it in a file changes nothing and is not named.
