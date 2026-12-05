# Running commands

A command runs with a release: the release's interpreter and environment,
the secrets its workers are given, its user and its source directory, so
a migration or a management command sees exactly what the application
sees. The release need not be serving, or running at all.

An application declares the commands it needs run, such as a migration, a
backup or creating an account, by name, with the inputs each takes, and
anyone operating it runs them with `muructl command run`: a person, a
deploy script, or a coding agent through the [MCP tools](coding-agents.md).
`muructl exec` runs anything else, once.

With no application named, the same commands run for [the project in the
current directory](#the-projects-own-commands), with no daemon: in
development, in a container, or in a Kubernetes Job.

## Declaring commands

Commands are declared in the project's `[tool.muru]` table, in
`pyproject.toml` or `muru.toml`, and are part of each release created
from it:

```toml
[tool.muru.commands.migrate]
description = "Apply database migrations"
run = ["python", "manage.py", "migrate", "--noinput"]
timeout = "10m"
exclusive = true

[tool.muru.commands.add-user]
description = "Create an administrator"
run = ["python", "manage.py", "createsuperuser", "--noinput",
       "--username", "${input:username}", "--email", "${input:email}"]
env = { DJANGO_SUPERUSER_PASSWORD = { input = "password" } }
inputs.username = { required = true, pattern = "[a-z][a-z0-9_]*" }
inputs.email = { required = true, description = "Where account mail goes" }
inputs.password = { required = true, secret = true }

[tool.muru.commands.backup]
description = "Back up the uploads"
call = "shop.ops:backup"
inputs.target = { default = "s3://backups/shop" }
```

| Key | Meaning |
| --- | --- |
| `run` | The program and its arguments, run without a shell, each argument a [template](#inputs-in-the-command-line). `python` is the release's interpreter, and its directory comes first on `PATH`, so a script the environment installed is found too |
| `call` | Instead of `run`, a function as `module:function`, called with the inputs as keyword arguments |
| `description` | What the command does, shown by `muructl command list` |
| `env` | Environment variables for this command, over the release's: see [a command's variables](#a-commands-variables) |
| `inputs.NAME` | An input the command takes (see below) |
| `timeout` | How long it may run before it is stopped, such as `10m`; no limit when absent |
| `stop_timeout` | How long it has after SIGTERM, when it is stopped, before it is killed, such as `30s`; `10s` when absent (see [stopping a command](#stopping-a-command)) |
| `exclusive` | `true` to run one at a time for the application: a run asked for while one is under way is refused |
| `schedule` | When the daemon runs the command by itself: see [schedules](#schedules) |
| `before_fork` | `true` makes the command a gate the release's start runs once its host has preloaded and before its workers fork: see [gates](migrations.md#gates) |
| `before_promote` | `true` makes the command a gate run just before a rollout or blue/green promotion moves all traffic to the release |
| `every_start` | `true` runs a `before_fork` gate at every start of the release's host, not only until it has passed once |

A command's name is lowercase letters, digits and hyphens. A [declared
release](daemon.md#declaring-applications-in-files) can carry a
`commands` table of its own, which replaces the project's.

Since commands are part of a release, a new or changed command takes
effect with the next deploy, and each release runs the commands its own
code declares.

## Inputs in the command line

Every argument of `run` is a template:

| In an argument | Becomes |
| --- | --- |
| `${input:NAME}` | The value the run has for the input NAME |
| `${place:NAME}` | The absolute path of a [place](places.md) |
| `${var:NAME}` | A [named value](environment.md#named-values) of the project |
| `${env:NAME}` | The value of a variable the command starts with, one of its own `env` among them |
| `$$` | A `$` |

```toml
[tool.muru.commands.export]
run = ["python", "export.py", "--day", "${input:day}",
       "--out", "${place:data}/exports/${input:day}.csv"]
inputs.day = { required = true }
```

An input's value goes in whole, as part of the one argument: it cannot
become two arguments, and nothing in it is read as a reference. Any
other `$` in an argument is refused, and braces are text. An input
named in an argument has to be one the command declares, and a
[secret input](#inputs) is not taken in an argument at all. See
[command lines](environment.md#command-lines) for the rules every
command line follows.

A value that several commands and services share, such as a queue's
name, is declared once in `[tool.muru.vars]` and named as
`${var:NAME}`:

```toml
[tool.muru.vars]
queue = "shop-default"

[tool.muru.commands.purge]
run = ["celery", "-A", "shop", "purge", "-Q", "${var:queue}"]
```

A command run with `muructl command run` and no run up takes the
values `[tool.muru.run.vars]` and `muru.local.toml` set, as it takes
their places.

## A command's variables

A command's `env` is an [`env` table](environment.md) like the
project's, for that command alone. A value is text, a secret, the path
of a place, a template, or the value of one of the command's inputs:

```toml
[tool.muru.commands.export]
run = ["python", "export.py"]
inputs.day = { required = true }

[tool.muru.commands.export.env]
EXPORT_DAY = { input = "day" }
EXPORT_LABEL = { template = "export-${input:day}" }
EXPORT_DIR = { place = "data:exports" }
EXPORT_FILE = { template = "${place:data}/exports/${input:day}.csv" }
EXPORT_KEY = { secret = { store = "vault", key = "shop/export-key" } }
PATH = { template = "${place:tools}/bin:${env:PATH}" }
```

The table is laid over the release's variables each time the command
is run:

| Value | The command is given |
| --- | --- |
| Text | The text as it is written |
| `{ input = "NAME" }` | The value the run has for the input NAME, whole |
| `{ place = "NAME" }` or `{ place = "NAME:SUBDIR" }` | The absolute path of the [place](places.md) |
| `{ template = "..." }` | The [template](environment.md#templates) with its places and variables in it, and each `${input:NAME}` replaced by the input's value |
| `{ secret = { store = "...", key = "..." } }` | The [secret](secrets.md)'s value, or with `as = "file"` the path of a file that holds it, in `NAME_FILE` |

`${env:NAME}` in a command's template is a variable of the release's
environment or another variable of the command's table, and a
reference to the template's own variable is the value the release has
for it.

A secret input is given to a variable as `{ input = "NAME" }` and in no
other way. A template that names one, or that refers to a variable
whose value is one, is refused when the project is read.

An input's value, a secret's value, a place's path and what
`${env:NAME}` stands for are used as they are: nothing in them is read
as a reference.

A secret in a command's `env` is read from the daemon's stores when
the command is run. Its value is not shown by `muructl command list`,
in an event or in the run's record, and a file that holds one is
removed when the run ends, or when the run is refused before it
starts. A command run without the daemon, through
`muructl run`, `muructl serve` or on its own, is refused when its `env`
has a secret, and the message names the variable.

A place a command's `env` names counts as used, so a place may be
declared for a command alone.

## Inputs

| Key | Meaning |
| --- | --- |
| `required` | A run without a value is refused |
| `default` | The value when none is given |
| `pattern` | A regular expression the whole value must match |
| `secret` | The value is never shown, logged or put in an event. It is given to the command only as a whole value of `env`, written `{ input = "NAME" }`, never in `run`, where the process's command line would show it |
| `description` | What the value is, shown by `muructl command list` and when asked for |

An input that is neither given nor has a default is empty in `run` and
`env`, and is left out of a callable's keyword arguments, so the
function's own default applies.

## Running a declared command

```console
$ muructl command list shop
shop@r7

migrate: Apply database migrations
  run: python manage.py migrate --noinput
  timeout 600s, one run at a time
  last run: 2026-11-01T10:02:13Z with r7, exited with status 0 after 3s

add-user: Create an administrator
  run: python manage.py createsuperuser --noinput --username ${input:username} --email ${input:email}
  input email (required): Where account mail goes
  input password (required, secret)
  input username (required, matching [a-z][a-z0-9_]*)
...
```

```
muructl command run shop migrate
muructl command run shop add-user --input username=amy --input email=amy@example.com
```

The second asks for the password on the terminal, without echo, since it
is required and was not given. Without a terminal a required input must
be given, and the run is refused, naming the input, before anything
starts. Two ways keep a secret off the command line:

```
printf '%s' "$PASSWORD" | muructl command run shop add-user \
    --input username=amy --input email=amy@example.com --input-stdin password

muructl command run shop add-user \
    --input username=amy --input email=amy@example.com \
    --secret-input password=local/admin-password
```

`--input-stdin` reads one input's value from standard input.
`--secret-input` names an entry in one of the daemon's [secret
stores](secrets.md) as `STORE/KEY`, which the daemon reads itself, so the
value never passes through `muructl` at all.

Name a release, `shop@r8`, to run that release's command instead of the
current release's. Output, exit status and stopping work as for
`muructl exec`, below.

## Callables

A command with `call` runs the function in a new process with the
release's interpreter, environment and source directory, so its module
imports as the application's own do:

```python
# shop/ops.py
def backup(target):
    ...
    return 0
```

The function gets the inputs as keyword arguments, and may be an `async`
function. An integer it returns is the exit status; returning anything
else is success, and an exception it raises prints its traceback and
exits with status 1. `MURU_COMMAND` names the command.

## One-off commands

`muructl exec` runs a command that is not declared, with an application's
current release:

```console
$ muructl exec shop -- python manage.py showmigrations orders
orders
 [X] 0001_initial
 [X] 0006_add_tracking
 [ ] 0007_add_carrier
```

Everything after `--` is the command and its arguments, run as `run` is,
without a shell, so quote them as you would for any program rather than
for a shell line. They are given to the program as they are: nothing in
a one-off command is a reference. Name a release to run with that one instead, a held
candidate before it takes traffic say:

```
muructl exec shop@r8 -- python manage.py check --deploy
```

## Output and exit status

Output appears as the command writes it, standard error on standard
error, and `muructl` exits with the command's exit status. A command that
fails says how:

```console
$ muructl exec shop -- python manage.py migrate orders 0042
CommandError: Cannot find a migration matching '0042' from app 'orders'.
muru: the command exited with status 1 after 2s
```

The command runs in the release's source directory with the release's
environment variables; `MURU_APP`, `MURU_RELEASE` and `MURU_RELEASE_DIR`
say what it runs with, and `MURU_DATA_DIR`, `MURU_MEDIA_DIR`,
`MURU_UPLOADS_DIR` and `MURU_STATIC_DIR` where the application keeps its
data and the release its built static files, as the release's workers
have them (see [keeping data between releases](data-directory.md)). It gets no input and no terminal, so an
interactive program such as `manage.py shell` cannot be run this way.

`--json` prints each line of output, and last how the command ended, as
JSON lines (see [JSON output](../reference/json-output.md)).

## Stopping a command

Interrupting `muructl`, with Ctrl-C or by closing the session it runs in,
stops the command: the command's own process gets SIGTERM, anything it
started gets SIGTERM once that process has ended, and whatever is left
gets SIGKILL once the stop grace has passed. A worker's main process so
stops its pool of processes itself, as it does when it runs on its own.
A command past its `timeout` is stopped the same way, and `muructl` says
so and exits with the command's status, or with 1 when the command exits
with 0 once stopped. So is a command that runs
through the daemon, `muructl run` or `muructl serve` when that shuts down,
inside its shutdown budget when it has one. A second Ctrl-C or SIGTERM to
a `muructl run` in development, while it waits for them, kills those
commands at once. Something it started that has left its session, as a
daemon does, is not stopped. A long command that should not depend on the
session is run [detached](#running-a-long-command-detached).

The stop grace is ten seconds unless the command sets `stop_timeout`, as a
worker that finishes its current task before it exits does:

```toml
[tool.muru.commands.worker]
description = "Process background tasks"
run = ["celery", "-A", "shop", "worker", "--loglevel", "info"]
stop_timeout = "25s"
```

`--stop-timeout` on `muructl command run` sets the grace for one run, in
place of the command's `stop_timeout`, and `muructl exec` takes it for a
one-off command, which has no table to set it in:

```console
$ muructl exec shop --stop-timeout 1m -- python manage.py rebuild_index
```

The grace is the same however the command is stopped, by Ctrl-C, a
signal, its `timeout`, `muructl command stop` or a shutdown, and wherever
it runs. A shutdown with a budget kills what is left at the end of the
budget, if that comes first. When `muructl command run` is a container's
main process, keep the grace inside what the platform gives the container
to stop after its SIGTERM, such as a Kubernetes pod's
`terminationGracePeriodSeconds` (30 seconds by default), since the
platform's SIGKILL ends `muructl` and the command together (see [a
background worker](kubernetes.md#a-background-worker)).

When `muructl` runs the command itself, because nothing serves the
project, Ctrl-C, SIGTERM or the SIGHUP of its terminal closing stops the
command the same way. `muructl` waits for it to end, says why it was
stopped, and exits with 128 plus the signal it got: 130 for Ctrl-C, 143
for SIGTERM and 129 for SIGHUP:

```console
$ muructl command run migrate
Running migrations:
^C
muru: the command stopped because muructl got SIGINT; it was killed by signal 15 after 4s
```

A second Ctrl-C, SIGTERM or SIGHUP kills the command, and anything it
started, at once. Output that `muructl` can no longer write, as when it
is piped to `head`, stops the command the same way: `muructl` waits for
it to end and exits with 1, saying why.

## Running a long command detached

`--detach` starts a run under the daemon and returns at once, printing
the run's id:

```console
$ muructl command run shop backup --detach
muru: started run 42; muructl command logs 42 --follow follows it
$ muructl exec shop --detach -- python manage.py rebuild_index
muru: started run 43; muructl command logs 43 --follow follows it
```

A detached run does not depend on the session that started it: closing
the terminal or dropping the SSH connection leaves it running. It also
outlives the daemon when the daemon stops without `--shutdown` or
upgrades itself, as the hosts do, and the next daemon takes it over. A
shutdown, `muructl daemon stop --shutdown`, stops it with the rest,
inside the shutdown's budget. Its `timeout` applies as to any run.

Follow a run's output with `muructl command logs`, which reads the run's
own file and with `--follow` keeps printing until the run ends:

```console
$ muructl command logs 42 --follow
2026-11-02T10:02:13.511Z [command backup] backing up 12,000 orders to s3://backups/shop
2026-11-02T10:14:40.902Z [command backup] done
2026-11-02T10:14:40.913Z [command backup] exited with status 0 after 12m27s
```

`--lines N` changes how many lines come first and `--no-timestamps`
leaves the times off. `muructl command stop 42` stops a run under way as
its timeout would: SIGTERM, then SIGKILL once its stop grace has passed. It stops a
run whose caller is waiting for it as well.

`muructl command runs shop` lists the runs of the application's commands
that the daemon keeps, those under way first, and `muructl command runs
shop backup` those of one command; `exec` names the one-off commands'.
`muructl command status 42` shows one:

```console
$ muructl command runs shop
RUN    COMMAND  RELEASE  TRIGGER              STARTED              STATE
43     exec     r7       manual               2026-11-02T10:05:01Z under way (detached, pid 52140)
42     backup   r7       manual               2026-11-02T10:02:13Z exited with status 0 after 12m27s
$ muructl command status 42
run 42 of backup for shop@r7
  started    2026-11-02T10:02:13Z by deploy, manual, detached
  inputs     target=s3://backups/shop
  ended      2026-11-02T10:14:40Z: it exited with status 0 after 12m27s
  exit       0
  output     apps/shop/commands/backup/42.log
```

## Schedules

A declared command can carry a schedule, and the daemon runs it at those
times with the application's current release, as `muructl command run`
would:

```toml
[tool.muru.commands.clearsessions]
run = ["python", "manage.py", "clearsessions"]
timeout = "10m"
schedule = { cron = "30 3 * * *", timezone = "Australia/Sydney" }

[tool.muru.commands.warm-cache]
call = "shop.ops:warm_cache"
timeout = "5m"
schedule = { at_boot = true }
```

| Key | What it does |
| --- | --- |
| `cron` | A cron expression, five fields or `@hourly`, `@daily`, `@weekly`, `@monthly` and `@yearly`, as an [overlay schedule](overlays.md) takes, read as local times in `timezone`. A time that a daylight saving change skips runs at the next instant that exists, and one it repeats runs once |
| `timezone` | The IANA time zone `cron` is read in, such as `Australia/Sydney`; the system's without one |
| `at_boot` | `true` runs the command when the daemon starts from nothing: its first start, after a reboot, or after `muructl daemon stop --shutdown`. It does not run when a daemon takes over what one that stopped without `--shutdown`, or upgraded itself, left running. It may be given with `cron` or alone |
| `inputs` | Input values a scheduled run is given, by name; the others take their defaults |
| `secret_inputs` | Inputs taken from one of the daemon's [secret stores](secrets.md), by name, each as `STORE/KEY` |

A command with a schedule must have a `timeout`, so each scheduled run
ends, and the next run after a deploy uses the new release. A schedule
on a command whose required input has no default must give that input in
`inputs` or `secret_inputs`. A deploy or apply that breaks either rule is
refused.

Each scheduled run is a [detached run](#running-a-long-command-detached)
with the trigger `schedule`, asked for by `daemon`, so `muructl command
runs`, `status` and `logs` show it, and it outlives a daemon restart or
upgrade as any detached run does. `muructl command list` shows each
command's schedule and when it is next due:

```console
$ muructl command list shop
...
clearsessions
  run: python manage.py clearsessions
  timeout 600s
  schedule: 30 3 * * * in Australia/Sydney; next 2026-11-02T16:30:00Z
```

A scheduled run due while a run of the same command is under way, from
the schedule or by hand, is skipped, with a `command.skipped` event
naming the run under way. `exclusive = true` applies across every
trigger, so a run asked for by hand while a scheduled run of an exclusive
command is under way is refused. A run that falls due while no daemon is
running, or while the application has no release that runs commands, is
not made up later; the next due time is.

Schedules run under the daemon only. `muructl run` says at start which
commands are scheduled and when each is next due, and runs none of them;
run one by hand with `muructl command run NAME`. `muructl serve` runs no
schedules either: on Kubernetes a CronJob runs the command, as the
[Kubernetes guide](kubernetes.md#scheduled-commands) shows.

## What is recorded

The command's output is added to the release's log, each line prefixed
with the full UTC time and `[command NAME]` (`[command exec]` for a
one-off command), so `muructl logs shop` shows it among the workers'
output, in time with them, and the line saying how it exited follows:

```
2026-11-02T10:02:16.204Z [command migrate] applied 0002_quantity.sql
2026-11-02T10:02:16.221Z [command migrate] exited with status 0 after 20ms
```

Each run is also
in the events, with its inputs, a secret's as `***`:

```console
$ muructl events
    41 10:02:13 info     command.started      shop@r7                  add-user: started (pid 52113), with email=amy@example.com, password=***, username=amy
    42 10:02:16 info     command.finished     shop@r7                  add-user: exited with status 0 after 3s
```

A command that exits with a status other than 0, or is stopped, is a
`command.failed` event. `muructl command list` shows each declared
command's last run.

The daemon keeps a record of every run, whether its caller waits for it
or it runs detached: the command, the release, who asked and how
(`manual` for `muructl command run` and `muructl exec`, `schedule` for a
scheduled run), the inputs with
a secret's value as `***`, when it started and how it ended. Each run's
output also goes to a file of its own, `apps/APP/commands/NAME/RUN.log`
in the log directory, with the full UTC time on every line, which
`muructl command logs RUN` reads. The last 20 runs of each command are
kept, with their files; `keep_command_runs` in the daemon's `[daemon]`
table changes how many, taking effect as each run ends:

```toml
[daemon]
keep_command_runs = 50
```

An exclusive command's claim is kept with the runs: while a run of it
has not ended, another is refused, naming the run under way, even after
the daemon that started it has stopped. A run that a waiting caller
started ends with the daemon that ran it, and if that daemon stopped
without stopping it, the next daemon kills what is left of the run and
records that it was stopped. An application with a run under way cannot
be removed until the run ends.

## Which releases run commands

Any release of an application that runs workers: serving, held,
retained, drained or stopped. A release whose environment the daemon
builds from `uv.lock` must have started once, which builds it. A
[managed server](managed-servers.md)'s release has no interpreter of its
own and runs none.

A development run with `muructl run`, and `muructl serve`, have no
releases to name. Their commands are [the project's
own](#the-projects-own-commands).

## The project's own commands

Leave the application out, and a command is one of the project in the
current directory:

```
muructl command list
muructl command run migrate
muructl command run add-user --input username=amy --input-stdin password
muructl exec -- python manage.py showmigrations orders
```

The commands are the ones the project's file declares now. Each runs in
the project directory with the interpreter, the runtime library and the
`[tool.muru.env]` variables the application is served with, over the
environment `muructl` itself has. Inputs, callables, `timeout`, output,
the exit status and stopping work as they do for a release's command.

Where the command runs depends on what is running:

- **Through `muructl run` or `muructl serve`.** When a development run
  of the project is up, or `muructl serve` is running in the container
  or for the project, the command runs through it. A serve is found in
  the run directory (`MURU_RUN_DIR`, else `/run/muru`), and, from the
  project's directory or the directory it was started from, wherever
  its own run directory is. `--instance NAME` or `MURU_INSTANCE` runs the
  command through the instance it names, as `--socket` or `MURU_SOCKET`
  does, and is refused when that instance is not running. Its output
  joins that process's output, prefixed `[command NAME]`, so the
  terminal, the container's log and `muructl logs` show it, and its
  start and end are printed as
  `command.started`, `command.finished` and `command.failed` lines.
  Under `muructl serve --log-format json` each line is a record of kind
  `command`, with the command's name in its `command` field.
  `MURU_RELEASE` names the release that serves, `r1` and so on.

- **By `muructl` itself.** When nothing serves the project, `muructl`
  starts the command and waits for it. Nothing else needs to be running,
  which is what a Kubernetes Job, an init container, a Helm hook or a
  step of a CI job needs. Its output goes to standard output and
  standard error alone, and `MURU_RELEASE` is not set. Its data,
  static and named places, and its clean environment settings, are
  `muructl run`'s or `muructl serve`'s, as [the places of a command
  muructl runs itself](#the-places-of-a-command-muructl-runs-itself)
  says. When a serve or development run of the project is running but
  does not answer,
  `muructl` says so on standard error, with the `--instance` value that
  reaches it, and runs the command itself.

`--chdir DIR` names the project from another directory, as it does for
`muructl run`. A command `muructl` runs itself finds the rest as
`muructl serve` and `muructl run` do:

| What | Where it is looked for, in order |
| --- | --- |
| The project | `--chdir`, `MURU_SERVE_CHDIR`, the current directory |
| The project's settings | The `muru.toml` or `pyproject.toml` in the project |
| The interpreter | `--python`, `MURU_SERVE_PYTHON`, `python` in the settings, the active virtual environment, the project's `.venv`, `/app/.venv`, `python3` on `PATH` |
| The runtime library | The interpreter's environment when it holds this version of `muru`; else the directory `--runtime-dir` or `MURU_SERVE_RUNTIME_DIR` names; else the directory the environment's [build record](#the-places-of-a-command-muructl-runs-itself) names; else `/opt/muru` when it holds one; else where `muructl run` keeps it |

A Job and a Deployment made from one image, with the same environment
variables, so find the same settings, interpreter and library. No environment is
built for a command: build it first, with `muructl build` or by running
the application once.

What differs by where a command runs:

| | A named application, under the daemon | Through `muructl run` or `muructl serve` | By `muructl` itself |
| --- | --- | --- | --- |
| The code | The release's source | The project directory | The project directory |
| `exclusive = true` | One run at a time for the application | One run at a time for that process | Not checked: one run at a time is up to what starts it, such as a Job with `parallelism: 1`, a Helm hook or the migration tool's own lock |
| `--secret-input` | Read from the daemon's secret stores | Refused; give the value with `--input-stdin` | Refused; give the value with `--input-stdin` |
| Output and events | The release's log and the events | That process's output | Standard output and standard error |
| The last run in `muructl command list`, and every run's record and output file | Kept | Not kept | Not kept |
| `--detach` | Runs on under the daemon | Refused | Refused |
| `schedule` | Run by the daemon | Listed at start by `muructl run`, not run | Not run; a CronJob runs the command |

A project whose `[tool.muru.env]` takes a value from a secret store is
served by the daemon alone, and its commands are run there too, as is a
command whose own `env` takes one. The
secrets a container is given are in its environment or mounted as files,
and a command sees them as the application does.

With an application named the command always goes to the daemon, which
runs it with that release's own code and not with what is in the current
directory. `--chdir`, `--config`, `--python`, `--runtime-dir` and `--as`
are refused there.

### The places of a command muructl runs itself

A command `muructl` runs itself takes the places and the clean
environment settings of one of two ways of running the project:

- **`muructl run`'s.** The data and static directories a `muructl run`
  of the project uses, with the `data_dir` of the run table or
  `muru.local.toml`, the [named places](places.md) and vars the run
  table and `muru.local.toml` give, and their `clean_env` and
  `pass_env`. A migration run beside `muructl run` migrates the
  database it serves, whether or not the run is up.

- **`muructl serve`'s.** What `muructl serve` would have with the same
  settings: a data directory only when `MURU_SERVE_DATA_DIR` or the
  serve table's `data_dir` names one, which must be there and
  writable, with its `media` and `uploads` parts made in it; the static
  directory `staticfiles` in the project, or the one
  `MURU_SERVE_STATIC_DIR` or `static_dir` names, which is never made;
  the named places and vars of the serve table,
  [`muru.serve.toml`](containers.md#the-images-settings), the
  [serve file](containers.md#the-serve-file) and the
  `MURU_SERVE_PLACE_NAME` and `MURU_SERVE_VAR_NAME` variables; and the
  `clean_env` and `pass_env` of the serve table, `muru.serve.toml` and the serve file,
  with `MURU_SERVE_CLEAN_ENV` and `MURU_SERVE_PASS_ENV` over them. The
  serve file is the one `--config` or `MURU_SERVE_CONFIG` names. A migration Job given the same
  variables or settings file as the serving containers writes where
  they read.

The command takes `muructl serve`'s when the environment of its
interpreter was built by `muructl build --deployment`, which records the
build in `muru.build.toml` at the top of the environment, and says so on
standard error:

```console
$ muructl exec -- python manage.py migrate
muru: /app/.venv/muru.build.toml records a deployment build, so the command takes muructl serve's places and settings; MURU_COMMAND_AS=run, or --as run, gives it muructl run's
```

Otherwise it takes `muructl run`'s. `--as run` or `--as serve` on
`muructl command run` and `muructl exec` chooses for one command, and
`MURU_COMMAND_AS`, set to `run` or `serve`, for every command run with it
set, as in an image built some other way than with `muructl build`:

```console
$ muructl exec --as serve -- alembic upgrade head
```

A command run through `muructl run` or `muructl serve` has that
process's places, whatever `--as` and `MURU_COMMAND_AS` say.

With `muructl run`'s places, when the data directory or the static
directory cannot be made, as under a home the container's user cannot
write or on a read-only root filesystem, the command runs with neither,
`MURU_DATA_DIR`, `MURU_MEDIA_DIR`, `MURU_UPLOADS_DIR` and
`MURU_STATIC_DIR` unset, and says on standard error which could not be
made:

```console
$ muructl exec -- python -c "print('hello')"
muru: making the data directory /.local/state/muru/runs/shop-3f9a2c41d0b7/data failed: Read-only file system (os error 30), so the command runs without the run's data and static directories, MURU_DATA_DIR, MURU_MEDIA_DIR, MURU_UPLOADS_DIR and MURU_STATIC_DIR unset; MURU_COMMAND_AS=serve, or --as serve, gives it muructl serve's places
hello
```

A command that does not use them runs as it would; one that does fails
as it would without them.

## Migrations

Running migrations while two releases share a database takes some care;
[database migrations](migrations.md) covers how.

The tutorial [commands and migrations](../tutorials/commands-and-migrations.md)
walks through declaring commands, a migration as a gate, detached runs
and schedules with a small application.
