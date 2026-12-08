# Environment variables

A project gives its processes variables in an `env` table. A value is
text, a [secret](secrets.md), the path of a [place](places.md), or a
template built from places, other variables and the project's
[named values](#named-values):

```toml
[tool.muru.env]
SITE_HOST = "shop.example.com"
API_KEY = { secret = "api_key" }
HF_HOME = { place = "models" }
MODEL_CACHE = { template = "${place:models}/cache" }
REPORT_URL = { template = "https://${env:SITE_HOST}/reports/" }
PATH = { template = "${place:tools}/bin:${env:PATH}" }
```

## Where variables are declared

| Table | Applies to |
| --- | --- |
| `[tool.muru.env]`, or `[env]` in a `muru.toml` | The project, however it runs |
| `[app.NAME.env]` in an applied file | Every release of the application created from then on |
| `env` in a release's table, and `muructl deploy --env NAME=VALUE` and `--secret` | That release |
| `env` in a service's table | That service, over its release's variables |
| `env` in a command's table | Each run of that command, over its release's variables |

A later row takes precedence over an earlier one, a variable by its
name. The [variables Muru sets](../reference/environment-variables.md)
take precedence over them all.

## Variables from outside the project

A process also has variables that no `env` table declares: those of the
shell, the container or the service manager that started Muru. Which of
them reach the application depends on how it runs.

| Running under | The application's processes start with |
| --- | --- |
| The daemon | The base, what `pass_env` in the daemon's file names, what the release declares and what Muru sets. Nothing else the daemon has reaches a release. |
| `muructl run` | Everything the shell that started it has, with what the project declares and what Muru sets over it. With `clean_env = true`: the base, what the run's `pass_env` names, what the project declares and what Muru sets. |
| `muructl serve` | Everything the container has, with what the project declares and what Muru sets over it. With `clean_env = true`: the base, what serve's `pass_env` names, what the project declares and what Muru sets. |

The base is `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, every variable
that begins `LC_`, `TZ` and `TMPDIR`, each when it is set.

`muructl run` passes the shell's environment on for convenience: a
project runs with nothing to list. The application can then read
anything the shell holds, and a variable it depends on is written
nowhere in the project. Under a daemon that variable is not there.

A variable passed on is passed on as it is. The host, the workers and
the project's commands run in the project, so a relative path in an
inherited variable, such as `PYTHONPATH=lib` or `MURU_SOCKET=run/admin.sock`,
names a directory under the project there, whichever directory
`muructl run` was started in. Give such a variable an absolute path.

### Saying what the project takes

Turn `clean_env` on in the run table, and list the variables the
application takes from outside in `pass_env`. This is the recommended
way to set a project up:

```toml
[tool.muru.run]
clean_env = true
pass_env = ["DATABASE_URL", "SENTRY_DSN", "AWS_*"]
```

The application's host and workers, the project's
[commands](commands.md) and its [services](services.md) then start with
the base, the variables the list names, `[tool.muru.env]` and what Muru
sets, and with nothing else of the shell. The project states what it
takes from outside, and it runs as it does under a daemon: a variable
the application reads that none of these gives it is missing in the
run too.

- An entry is a variable's name, or a name ending in `*` for every
  variable that begins with it, such as `AWS_*`.

- A name that begins `MURU_`, and `*` alone, are refused when the run
  starts.

- A name the shell does not hold passes nothing, and is not an error.

- What the project declares in `[tool.muru.env]`, and the run's
  [`.env` file](run-settings.md#variables-from-a-env-file), take
  precedence over a variable that is passed.

- `${env:NAME}` in a [template](#templates) sees the clean
  environment. A template that refers to a variable of the shell that
  `pass_env` does not name is refused when the run starts.

- `pass_env` without `clean_env` changes nothing: everything is passed.
  The list still records what the project expects, and `muructl run
  --print-config` says it is not applied.

`muructl` itself keeps the environment it was started with. It reads
`MURU_STATE_DIR` and the other location variables, uv's settings and a
proxy for a download from it as before, and a build, the reload, HTTPS
with the development certificate and `muructl debug attach` are not
changed by `clean_env`.

A variable only one developer's tools need goes in `muru.local.toml`,
whose list is added to the project's:

```toml
# muru.local.toml
[run]
pass_env = ["SSH_AUTH_SOCK", "PYDEVD_*"]
```

`muru.local.toml` may also set `clean_env` for one machine. For one
run, `--pass-env NAME` adds a name and may be repeated, `--clean-env`
turns the setting on and `--no-clean-env` turns a file's setting off:

```
muructl run --clean-env --pass-env DATABASE_URL --pass-env 'AWS_*'
```

When the run starts it says that the environment is clean and how many
variables `pass_env` passed:

```
clean environment: 4 variables passed by pass_env
```

`muructl command run` and `muructl exec` with no run up read
`clean_env` and `pass_env` from the run table and `muru.local.toml`,
or, when they take [`muructl serve`'s settings](commands.md#the-places-of-a-command-muructl-runs-itself), as `muructl
serve` reads them.

### Under the daemon

A release always starts from a clean environment under a daemon, and
the daemon does not read the project's `pass_env`: what a node passes
on to the applications on it is set in the [daemon's
file](daemon.md#what-a-releases-environment-holds).

```toml
# the daemon's configuration file
[daemon]
pass_env = ["HTTPS_PROXY", "NO_PROXY", "SSL_CERT_FILE"]
```

Each variable in a project's `pass_env` is given to the release in one
of two ways:

- Declared for the application: `[app.NAME.env]` in an applied file,
  `muructl deploy --env NAME=VALUE`, or a [secret](secrets.md) for a
  value such as a database URL with a password.

  ```toml
  # /srv/site/shop.toml
  [app.shop.env]
  SENTRY_DSN = "https://key@sentry.example.com/4"
  DATABASE_URL = { secret = { store = "vault", key = "shop/database-url" } }
  ```

- Passed by the node, where the variable is the machine's and is set in
  the daemon's own environment: add its name to `pass_env` in the
  daemon's file.

`muructl deploy --dry-run` lists each variable a release would have and
where it comes from, by name.

### In a container

`muructl serve` takes the same two settings in its `[tool.muru.serve]`
table, as `--clean-env` and `--pass-env NAME`, and as the
`MURU_SERVE_CLEAN_ENV` and `MURU_SERVE_PASS_ENV` variables (see
[containers](containers.md#a-clean-environment)).

## Text

A value written as a string is given to the process as it is written.
Nothing in it is expanded: `"$HOME/x"` is those eight characters, and
`"{name}"` is those six. This holds in every `env` table, a service's
and a command's among them, and for `--env NAME=VALUE` and each line of
a run's `.env` file.

## Templates

A value written as a table with `template` is built when the process
starts:

| In the template | Becomes |
| --- | --- |
| `${place:NAME}` | The absolute path of the place NAME |
| `${env:NAME}` | The value of the variable NAME |
| `${var:NAME}` | The [named value](#named-values) NAME |
| `${app:NAME}` | What NAME says of [the application](#the-application-in-a-template) |
| `$$` | A `$` |

Any other `$` in a template is refused, and the message says where it
is.

A place is one the project declares in `[tool.muru.places]` or one Muru
provides: `data`, `media`, `uploads`, `static` and `source`. The
reference takes the place's name and nothing else, and a directory in
the place is written after it: `${place:data}/exports`.

`${env:NAME}` is a variable of the environment the process starts
with:

- An entry of the `env` tables, another template among them. Templates
  are resolved in the order their references need, whatever order they
  are written in.

- A variable Muru sets, such as `MURU_APP` or `MURU_PLACE_MODELS`.

- A variable the process inherits (see [variables from outside the
  project](#variables-from-outside-the-project)). Under the daemon
  that is the base and what the daemon's `pass_env` names. Under
  `muructl run` and `muructl serve` it is the environment muructl was
  started with, or with `clean_env` the base and what their own
  `pass_env` names.

A template in a service's `env` also takes `${service:index}`, the
instance's index, and `${service:run_dir}`, its own directory (see
[services](services.md#what-an-instance-is-given)).

A template in a command's `env` also takes `${input:NAME}`, the value
of one of the command's inputs:

```toml
[tool.muru.commands.export]
run = ["python", "export.py"]
inputs.day = { required = true }

[tool.muru.commands.export.env]
EXPORT_FILE = { template = "${place:data}/exports/${input:day}.csv" }
```

What a reference stands for is used as it is: nothing in an input's
value, a place's path or another variable's value is read as a
reference. `${env:NAME}` in a command's template is a variable of the
release's environment or another variable of the command's own table.

Braces mean nothing in a template: `{name}`, `{{` and `}}` are text.

### The application in a template

`${app:NAME}` is the application the template is filled for. NAME is
one of four:

| Reference | Is | Under `muructl run` and `muructl serve` |
| --- | --- | --- |
| `${app:name}` | The application's name, as `MURU_APP` | The same |
| `${app:release}` | The release, such as `r3`, as `MURU_RELEASE` | `r1`, then `r2` and so on as a reload starts each release |
| `${app:revision}` | The commit the release came from | The commit the project's git checkout is at under `run`; what `--metadata commit=COMMIT` or `MURU_SERVE_METADATA_COMMIT` gives under `serve` |
| `${app:deployment}` | The [deployment](../how-it-works/configuration.md#deployments) that owns the application | The application's name |

```toml
[tool.muru.env]
OTEL_SERVICE_NAME = { template = "${app:name}" }
SENTRY_RELEASE = { template = "${app:name}@${app:revision}" }
CACHE_PREFIX = { template = "${app:name}:${app:release}:" }
```

The revision of a daemon's release is the `commit` of its metadata,
which `muructl deploy` fills from the git checkout the source is in and
`--metadata commit=COMMIT` sets. When no commit is known the reference
is empty: a deploy, its `--dry-run`, `muructl release show`, the start
of a run and `--print-config` each say that the revision is unknown
when a template names it.

The reference is taken in an `env` template of the project, of an
application's settings, of a release, of a command and of a service,
in every argument of a command line, and in a [named
value](#named-values). The values are those of the release being
started, so every start of one release gives the same ones. A name
other than the four is refused when the configuration is read, with
the names the reference takes. A service of the node, which belongs to
no application, takes none.

### Adding to a variable

In the template of a variable, a reference to that same variable is
the value it would have without the entry: the one from the table below
it in the order above, else the inherited one.

```toml
[tool.muru.env]
PATH = { template = "${place:tools}/bin:${env:PATH}" }
```

The release's `PATH` is the place's `bin` directory, then the `PATH`
the process inherits. Muru then puts the interpreter's directory first,
as it does for a `PATH` written as text.

In a service's table and a command's, the value below is the one the
release has, so the same template there adds to the release's `PATH`.

### What is refused

A template is checked when a release is created, when a file is
applied and when `muructl run` or `muructl serve` starts:

| Refused | The message names |
| --- | --- |
| A `$` that begins no reference, `${` with no `}`, a reference the table does not take | The variable, the template and the position |
| A reference that belongs elsewhere, such as `${input:NAME}` outside a command's table | The variable, the template and where the reference belongs |
| A place that is neither declared nor Muru's | The variable and the place |
| A named value that nothing declares or sets | The table, the variable and the name, with the closest name there is |
| A reference to a variable whose value is a secret, and `${secret:...}` | The variable and the reference |
| Templates that refer to each other in a cycle | The variables of the cycle, in order |

A reference to a variable that is not set is refused when the
environment is built: the release, command, service or run does not
start, and the message names the variable, the template and the
reference. A variable set to nothing is set.

A secret is not part of a template. A value that needs one inside it,
such as a database URL with a password, is kept whole as one secret.
This holds for a secret of any table the variable can see: a template
in a service's or a command's `env` that refers to a secret of its
release is refused too.

## Named values

A value that several settings need is declared once, by name, in
`[tool.muru.vars]`, or `[vars]` in a `muru.toml`, and each setting
refers to it as `${var:NAME}`:

```toml
[tool.muru.vars]
queue = "shop-default"
log_level = "info"
workers_dir = "${place:data}/workers"

[tool.muru.services.worker]
command = ["celery", "-A", "shop", "worker", "-Q", "${var:queue}",
           "--loglevel", "${var:log_level}"]

[tool.muru.commands.purge]
run = ["celery", "-A", "shop", "purge", "-Q", "${var:queue}"]

[tool.muru.env]
CELERY_QUEUE = { template = "${var:queue}" }
```

`${var:NAME}` is taken wherever a template is: a `template` value of
any `env` table and every argument of a [command
line](#command-lines). A setting that is not a template, such as
`processes` or a directory, takes none.

A named value is not an environment variable. A process is given it
only where an `env` entry or an argument names it: above, the
application has `CELERY_QUEUE` and nothing called `log_level`.

A named value is plain text and is shown wherever settings are. A
secret is kept as a [secret](secrets.md) in an `env` table.

### Declaring a value

| Written as | Means |
| --- | --- |
| `queue = "shop-default"` | The value. |
| `workers_dir = "${place:data}/workers"` | A value built from a place. |
| `error_queue = "${var:queue}-errors"` | A value built from another named value. |
| `broker = {}` | A named value with no value. Every way the project runs must set it. |
| `queue = { default = "shop-default" }` | The table form of a value. |

A name is lower-case letters, digits and underscores, starting with a
letter.

Every value is a template, with no `template` key to say so:

| In the value | Becomes |
| --- | --- |
| `${place:NAME}` | The absolute path of the place NAME |
| `${var:NAME}` | The named value NAME |
| `${app:NAME}` | What NAME says of [the application](#the-application-in-a-template) that uses the value |
| `$$` | A `$` |

Any other `$` is refused. A value takes no `${env:NAME}`, no
`${input:NAME}` and no reference of a service's or a managed server's
instance, so a named value is the same in every process of a release.
Values that refer to each other are resolved in the order their
references need, and values that refer to each other in a cycle are
refused, with the names of the cycle in order.

### Setting a value where the project runs

Each way of running sets named values beside the table that [binds its
places](places.md#binding-a-place). A value set there replaces the
declared one, and is written as a declared one is.

| Running under | Set in, each replacing the one before |
| --- | --- |
| `muructl run` | `[tool.muru.run.vars]` in the project's file (`[run.vars]` in a `muru.toml`); `[vars]` in `muru.local.toml`; `--var NAME=VALUE`, which may be repeated |
| `muructl serve` | `[tool.muru.serve.vars]` in the project's file; `[vars]` in the [serve file](containers.md#the-serve-file) that `--config` or `MURU_SERVE_CONFIG` names; `MURU_SERVE_VAR_NAME`, the name in upper case; `--var NAME=VALUE`, which may be repeated |
| The daemon | `[vars]` in the [daemon's configuration file](daemon.md#the-daemons-configuration-file), for every application on the node; `[app.NAME.vars]` in a file `muructl apply` reads, for every release of the application |

```toml
# pyproject.toml
[tool.muru.vars]
queue = "shop-default"
broker = {}

[tool.muru.run.vars]
broker = "redis://localhost:6379/0"
```

```toml
# /srv/site/shop.toml
[app.shop.vars]
queue = "shop-production"
broker = "redis://queue.internal:6379/0"
```

```
muructl run --var queue=shop-experiment
```

`muructl command run` and `muructl exec` with no run up use the values
from `[tool.muru.run.vars]` and `muru.local.toml`, or, when they take
[`muructl serve`'s settings](commands.md#the-places-of-a-command-muructl-runs-itself), those `muructl serve` would use.

Under the daemon a change to `[app.NAME.vars]` or to `[vars]` applies
to the processes started after it. A value in the daemon's own `[vars]`
refers only to other values of that table and to the places of the
daemon's `[places]` table. A file states an application's values in
full: one the file no longer has is removed. A file may set a value
the project does not declare, for a template the file itself adds.
`muructl deployment export` writes an application's values with its
table.

### What is refused

| Refused | When | The message names |
| --- | --- | --- |
| `${var:NAME}` where nothing declares or sets NAME | When the project is read, a release is created or a file is applied | The setting and the name, with the closest name there is |
| A value with no value, declared as `{}` and set nowhere | When the release, command, service or run starts | The name and where to set it |
| A value set for a name that nothing declares and no template uses | At the start of `muructl run` and `muructl serve`, and when a file is applied | The name, with the closest declared name |
| A `$` that begins no reference, or a reference a value does not take | When the project is read | The name, the value and the position |
| Values that refer to each other in a cycle | When the project is read | The names of the cycle, in order |

```
var broker has no value: set it with [vars] in muru.local.toml or --var broker=VALUE
var "queu" is set but nothing declares or uses it; did you mean "queue"?
```

Under the daemon a name in `[app.NAME.vars]` is refused only when no
release of the application declares or uses it. The daemon's own
`[vars]` are not checked this way.

### Seeing the values

`muructl run` and `muructl serve` print each named value when they
start, after the places:

```
var queue        shop-experiment
var workers_dir  /Users/me/Library/Application Support/muru/runs/shop-3f9a1c2e7b40/data/workers
```

`muructl run --print-config` and `muructl serve --print-config` show
each value and where it came from.

Under the daemon, `muructl release show` lists a release's values as a
start of it resolves them now, each with where it came from: the
project, `[app.NAME.vars]` or the daemon's `[vars]`. A value built from
others shows its template:

```console
$ muructl release show shop@r3
...
vars
  broker       "redis://node" (the daemon's [vars])
  error_queue  "shop-production-errors" (the project; the template ${var:queue}-errors)
  queue        "shop-production" ([app.shop.vars])
places and vars are what a start resolves now; a change reaches the processes started after it
```

A process that is running keeps the values it started with, so a value
changed since then reaches the processes started after the change. The
same list is shown by `muructl release show --json`, `muructl deploy
--dry-run` for the release it would create, `muructl debug inspect`
(under `muructl run` and `muructl serve` too, with the layer of the run
that set each) and `muructl deployment show --effective`. `muructl
apply --dry-run` and `muructl deployment diff` name the running
releases that take a change to `[app.NAME.vars]` when their processes
next start:

```console
$ muructl apply -f shop.toml --dry-run
muru: plan (nothing changed)
  set-vars        shop                     queue = "shop-staging"; shop@r3 takes it when its processes next start
```

## Command lines

Every argument of a command line Muru starts from configuration is a
template, with the references a template in `env` takes and one kind of
its own:

| Command line | Its own references |
| --- | --- |
| The `run` of a [declared command](commands.md) | `${input:NAME}`, the value of an input |
| The `command` of a [service](services.md), and what its `readiness` and `liveness` probe | `${service:index}` and `${service:run_dir}`, the instance's index and its own directory |
| The `command` of a [managed HTTP server](managed-servers.md) | `${server:bind}`, `${server:socket}`, `${server:port}` and `${server:index}`, the instance's address and index |

```toml
[tool.muru.services.thumbnailer]
command = ["thumbnailer", "--cache", "${place:data}/thumbs",
           "--origin", "https://${env:SITE_HOST}/media/"]
```

In an argument:

- `${place:NAME}` is a place's absolute path.

- `${var:NAME}` is a [named value](#named-values).

- `${app:NAME}` is what NAME says of [the
  application](#the-application-in-a-template).

- `${env:NAME}` is a variable of the environment the process starts
  with, the process's own `env` table included. The variables Muru sets
  for the one process, such as `PORT`, `MURU_SERVICE_INDEX` and
  `MURU_COMMAND`, are named by the references above and not by
  `${env:...}`.

- `$$` is a `$`, and any other `$` is refused. A variable of the shell
  in an argument of `sh -c` is written `$$NAME`:

  ```toml
  command = ["/bin/sh", "-c", "exec worker --name \"$$HOSTNAME\""]
  ```

- Braces are text: `{name}` is passed to the program as it is written.

- The first word, the program, follows the same rules.

A command line takes no secret. `${env:NAME}` where NAME is a secret is
refused, as is a secret input, and the message does not show the
value. A process that needs a secret reads it from its environment.

The form of each argument is checked when a release is created, when a
file is applied and when `muructl run`, `muructl serve` or `muructl
command run` reads the project. A variable that is not set and a place
with no directory are refused when the process is prepared, and it does
not start.

`muructl deploy --dry-run` lists every command line the release would
run, each as written with where it came from, and under it the line as
it resolves now. A reference only a start or a run gives a value is
left as written, with when it gets one, and a service whose instances'
lines differ has one line for each:

```console
$ muructl deploy shop /srv/shop/src --dry-run
...
  service worker, 2 instances ([tool.muru.services])
      command celery -A shop worker -Q ${var:queue} -n worker${service:index}@%h
      instance 0: celery -A shop worker -Q shop-production -n worker0@%h
      instance 1: celery -A shop worker -Q shop-production -n worker1@%h
  command export ([tool.muru.commands])
      run python export.py --day ${input:day} --out ${place:data}/exports/${input:day}.csv
      now python export.py --day ${input:day} --out /var/lib/muru/data/shop/exports/${input:day}.csv
          (${input:day} is given when the command runs)
```

A line that would be refused when its process is prepared says why: a
service's or a command's under it, as `would fail at start`, the deploy
going ahead, and a managed server's as a refusal of the deploy, since
its instances could not start:

```console
$ muructl deploy legacy /srv/legacy --server gunicorn --dry-run -- \
    gunicorn --workers '${env:WEB_CONCURRENCY}' --bind '${server:bind}' legacy.wsgi:application
...
  server command gunicorn --workers ${env:WEB_CONCURRENCY} --bind ${server:bind} legacy.wsgi:application (deploy flags)
      now gunicorn --workers 4 --bind ${server:bind} legacy.wsgi:application
          (${server:bind} is each instance's socket, given at start)
```

`muructl command list`, `muructl service status` and `muructl release
show` print a command line as it is written. The process is started
with the references replaced.

The command of an [exec secret store](secrets.md), in the daemon's
file, takes `${store:key}` and `$$` and no other reference.

## Seeing the values

`muructl deploy --dry-run` lists each variable the release declares
with the table it comes from. A template is shown as written, with the
value it has now:

```console
$ muructl deploy shop /srv/shop/src --dry-run
...
  env SITE_HOST ([tool.muru.env])
  env MODEL_CACHE = the template ${place:models}/cache ([tool.muru.env])
      now /srv/models/cache
```

`muructl debug inspect` shows the value each variable has in a running
worker.

`muructl run --print-config` and `muructl serve --print-config` show
`clean_env` and `pass_env`, each with where it came from.
