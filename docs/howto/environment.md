# Environment variables

A project gives its processes variables in an `env` table. A value is
text, a [secret](secrets.md), the path of a [place](places.md), or a
template built from places and other variables:

```toml
[tool.muru.env]
SITE_HOST = "shop.example.com"
API_KEY = { secret = { store = "vault", key = "shop/api-key" } }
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

- A variable the process inherits. Under the daemon that is the base
  and what `pass_env` names (see [the daemon](daemon.md#what-a-releases-environment-holds));
  under `muructl run` and `muructl serve` it is the environment muructl
  was started with.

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
