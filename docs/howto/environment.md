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
Nothing in it is expanded: `"$HOME/x"` is those eight characters. The
same holds for `--env NAME=VALUE` and for each line of a run's `.env`
file.

## Templates

A value written as a table with `template` is built when the process
starts:

| In the template | Becomes |
| --- | --- |
| `${place:NAME}` | The absolute path of the place NAME |
| `${place:NAME:SUBDIR}` | The absolute path of SUBDIR in the place NAME |
| `${env:NAME}` | The value of the variable NAME |
| `$$` | A `$` |

Any other `$` in a template is refused, and the message says where it
is.

A place is one the project declares in `[tool.muru.places]` or one Muru
provides: `data`, `media`, `uploads`, `static` and `source`.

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

A template in a service's `env` may also use the service's `{index}`
and `{run_dir}`, as its text values may.

A template in a command's `env` may also use the command's inputs as
`{name}`, as its text values may:

```toml
[tool.muru.commands.export]
run = ["python", "export.py"]
inputs.day = { required = true }

[tool.muru.commands.export.env]
EXPORT_FILE = { template = "${place:data:exports}/{day}.csv" }
```

An input is filled in the text written in the template. What a
reference stands for is used as it is, so a brace in a place's path or
in another variable's value is a brace. `${env:NAME}` in a command's
template is a variable of the release's environment or another variable
of the command's own table.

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
| A `$` that begins no reference, `${` with no `}`, a reference that is neither `place:` nor `env:` | The variable, the template and the position |
| A place that is neither declared nor Muru's | The variable and the place |
| A reference to a variable whose value is a secret, and `${secret:...}` | The variable and the reference |
| Templates that refer to each other in a cycle | The variables of the cycle, in order |

A reference to a variable that is not set is refused when the
environment is built: the release, command, service or run does not
start, and the message names the variable, the template and the
reference. A variable set to nothing is set.

A secret is not part of a template. A value that needs one inside it,
such as a database URL with a password, is kept whole as one secret.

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
