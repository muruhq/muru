# In a container

`muructl serve` runs one application as the container's main process: the
edge, the controller, the host and its workers, with nothing kept between
starts. In a Dockerfile it is one line:

```dockerfile
CMD ["muructl", "serve", "shop.wsgi:application"]
```

The application is served on port 8080 of every interface, and the
probes and metrics on port 9090. Reload is off, error pages carry no
tracebacks, the request body limit is 10 MB, and nothing is installed or
built when the container starts.

## An image

The image holds `muructl`, the application's environment and the runtime
library, all added when the image is built:

```dockerfile
FROM python:3.13-slim AS build
COPY --from=ghcr.io/astral-sh/uv:latest /uv /usr/local/bin/uv
RUN UV_TOOL_BIN_DIR=/usr/local/bin uv tool install muructl
WORKDIR /app
COPY pyproject.toml uv.lock ./
RUN muructl build --deployment --deps-only --no-runtime --target /app/.venv
COPY . .
RUN muructl build --deployment --target /app/.venv --runtime-dir /opt/muru

FROM python:3.13-slim
COPY --from=build /usr/local/bin/muructl /usr/local/bin/muructl
COPY --from=build /app /app
COPY --from=build /opt/muru /opt/muru
WORKDIR /app
RUN useradd --uid 10001 app && install -d -o 10001 -g 0 -m 0770 /run/muru
USER 10001
EXPOSE 8080 9090
CMD ["muructl", "serve"]
```

`uv tool install` installs `muructl` from PyPI into an environment of its
own and links the command into `/usr/local/bin`. It needs no pip, picks
the build for the base's C library, glibc or musl, and fetches a Python
for the tool's environment when the base has none. `muructl` is a single
executable, so the second stage copies the binary alone, and
`COPY --from` copies the file the link points to. `uv tool install
muructl==1.0.0` pins a version; the runtime library the build fetches
is always the one matching `muructl`'s version.

`/run/muru` is where `muructl serve` writes at run time, and only root
can create it, so the image makes it for the application's user, and
for group 0, under which OpenShift runs an arbitrary user ID. With a
read-only root filesystem, a volume mounted there takes its place
([files it writes](#files-it-writes)).

`muructl serve` never reads `muru.local.toml`, which holds one
machine's settings for `muructl run`. `COPY . .` copies one that is in
the checkout into the image, so list it in `.dockerignore`; `muructl
serve` warns at start when the project has one:

```
muru: warning: /app/muru.local.toml is not read by muructl serve; it holds one machine's settings for muructl run, so keep it out of the image
```

Started outside a container, `muructl serve` warns that it is made for
one, and runs:

```
muru: warning: muructl serve is not running in a container, which is what it is for; use muructl run for development and the daemon to serve on a machine
```

The two `muructl build` steps install from `uv.lock` without resolving
anything:

- The first installs the dependencies alone, from `pyproject.toml` and
  `uv.lock`, before the source is copied in, so the layer is reused for
  as long as the dependencies stay the same. `--no-runtime` leaves the
  runtime library to the second step.

- The second installs the project itself into the same environment,
  compiles its bytecode, unpacks the runtime library matching muructl's
  version and the environment's interpreter into `/opt/muru`, which the
  second stage copies, and records the build in
  `/app/.venv/muru.build.toml`.

A `.dockerignore` beside the Dockerfile keeps what the build makes, and
what it does not need, out of the copy of the source:

```
.venv
.git
__pycache__
*.pyc
muru.local.toml
```

`.venv` matters most: without it, a virtual environment on the machine
running the build is copied over the one the image built.

With no argument, `muructl serve` finds the application the way
`muructl run .` does, from the `[tool.muru]` table of the project in the
working directory, or in `--chdir`. Its interpreter is the first of:

1. the `python` setting;
2. the virtual environment `VIRTUAL_ENV` names;
3. `/app/.venv/bin/python`;
4. `python3` on the `PATH`.

The runtime library is the environment's own `muru` when it matches
muructl's version, or else the directory `muructl build --runtime-dir`
filled, which the environment's build record names, or `/opt/muru` when
there is no record.

### What muructl build runs

`muructl build` runs `uv sync` and prints the command it runs. The two
steps above run these, with `UV_PROJECT_ENVIRONMENT=/app/.venv`:

```
uv sync --frozen --no-dev --no-build --compile-bytecode --no-install-project
uv sync --frozen --no-dev --no-build --compile-bytecode
```

| Option | From |
| --- | --- |
| `--frozen` | always: the environment is installed from `uv.lock` as it is, never resolved |
| `--no-dev` | `--deployment`: the dev group is left out |
| `--no-build` | `--deployment`, unless `source_builds = true`: no package is built from an sdist; the project itself still is |
| `--compile-bytecode` | `--deployment`, unless `compile_bytecode = false` |
| `--no-install-project` | `--deps-only` |
| `--no-editable` | `--deployment` with a `--target` outside the project directory |
| `--extra`, `--group` | the `extras` and `groups` of `[tool.muru.build]`, and the `--extra` and `--group` flags |
| `--python` | the `python` setting of `[tool.muru]`, or the `--python` flag |

Around `uv sync` it adds four things:

- it stops before running uv when the project has no `uv.lock`;

- it probes the interpreter of the environment it built, and stops if
  Muru does not support it;

- it fetches the runtime library for that interpreter, with its
  published hash checked, and unpacks it into `--runtime-dir`;

- it records the build in `muru.build.toml` at the top of the
  environment, beside `pyvenv.cfg`, unless it was given `--deps-only`.

The record holds what was built and nothing to configure:

```toml
# Written by muructl build; read by muructl. Not a settings file.
kind = "deployment"
muructl = "1.0.0"
lock = "sha256:3f9a2c41d0b7e6a5f4c3b2a1908f7e6d5c4b3a291807f6e5d4c3b2a1908f7e6d"
runtime_dir = "/opt/muru"
```

`kind` is `deployment` for a build with `--deployment` and
`development` otherwise, `lock` is the SHA-256 of the `uv.lock` it was
built from, and `runtime_dir` is where `--runtime-dir` put the runtime
library. `muructl serve` and the project's
[commands](commands.md#the-places-of-a-command-muructl-runs-itself) read
it: serve takes the runtime library from `runtime_dir`, and a command
run in the image with no serve up takes `muructl serve`'s places when
`kind` is `deployment`.

The daemon runs the same build for a release, so the environment in an
image is the one a release on a server gets.

uv runs in the project directory with `muructl`'s environment, so
everything that configures `uv sync` typed by hand configures it here:
the `[tool.uv]` table of `pyproject.toml`, a `uv.toml` beside it, and
`UV_` environment variables. A private package index, for one, is set
in the project, and its credentials come from the environment uv reads
them from:

```toml
[[tool.uv.index]]
name = "internal"
url = "https://pypi.internal.example.com/simple"
```

```dockerfile
RUN --mount=type=secret,id=index,env=UV_INDEX_INTERNAL_PASSWORD \
    UV_INDEX_INTERNAL_USERNAME=build \
    muructl build --deployment --deps-only --no-runtime --target /app/.venv
```

The password is passed to the build as a secret, which stays out of the
image: `docker build --secret id=index,env=INDEX_PASSWORD .`. The
runtime library still comes from PyPI, whatever index the project names;
a build with no access to PyPI gives it a directory of wheels in
`MURU_WHEEL_DIR`.

### With uv alone

For a `uv sync` option that has no setting, the build stage runs uv
itself, and `muructl runtime install` adds the runtime library for the
environment's interpreter:

```dockerfile
FROM python:3.13-slim AS build
COPY --from=ghcr.io/astral-sh/uv:latest /uv /usr/local/bin/uv
RUN UV_TOOL_BIN_DIR=/usr/local/bin uv tool install muructl
ENV UV_PROJECT_ENVIRONMENT=/app/.venv
WORKDIR /app
COPY pyproject.toml uv.lock ./
RUN uv sync --frozen --no-dev --no-build --compile-bytecode --no-install-project
COPY . .
RUN uv sync --frozen --no-dev --no-build --compile-bytecode
RUN muructl runtime install --python /app/.venv/bin/python --target /opt/muru
```

The second stage is the same as above. `muructl runtime install` probes
the interpreter and fetches the library as `muructl build` does, from
PyPI, or from a directory of wheels given with `--wheel-dir` (or
`MURU_WHEEL_DIR`). It works the same for an environment pip or Poetry
made. An environment built this way has no build record, so a command
run in the image with no serve up takes `muructl run`'s places unless
the image sets `MURU_COMMAND_AS`:

```dockerfile
ENV MURU_COMMAND_AS=serve
```

## Nothing installed at start

`muructl serve` never builds an environment, installs an interpreter or
fetches the runtime library, and anything it runs has `UV_OFFLINE=1` and
`UV_PYTHON_DOWNLOADS=never` set. A missing interpreter, package or
runtime library stops the start with a message naming it and the build
step that provides it:

```
muru: error: no runtime library for /app/.venv/bin/python (cp313): build the image with muructl build --runtime-dir /opt/muru, or add muru 1.0.0 to the environment
```

## Settings

Every setting is a flag. The same setting can come from five other
places, each taking precedence over the one before:

1. the project's `[tool.muru]` table, as for a deployment;
2. its `[tool.muru.serve]` table (`[serve]` at the top level of a
   `muru.toml`), whose keys are the flags in snake case, without
   `--chdir`, `--config`, `--print-config`, `--label`, `--python`,
   `--run-dir` and `--runtime-dir`;
3. [`muru.serve.toml`](#the-images-settings) in the project directory,
   when there is one: the settings of the image;
4. the [serve file](#the-serve-file) that `--config` or
   `MURU_SERVE_CONFIG` names, when one is named: the settings of one
   deployment;
5. an environment variable per flag, `MURU_SERVE_` and the flag's name in
   upper snake case: `MURU_SERVE_LISTEN` for `--listen`,
   `MURU_SERVE_PROCESSES` for `--processes`.

A flag takes precedence over all of them. An environment variable holds
a list separated by commas. So an image sets its defaults in the project
or in its command, and a deployment changes one setting with an
environment variable:

```toml
[tool.muru.serve]
processes = 4
access_log_exclude = ["path:/static"]
```

```
docker run -e MURU_SERVE_PROCESSES=8 registry.example.com/shop
```

A setting that is a list combines with the same setting of the level
below it in one of three ways:

| Setting | How a level combines with the one below |
| --- | --- |
| `timeout`, `memory` | By name. `MURU_SERVE_TIMEOUT=hard=60s` changes the `hard` timeout and keeps the others |
| Static entries | By path prefix. An entry takes the place of the entry with the same prefix, or is added |
| `pass_env`, `access_log_exclude` | `muru.serve.toml` and the serve file each add to the list below. A variable or a flag gives the whole list |
| `trusted_proxy`, `services` | The list takes the place of the one below |

`muructl serve --print-config` prints the settings it would use, each
with where it came from, and exits. The output has the shape of the
project's file, the application's settings and then a `[serve]` table:

```text
$ MURU_SERVE_PROCESSES=8 muructl serve --print-config
# The settings this muructl serve would use, and where each came from.
# The project's settings are read from /app/pyproject.toml.

entrypoint = "shop.wsgi:application"    # [tool.muru] in /app/pyproject.toml
processes = 8                           # MURU_SERVE_PROCESSES
threads = 4                             # default
...

[serve]
listen = "0.0.0.0:8080"                 # default
access_log_exclude = ["path:/static"]   # [tool.muru.serve] in /app/pyproject.toml
...

# The interpreter is Python 3.13.2 (cp313) at /app/.venv/bin/python (from the image's /app/.venv).
# The run directory is /run/muru (default).
# The runtime directory is /opt/muru (the build record /app/.venv/muru.build.toml).
```

The interpreter is found as a start would find it, and one serve could
not use is refused here as the start would refuse it.

A relative path serve reads for the project, such as `data_dir` or
`static_dir`, is shown as the absolute path it names, and a relative
`media_dir` or `uploads_dir` as the directory in the data directory.

The interpreter and the run and runtime directories are set where the
container is started, with `--python`, `--run-dir` and `--runtime-dir`
or `MURU_SERVE_PYTHON`, `MURU_SERVE_RUN_DIR` and
`MURU_SERVE_RUNTIME_DIR`, and are not keys of the serve table. The lines
after the table say which interpreter and directory each is and what
named it. The version of Python a project needs is `python` in its
`[tool.muru]` table.

With `muru.serve.toml` or a serve file, the report names each after the
project's file, in the order they are read, and names it as the source
of each setting it sets. When a level above the
project's `[[tool.muru.static]]` gives a static entry, a line names
each entry in force and where it was written:

```text
# The project's settings are read from /app/pyproject.toml.
# The settings of /etc/shop/serve.toml are read over them.
...
processes = 4                           # [serve] in /etc/shop/serve.toml
...
# static /assets/ serves /srv/assets ([[static]] in /etc/shop/serve.toml).
```

The `[run]` table is `muructl run`'s and is not read here, so a setting
both commands have, such as `access_log` or `timestamps`, is set again under
`[serve]`.

### A clean environment

`muructl serve` gives the application the container's whole
environment, with what the project declares in `[tool.muru.env]` and
what Muru sets over it. An image that sets `clean_env` starts the
application from a clean environment instead, and `pass_env` lists the
variables of the container it is given:

```toml
[tool.muru.serve]
clean_env = true
pass_env = ["DATABASE_URL", "SENTRY_DSN", "AWS_*"]
```

The application's host and workers, the project's commands and its
services then start with `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`,
every variable that begins `LC_`, `TZ` and `TMPDIR`, the variables
`pass_env` names, what the project declares and what Muru sets. A name
ending in `*` stands for every variable that begins with it. A name
that begins `MURU_`, and `*` alone, are refused at start, and a name
the container does not hold passes nothing.

| Setting | Flag | Variable |
| --- | --- | --- |
| `clean_env` | `--clean-env` | `MURU_SERVE_CLEAN_ENV`, `true` or `false` |
| `pass_env` | `--pass-env NAME`, which may be repeated | `MURU_SERVE_PASS_ENV`, the names separated by commas |

```
docker run -e MURU_SERVE_CLEAN_ENV=true -e MURU_SERVE_PASS_ENV='DATABASE_URL,AWS_*' -e DATABASE_URL=postgres://db/shop registry.example.com/shop
```

Both are off unless set. `pass_env` without `clean_env` changes
nothing, and `muructl serve --print-config` says the list is not
applied. `muructl serve` reads its own `MURU_SERVE_*` settings from
the container's environment either way, and says at start that the
environment is clean and how many variables were passed.

A deployment that fills the container's environment for the
application, with `envFrom` on Kubernetes or `environment` in a Compose
file, leaves `clean_env` off: every variable it sets then reaches the
application with no list to keep in step.

`muructl command run` and `muructl exec` in the container run through
`muructl serve` and start with what it gives the application. Run in
an image `muructl build --deployment` made, with no serve up, they take
the same settings as `muructl serve`, from the serve table,
`muru.serve.toml`, the serve file and the variables.

### The image's settings

`muru.serve.toml` in the project directory holds the settings of the
image: where its volumes are mounted, and what is true of every
container started from it. It is committed beside the `Dockerfile`, and
`muructl serve` reads it with no flag or variable:

```toml
# muru.serve.toml
[serve]
data_dir = "/data"
processes = 4

[places]
datasets = "/datasets"

[vars]
queue = "shop"
```

It has the [serve file's](#the-serve-file) format, with every part that
file has. It is read over the project's `[tool.muru.serve]` table and
under the serve file a deployment names, so a deployment still changes
one setting of the image with a mounted file, a variable or a flag. An
absolute path in it is a path in the image; a relative one is taken
from the project directory.

The three files hold what three people know:

| File | Holds | Paths |
| --- | --- | --- |
| `[tool.muru.serve]` in the project's file | What is true of the application in any image | In the project |
| `muru.serve.toml` | The image's layout and defaults | In the project, or absolute |
| The serve file `--config` names | One deployment's settings | In the project, or absolute |

### The serve file

`--config FILE`, or `MURU_SERVE_CONFIG`, names a file of the settings of
one deployment. It is read over the project's settings: a key it sets
takes precedence over the project's, and a key it leaves out is the
project's. A deployment mounts one to change settings without building
an image:

```toml
# /etc/shop/serve.toml, mounted from a ConfigMap
[serve]
processes = 4
trusted_proxy = ["10.0.0.0/8"]
timeout = ["hard=60s"]

[serve.limits]
max_body_size = "500MB"
request_deadline = "20m"

[places]
reports = "/srv/reports"

[vars]
queue = "shop-production"

[[static]]
path = "/assets/"
dir = "/srv/assets"
cache = { max_age = "1y", immutable = true }
```

```
muructl serve --config /etc/shop/serve.toml
```

The file is read only when the flag or the variable names it, over
`muru.serve.toml` when the project has one. It holds:

| Part | Holds |
| --- | --- |
| `[serve]` | The keys of `[tool.muru.serve]`, each over the project's |
| `[serve.limits]` | The operator's [caps](timeouts.md#the-operators-caps) on what the application asks for a request: `max_body_size`, `queue_timeout`, `request_deadline`, `body_idle_timeout`, `response_idle_timeout` and `websocket_max_message_size` |
| `[places]`, `[vars]` | Where the project's [named places](places.md) are and what its [named values](environment.md#named-values) are, by name, over `[tool.muru.serve.places]` and `[tool.muru.serve.vars]`. A place may be an absolute path |
| `[[static]]` | Static entries with every key of [`[[tool.muru.static]]`](static-files.md), each in place of the project's entry with the same path prefix, or added. A `dir` may be an absolute path |
| `[[client_class]]` | [Client classes](client-classes.md#under-muructl-serve), tried before the project's own, each in place of a class of the same name below it. Those of the serve file come before those of `muru.serve.toml`. A list file is taken from the directory of the file that names it and read again when it changes |
| `[[request_filter]]` | [Request filters](request-filters.md#where-filters-are-defined), which `access_log` and `access_log_exclude` can name. One of the serve file takes the place of one of its name in `muru.serve.toml` |
| `[[instrumentation]]` | [Instrumentation modules](instrumentation.md), which come before the project's |
| `tracing`, `lazy_imports`, `import_report` | Each in place of the project's |

Any other key is refused, with a message saying where it belongs. The
application's own tables, such as mounts, worker groups and commands,
stay in the project's file. A variable is set on the container, and
named in `pass_env` when `clean_env` is on. `--chdir`, `--config`,
`--print-config`, `--label`, `--python`, `--run-dir` and `--runtime-dir`
are given as flags or variables.

A relative path in the file is taken from the project directory. An
environment variable or a flag still changes one setting over the file.
The keys are listed in the [serve file
reference](../reference/configuration/serve.md).

`muructl status` in the container lists the [caps in
force](timeouts.md#the-caps-in-force), each with what set it: the flag,
the variable, or `[serve.limits]` with the file it is in, and `built-in`
for a cap nothing set. With `--json` that is each cap's `from`.

```console
$ muructl status
...
caps     max_body_size 20MB (--max-body-size), queue_timeout 10s (MURU_SERVE_TIMEOUT), request_deadline 90s ([serve.limits] in /etc/shop/serve.toml), body_idle_timeout 5m (built-in), response_idle_timeout 5m (built-in), websocket_max_message_size 64MB (built-in)
```

| Flag | Default | Effect |
| --- | --- | --- |
| `ENTRYPOINT` or `PATH` | the working directory | a `module:callable`, or the project directory |
| `--chdir DIR` | | the directory to find the project in |
| `--config FILE` | | the [serve file](#the-serve-file), read over the project's settings |
| `--listen ADDRESS` | `0.0.0.0:8080` | where the application is served: `IP:PORT`, or `unix:/PATH` for [a proxy in the same pod](#a-proxy-in-the-same-pod) |
| `--listen-group GROUP` | the group of the socket's directory | the group of the Unix socket `--listen` names |
| `--listen-mode MODE` | `0660` | the mode of the Unix socket `--listen` names, in octal |
| `--admin-listen ADDRESS` | `0.0.0.0:9090` | where the probes and metrics are served, or `off` |
| `--admin-status` | off | serve `/status` on the admin port too |
| `--min-ready N` | 1 | the workers ready in each required [group](#worker-groups-and-mounts) for `/readyz` to pass |
| `--processes N` | 1 | worker processes in the default group; see [container limits](#container-limits) |
| `--threads N` | 4 | threads per WSGI worker |
| `--python PATH` | as above | the interpreter; no key in the serve table |
| `--access-log FILTERS` | `all` | which requests the access log writes, as a list of [request filters](request-filters.md) such as `errors,slow`, or `none` |
| `--access-log-exclude FILTERS` | | the request filters whose requests it leaves out, such as `path:/healthz`, repeatable |
| `--access-log-query WHAT` | `keep` | what the access log keeps of each [query string](logging.md#the-query-string): `keep`, `mask` or `drop` |
| `--log-format FORMAT` | `text` | `text`, or `json` for a log collector |
| `--timestamps` | off | the full UTC time in front of every line |
| `--run-dir DIR` | `/run/muru` | where everything written at run time goes (also `MURU_RUN_DIR`); no key in the serve table |
| `--runtime-dir DIR` | the build record's `runtime_dir`, else `/opt/muru` | where the image holds the runtime library; no key in the serve table |
| `--spool-quota SIZE` | 1GB | the most request bodies spooled to disk at once |
| `--max-body-size SIZE` | 100MB | the largest request body the application may ask for: a cap, also `MURU_SERVE_MAX_BODY_SIZE` and `max_body_size` in `[serve.limits]` |
| `--max-queued-requests N` | 500 | how many [requests may wait](timeouts.md#how-many-requests-may-wait) for a worker at once, 0 for no limit; one more is answered 503 at once |
| `--websocket-max-message-size SIZE` | 64MB | the largest [WebSocket message](asgi.md#websockets) the application may ask for a client to send: a cap, also `MURU_SERVE_WEBSOCKET_MAX_MESSAGE_SIZE` and `websocket_max_message_size` in `[serve.limits]` |
| `--timeout NAME=DURATION` | | a timeout by name, repeatable, also `MURU_SERVE_TIMEOUT`: `queue`, `deadline`, `body_idle` and `response_idle` are caps on what the application asks, as the keys of `[serve.limits]` are, and the others are values |
| `--shutdown-delay DURATION` | `0s` | how long the listener keeps accepting after SIGTERM; see [stopping](#stopping) |
| `--shutdown-budget DURATION` | `8s` | how long the whole stop may take, the delay included |
| `--trusted-proxy ADDRESS` | loopback peers' headers | a proxy whose forwarding headers are applied: an address, a CIDR range, or `loopback`, `private` or `unix`, repeatable; see [behind a proxy](behind-a-proxy.md) |

`--interface`, `--factory`, `--sync-threads`, `--loop`, `--concurrency`,
`--preload`, `--hooks`, `--max-requests`,
`--max-lifetime`, `--max-surge`, `--max-unavailable`, `--memory`, the
connection limits, `--static`, `--no-compression` and
`--no-request-cpu` work as they do for [`muructl run`](run-settings.md).

## The application's name

The application is named after `app` in `[tool.muru]` when it is set,
else after `[project] name` in `pyproject.toml` when there is one, with
underscores and dots as hyphens, else after the entrypoint's top-level
module with underscores as hyphens. `--name`, or
`MURU_SERVE_NAME`, sets it. `muructl status`, the `app` label on the
[metrics](metrics.md) and the `app` field of the logs use it, and
`muructl run` names an application the same way.

A [template](environment.md#the-application-in-a-template) of the
project refers to the application as `${app:name}`, and to the commit
the image was built from as `${app:revision}`. `muructl serve` takes
the commit from `--metadata commit=COMMIT` or the
`MURU_SERVE_METADATA_COMMIT` variable, which an image build sets:

```dockerfile
ARG COMMIT
ENV MURU_SERVE_METADATA_COMMIT=$COMMIT
```

```
docker build --build-arg COMMIT="$(git rev-parse HEAD)" -t registry.example.com/shop .
```

With neither, `${app:revision}` is empty, and the start says so when a
template names it.

## Container limits

On Linux with cgroup v2, `muructl serve` reads the container's limits
from its own cgroup: the CPU quota in `cpu.max`, the CPUs it may run on
in `cpuset.cpus.effective`, and the memory limit in `memory.max`. They
size nothing. The worker count is `--processes`, 1 unless it is set, and
each [group's](#worker-groups-and-mounts) own, and a worker has a hard
memory limit only when one is set with `--memory hard_limit=...`. The
limits are used to:

- say at start how the configuration compares with them, with a warning
  when it does not fit;
- replace the largest worker when the container runs short of memory,
  with the memory guard below;
- decide whether a worker replaced for memory stops before its
  replacement starts;
- report a worker the kernel killed for memory;
- show what is used and what is left, in `muructl status` and `/status`;
- show how often the CPU quota stopped the container.

On macOS, and in a container with no limits, there is nothing to read,
and none of this applies.

### Where the memory goes

Everything in the container counts against `memory.max`:

```
memory.max
├── headroom: 10% of the limit, at least 128MB, for muructl, the edge and the page cache
├── the host: the interpreter and the application it imported, counted once
├── each worker's own memory
└── files on memory-backed mounts: spooled request bodies, and /tmp on a tmpfs
```

Each worker is forked from the host once the application has been
imported, so at first it shares all of the host's memory and adds only
what it allocates itself. A worker's memory is measured as its unique
set size (`uss`, the [memory policy's](memory.md#what-is-measured)
default), which counts only its own pages, so what the host holds is
counted once, under the host.

The sharing wears away as the worker runs. CPython keeps a reference
count in every object and writes to it whenever the object is used, and
the first write to a shared page gives the worker its own copy of that
page. Over hours a worker's own memory climbs towards the size of what
the host holds, even if the application never changes that memory.
Muru calls `gc.freeze()` before each fork, which stops the garbage
collector's writes, but not the reference counts'. So plan for each
worker to end up holding a copy of the host's memory, as well as what it
allocates itself.

Requests that wait for a worker take their memory from the headroom, about
44 KB each and up to three times that in an overload, when they come and go
quickly. At most 500 wait at once by default, [and one more is answered
503](timeouts.md#how-many-requests-may-wait). In an overload of a minute that
took muructl and the edge from 27 MB to 90 MB, which is within the headroom
of the smallest container. 1,000 took them to 130 MB, which is not, and the
memory guard would then replace workers for memory that the edge holds.

An application that is sent larger bursts and answers them quickly can let
more wait, in a container with the memory for it:

```
docker run --memory 2g -e MURU_SERVE_MAX_QUEUED_REQUESTS=1000 registry.example.com/shop
```

### The memory guard

At every memory check, every `check_interval` (5 seconds by default),
muructl reads what is left under `memory.max`, counting inactive file
pages as free, since the kernel reclaims those first. When less than the
headroom is left, it replaces the largest worker, by the memory policy's
`measure`, through the usual drain, so no request is lost:

- **One worker at a time.** The next worker is chosen once the one being
  replaced has gone and its replacement is ready. A worker being replaced
  for its own memory limits counts as that one, so the guard chooses
  none while it is.
- **Only when it helps.** When the workers' own memory, added up, is less
  than the shortfall at two checks in a row, replacing workers cannot
  bring the container back: muructl logs a warning that says what holds
  the memory, the host or the memory outside the workers and the host
  (muructl, the edge, the page cache and files on memory-backed mounts),
  and replaces a worker only once the workers' reports show they hold
  enough. When a replacement leaves no more room than there was before
  it, it replaces no more workers until the container has been back
  above the headroom. It warns again only after that.
- **Managed servers and services.** The guard counts what each managed
  server instance and service instance holds, the proportional set size
  of its process group, among what holds the container's memory, and
  acts on the largest holder of either kind: a worker is replaced, and
  an instance is stopped as one over its hard limit is, then started
  again by its restart policy, with a `server.memory_stopped` or
  `service.memory_stopped` event that says the container was short. A
  managed server release's only instance in service is stopped last,
  once nothing else would bring the container back.
- **Reported.** A worker the guard replaces is a `worker.recycled` event
  that says the container was short of memory, counted in
  `muru_worker_recycles_total` with the reason `container_memory`, apart
  from a worker over its own limit, whose reason is `memory`.

The headroom is also how far the workers may grow, together, between
two checks before the kernel acts. A workload that grows faster than
that sets a shorter interval with `--memory check_interval=1s`.

### With a hard limit

A `hard_limit` is the user's own limit on one worker, set with `--memory
hard_limit=...` or in a group's `memory` table, and it is checked as the
[memory policy](memory.md) describes. Both apply: the hard limit to a
worker that grows too large on its own, and the guard to workers that
together use more than the container has.

| Container memory limit | `hard_limit` | A worker is replaced for its size |
| --- | --- | --- |
| none | not set | only by the soft limit, when one is set |
| none | set | by its hard limit |
| `memory.max` | not set | by the guard, when the container is short of memory |
| `memory.max` | set | by its hard limit, or by the guard when the workers together leave the container short |

A soft limit applies in every case when it is set. With a `memory.max`,
the kernel's out-of-memory killer remains the last resort.

### Replacing a worker near the limit

A worker replaced for memory, by the guard or by its own limits,
normally stays until its replacement is ready. When less is left under
`memory.max` than the worker's current size, by the policy's measure, it
leaves routing and stops first, and its replacement is forked once it
has gone. The requests it holds finish, and for that moment the
container has one worker fewer.

The last worker of a group in routing is never stopped first while
another worker of the group is out of routing, being replaced or
starting: its replacement waits until that worker is back. A worker
over its hard limit normally leaves routing as soon as it is replaced,
but as its group's last in routing it serves until its successor is
ready.

While a group has no worker in routing, as with a single worker that
stops first, requests wait for the replacement up to the
[queue timeout](timeouts.md), and are answered 503 with the reason
`cold_start_timeout` if none is ready by then.

A worker the kernel kills anyway is reported as a `worker.oom_killed`
event and counted once in `muru_worker_exits_total` with the reason
`oom_killed`, whatever it was doing, including being replaced, and the
host starts another.

### An example

A container with 2 CPUs and 1GB of memory runs two workers of an
application that holds 250MB once it has been imported:

```
docker run --cpus 2 --memory 1g -e MURU_SERVE_PROCESSES=2 registry.example.com/shop
```

It starts with these lines:

```
muru: container limits: 2 CPUs from cpu.max 200000 100000, memory.max 1.0GB with 128MB of headroom
muru: the host holds 250MB once the application is imported
```

The guard acts once more than 896MB is used, the limit less the
headroom. Just after start the container uses about 320MB: the host's
250MB, about 15MB of each worker's own, and about 40MB for muructl and
the edge. Over the following hours the workers' copies grow. When
worker 0 has 330MB of its own and worker 1 has 280MB, the container uses
900MB, so 124MB is left, less than the headroom. The guard replaces
worker 0, the larger, and its event says:

```
worker 0 (pid 52) replaced by pid 61: the container was short of memory, 124MB left under memory.max 1.0GB, less than the headroom of 128MB; it was the largest worker, uss 330MB
```

Since 124MB is less than worker 0's 330MB, worker 0 stops first, while
worker 1 serves, and its replacement starts at about 15MB, which leaves
about 440MB.

The same application with three workers would start with a warning,
since three full copies of the host's 250MB, with the host and the
headroom, come to more than 1GB:

```
muru: warning: the host holds 250MB, and 3 workers that each come to copy it need 1.1GB with the headroom, more than memory.max 1.0GB; 2 workers fit; see https://docs.muruhq.dev/en/latest/howto/containers.html#container-limits
```

The workers start, but as their copies grow the guard, or a hard limit,
keeps replacing them. An application that holds a lot once imported
runs fewer workers, with more threads in each, since a worker's threads
share one copy, or is given more memory.

### What is said at start

muructl starts as configured, and says how that compares with the limits,
with a link to this page. The workers are those of every group, a group
with a [scaling policy](#scaling-inside-the-container) at its
`max_workers`. More of them than the CPU quota, rounded up, is information:

```
muru: 4 workers share the 1 CPU cpu.max allows: this shortens response times while the node has idle CPUs, and lowers the most requests a second it can answer; see https://docs.muruhq.dev/en/latest/howto/containers.html#more-workers-than-cpus
```

Each of these is a warning:

- **Workers over the CPUs there are.** When the container has a CPU quota,
  may run on no more CPUs than that, and has more workers: `muru: warning:
  6 workers over 3 groups is more than the 2 CPUs cpuset.cpus.effective
  allows`.
- **A preload that would not fit when copied.** When what the host holds
  once the application is imported, times the workers plus one, plus the
  headroom, is more than `memory.max`, as in the example above. The
  warning says how many workers would fit.
- **Hard limits over the limit.** When a group's `hard_limit`, times its
  workers, added up over the groups, is more than `memory.max`.
- **Request bodies in memory.** When the run directory is on a
  memory-backed filesystem, as below.

### A CPU quota that stops the container

A container with a CPU limit may use that much CPU time in each
enforcement period, 100 ms unless the runtime sets another. Once it
has, the kernel stops every process in it until the next period: the
workers mid-request, and muructl with them. A request that was running
takes that much longer, and so does one that was queued, waiting for
the GIL or waiting for an event loop.

The kernel counts this in the cgroup's `cpu.stat`, and muructl reads
it with the limits. `muructl status` shows the share of the last
minute's periods in which the container was stopped, beside the quota:

```
cpu      2 CPUs from cpu.max, throttled in 32% of the last minute's periods
```

The metrics carry the counters themselves, as
`muru_cgroup_cpu_periods_total`,
`muru_cgroup_cpu_throttled_periods_total`,
`muru_cgroup_cpu_throttled_seconds_total` and
`muru_cgroup_cpu_usage_seconds_total`. [`muructl doctor`](doctor.md#a-cpu-quota-that-stops-the-daemon)
warns when more than 5% of the last minute's periods were throttled,
and [`muructl scale status`](#scaling-inside-the-container) gives
`throttled by the cgroup's CPU quota` as a group's diagnosis.

The answer is a higher CPU limit, or less work. For a container that is
stopped in many of its periods more workers are no answer: they share the
quota, and use it up sooner in each period. Below the limit they can
shorten response times, as the next section says.

### More workers than CPUs

A CPU limit is an amount of time and not a number of CPUs. A container
limited to 1 CPU has 100 ms of CPU time in each period of 100 ms, and may
use it on several of the node's CPUs at once. When requests arrive
together, four workers can run four of them side by side and finish before
the quota is used, where one worker runs Python for one request at a time.
Whether more workers than the limit help depends on the load:

| The container | More workers than the limit |
| --- | --- |
| is below its limit, and its requests are short beside the 100 ms period | shorten response times, often by a great deal |
| is below its limit, and each request uses a large part of a period | shorten the median, and do little for the slowest requests |
| uses all its limit allows | lower the requests a second it can answer, and are stopped in more periods |

As an example, with a limit of 1 CPU on a node with idle CPUs, and requests
of 5 ms of Python that used about two thirds of the limit, the p90 was 17
ms with one worker and 6.1 ms with four. The most requests a second the
container could answer went down, from 13,400 to 11,800.

They help only while the node has idle CPUs for them to run on. On a node
whose CPUs are busy, and in a container that may run on no more CPUs than
its limit (`cpuset.cpus.effective`), there are none to use. Each worker
also takes [memory](#where-the-memory-goes), which is often what limits
the count first.

To find out for an application, set `--processes` above the limit and
compare the [response times](metrics.md#the-time-of-the-requests-that-were-served)
and the share of periods in which the container was throttled, under its
usual load.

### Request bodies and /tmp in memory

Request bodies too large to hold in memory are spooled to files under
the run directory, up to `--spool-quota`. When the run directory is a
tmpfs, as in the [Compose example](#compose), or an `emptyDir` with
`medium: Memory` in Kubernetes, those files count against `memory.max`.
With a memory limit, muructl finds this at start, and then:

- the spool's quota is the headroom, rather than 1GB, unless
  `--spool-quota` is set, and the start line says so;
- a `--spool-quota` larger than the headroom is kept, with a warning.

Files an application writes to a memory-backed `/tmp` count against the
limit in the same way. When it is memory outside the workers that
leaves the container short, the guard's warning says so rather than
replacing workers.

### Changing the limits while it runs

The limits are read when they are used, so a change made while the
container runs, by `docker update` or a Kubernetes in-place resize,
applies at the next memory check:

- the guard works from the new limit, and its headroom from it;
- muructl logs the old and the new value, and says again how the
  configuration compares with them;
- a spool quota taken from the headroom follows the new headroom;
- `muructl status` and `/status` show the limits as they are now.

Raising the memory gives the container more room at once. Lowering it
is safe while the workers fit, and Kubernetes holds a decrease below
what the container uses until its use drops. A change to the CPUs
changes the time the same workers get. The worker count and a
`hard_limit` are configuration, so changing either is a restart of the
container, in Kubernetes a rollout of the Deployment.

### What can be seen

`muructl status` inside the container shows the limits as they are now,
what is used and left, and what the guard is doing:

```
$ docker exec shop muructl status
...
cpu      2 CPUs from cpu.max
memory   memory.max 1.0GB, 586MB used, 438MB left, headroom 128MB
         workers 296MB, host 250MB
guard    watching; it last replaced shop@r1 worker 0 (pid 52) at 07:40:12 UTC
```

The guard is `watching`, `replacing` a worker, or `holding` when
replacing workers would not help, with what it is doing after the
state. Under a CPU quota the `cpu` line also gives the share of the
last minute's periods in which
[the quota stopped the container](#a-cpu-quota-that-stops-the-container).
`/status`, with `--admin-status`,
gives the same as its `limits` field, and so do `muructl status --json`
and `muructl debug bundle`.

## Worker groups and mounts

A project's [worker groups](worker-groups.md) and [mounts](mounts.md)
work under `muructl serve` as they do under `muructl run` and the
daemon, from the `groups` and `mounts` tables of its `[tool.muru]`
table:

```toml
[mounts.reports]
path = "/reports"
entrypoint = "shop.reports:application"

[groups.reports]
paths = ["/reports"]
mounts = ["reports"]
processes = 1
```

Its [client classes](client-classes.md#where-classes-are-defined)
apply too: a group or a `requests` rule matches the classes the
project's `[[tool.muru.client_class]]` rules define, and those of
`muru.serve.toml` and the serve file.

Its [`requests` rules](request-settings.md) apply too: body sizes,
timeouts, compression and response headers for some paths, and
[uploads](uploads.md) the edge receives. An upload's files are stored
in `spool/` under the run directory, within `--spool-quota`, and
`upload.save()` puts one in the uploads part of the
[data directory](#keeping-data).

`--processes` sizes the default group. A named group's own `processes`, `threads`, `sync_threads` and
`concurrency` size its workers, as its `loop` chooses their event loop, and a group that leaves one out takes
the release's.

`/readyz` counts each group: every group needs `--min-ready` workers
ready, except a group marked `optional = true`, which never holds
readiness back. While a group is short, `/readyz` answers 503 and says
which, for example `group reports has 1 of 2 workers ready`. `/status`,
with `--admin-status`, lists each group with its workers ready.

## Scaling inside the container

A worker group keeps the count it is configured with unless it has a
[scaling policy](scaling.md). With a `[tool.muru.scaling]` table, or a
group's own `scaling` table, `muructl serve` scales the group as the
daemon does, with the same modes, signals and bounds:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
processes = 2
threads = 4

[tool.muru.scaling]
mode = "spare"
min_workers = 2
max_workers = 6
min_spare = 1
max_spare = 3
```

`min_workers` and `max_workers` are the only bounds on the count. The
start says when `max_workers`, added up over the groups, is [more than the
CPUs](#more-workers-than-cpus), as it does for a fixed count.

**Memory holds growth back.** With a memory limit, a scale-out goes
ahead only when what is left under `memory.max`, less the headroom, has
room for one more worker. A worker counts at its group's `hard_limit`
when one is set, so `max_workers` can be reached only when that many
hard limits fit; otherwise at what the group's workers measure (their
proportional set size), else the group's soft limit, else the mean of
the container's workers. A scale-out held back is shown as `held at` in
`muructl scale status` and is a `scaling.denied_by_budget` event, with
the room it needed and what was left. More room, as after a resize,
lets a scale-out the policy asks for go ahead; it never adds workers on
its own.

**Short of memory, a group with a policy shrinks.** When the [memory
guard](#the-memory-guard) would replace the largest worker, and that
worker's group has a policy and more than `min_workers` workers, the
group is scaled in by that worker instead: it drains, and no replacement
starts. It is a `scaling.decision` event that says it was for memory,
with the room left. At `min_workers`, or in a group without a policy,
the worker is replaced as above. So lowering a pod's memory in place
shrinks it, never below `min_workers`.

While the guard is acting, or the room is under the headroom, no
scale-out is admitted, and the policy grows the group again only once
the room is a worker's cost above the headroom, so the count does not
swing back and forth. A worker the guard replaces is not a scale-in, and
a scale-in the policy asks for goes ahead as usual.

`muructl scale status` works inside the container through the admin
socket, and `/readyz` and `--min-ready` count the workers ready, however
many the policy is bringing the group to. A `--min-ready` above a
group's `min_workers` is refused at start. `muructl scale pin` and
`unpin` are not offered under `muructl serve`: a container's count is
its configuration, and a different one is a new image or a changed
Deployment.

## Probes and metrics

The admin port answers the questions a container platform asks, apart
from the application's port, so a route to the application never
reaches it and a busy application never delays it:

| Path | Answers 200 when | Use it for |
| --- | --- | --- |
| `/livez` | the edge responds and the host is alive; a pod whose workers are all busy is alive | a liveness probe |
| `/readyz` | at least `--min-ready` workers are ready in each worker group that is not optional, and the container is not stopping | a readiness probe |
| `/startupz` | the application has loaded and the first workers are ready | a startup probe |
| `/metrics` | always, with the [metrics](metrics.md) in Prometheus text format: the file systems and the container's limits from the start, the request figures once the application is served | scraping |
| `/status` | with `--admin-status`: the release, its workers and groups, and the settings worked out, as JSON | looking at a running container |

Beside the request and worker figures, `/metrics` carries the container
itself. `muru_filesystem_size_bytes`, `muru_filesystem_avail_bytes`,
`muru_filesystem_inodes` and `muru_filesystem_inodes_avail` give the
size and the room of each file system the run directory, the upload
spool and the data directory are on. With a cgroup v2,
`muru_cgroup_memory_max_bytes`, `muru_cgroup_memory_used_bytes`,
`muru_cgroup_memory_headroom_bytes` and `muru_cgroup_cpu_quota` give the
[container's limits](#container-limits) as the last memory check read
them, each absent where the container has no such limit. The
`muru_cgroup_cpu_` counters give the CPU time the container has used
and [how often its quota stopped it](#a-cpu-quota-that-stops-the-container). These families
are served from the moment the admin port answers, before the
application is served, and the request figures join them once it is.

The port answers anyone who can reach it. In Kubernetes a NetworkPolicy
limits who that is. It must listen on an address the kubelet can reach,
so `127.0.0.1` stops the probes from working.

`muructl probe ready` asks the same question inside the container and
exits 0 or 1, so an image with no curl has a health check, with the
admin port open or closed (`live` and `startup` ask the other two):

```dockerfile
HEALTHCHECK --interval=5s CMD ["muructl", "probe", "ready"]
```

In a Kubernetes container spec:

```yaml
ports:
  - {name: http, containerPort: 8080}
  - {name: admin, containerPort: 9090}
startupProbe:
  httpGet: {path: /startupz, port: admin}
  periodSeconds: 2
  failureThreshold: 60
livenessProbe:
  httpGet: {path: /livez, port: admin}
readinessProbe:
  httpGet: {path: /readyz, port: admin}
  periodSeconds: 2
```

## Logs

Everything goes to standard output: the application's output tagged with
its worker, Muru's own lines, and the access log. Lines have no time in
front, since the container runtime records one for each line; access log
lines start with the request's time. `docker logs -t` and `kubectl logs
--timestamps` show the runtime's. `--timestamps` puts the full UTC time
in front of every line, for a supervisor that adds none.

`--log-format json` writes one JSON object per line instead, for a log
collector, each with its `time`, a `kind` (`access`, `app` for the
application's output, `command` for a [command's](commands.md) output
with its name in `command`, `build` for an environment build's lines,
`muru`, `serve.stopping` and `serve.draining`
for the lines that mark a [stop](#stopping), or `panic` for a panic in
Muru itself, with its `thread`, `location` and, when `RUST_BACKTRACE`
asks for one, a `backtrace` array), and the line's fields:

```json
{"time":"2026-11-02T05:42:22.836Z","kind":"app","source":"muru.worker[0]","message":"worker 0 is ready"}
```

With it, Python logging writes [JSON records](logging.md#python-logging)
too, unless the project names a format. Each record becomes the line's
object, with its level, logger, message and request id as fields, and an
exception logged with it as one `exception` field:

```json
{"time":"2026-11-02T05:42:23.104Z","kind":"app","source":"muru.worker[0]","level":"ERROR","logger":"shop.views","message":"checkout failed","request_id":"01M6CY84YP8J7V9K0QN8ABV14V","exception":"Traceback (most recent call last):\n  ...\nKeyError: 'sku'","app":"shop","release":"r1","group":"default","worker":0}
```

An exception the application did not catch is logged on the `muru`
logger at `ERROR`, so it is one such record, with the request's id and
the traceback as its `exception` field. A traceback written to standard
error rather than logged, such as one an application prints itself, is
gathered into a single record too, from `Traceback (most recent call
last):` to the exception's own line. So a log collector that splits
records at newlines keeps each traceback whole.

Each JSON line also carries the pod it came from, when the Deployment
passes it in with the Downward API, and the OpenTelemetry service and
resource attributes when they are set:

| Variable | Field |
| --- | --- |
| `POD_NAME` | `pod` |
| `POD_NAMESPACE` | `namespace` |
| `NODE_NAME` | `node` |
| `OTEL_SERVICE_NAME` | `service` |
| `OTEL_RESOURCE_ATTRIBUTES` | `resource`, an object of its attributes |

```yaml
env:
  - name: POD_NAME
    valueFrom: {fieldRef: {fieldPath: metadata.name}}
  - name: POD_NAMESPACE
    valueFrom: {fieldRef: {fieldPath: metadata.namespace}}
  - name: NODE_NAME
    valueFrom: {fieldRef: {fieldPath: spec.nodeName}}
```

## Files it writes

Everything `muructl serve` writes goes under one directory, `/run/muru`
unless `--run-dir` or `MURU_RUN_DIR` names another: the admin socket, the
workers' sockets, and request bodies too large to hold in memory, up to
`--spool-quota`, beyond which an upload is refused with 507. It assumes no
user account for its user ID and creates the directory, the admin and
probe sockets, the `release` directory and `serve.json` group-writable, so it runs under
whatever user ID the platform assigns with group 0, as OpenShift does, and
`muructl` run under another user ID with group 0 can use the socket. The
`spool` directory holds request bodies and is private to the user ID that
serves. With a read-only root filesystem, that directory and `/tmp` are
the only writable mounts it needs:

```yaml
securityContext:
  runAsNonRoot: true
  readOnlyRootFilesystem: true
  allowPrivilegeEscalation: false
  capabilities: {drop: ["ALL"]}
  seccompProfile: {type: RuntimeDefault}
volumeMounts:
  - {name: run, mountPath: /run/muru}
  - {name: tmp, mountPath: /tmp}
```

If the directory cannot be written, `muructl serve` stops at once and says
which volume it needs. A [data directory](#keeping-data) is a volume of
its own.

## Keeping data

A container is replaced, not kept, so files the application keeps
between versions of the image, a SQLite database or saved uploads, go on
a volume, named as the application's [data
directory](data-directory.md). With none named, the application is given
none: `MURU_DATA_DIR`, `MURU_MEDIA_DIR` and `MURU_UPLOADS_DIR` are not
set.

```toml
# muru.serve.toml
[serve]
data_dir = "/data"
```

```
docker volume create shop-data
docker run -v shop-data:/data registry.example.com/shop
```

`data_dir` in [`muru.serve.toml`](#the-images-settings) or the serve
table, `MURU_SERVE_DATA_DIR` or `--data-dir` names it, and a migration or another command run in the image with
`muructl command run` is given the same one. `muructl serve` checks at
start that the directory is there and can be written, and stops saying
which volume to mount when it is not; it
makes the media and uploads parts in it, group-writable, as it makes
its run directory. `--media-dir` and `--uploads-dir` (with their
`MURU_SERVE_` variables) put either part on a volume of its own, a
relative one inside the data directory. A volume the image's user
cannot write, such as one created as root, needs its ownership set, as
Docker's named volumes take theirs from the directory in the image:

```dockerfile
RUN install -d -o 10001 -g 0 -m 0770 /data
```

A SQLite database on the volume needs a local file system, not NFS, and
WAL mode, as [SQLite on it](data-directory.md#sqlite-on-it) describes.

Static files built for the release go in the image instead. Run
`collectstatic` while the image is built; it writes into `staticfiles`
in the project, the directory `muructl serve` gives as
`MURU_STATIC_DIR` and serves for a `static:` entry:

```dockerfile
COPY . .
RUN muructl build --deployment --target /app/.venv --runtime-dir /opt/muru
RUN DJANGO_SECRET_KEY=build /app/.venv/bin/python manage.py collectstatic --noinput
```

`--static-dir`, `MURU_SERVE_STATIC_DIR` or `static_dir` in the serve
table names another directory, a relative one taken from the project.
`muructl serve` does not make the directory, so an image without static
files needs none, whatever its user and with a read-only root
filesystem. Its `static` line at start-up says `(not there)`, and a
`static:` entry in it passes every request to the application.

A directory the project declares as a [named place](places.md), such as
a volume of data sets, is bound for the image in the `[places]` table of
[`muru.serve.toml`](#the-images-settings), and for one container by a
`MURU_SERVE_PLACE_NAME` variable or `--place NAME=DIR`, with the option
over the variable. Each takes an absolute path, or a relative one,
which is a directory in the project. The `[tool.muru.serve.places]`
table, beneath them all, binds a place to a directory in the project
alone:

```toml
[tool.muru.places]
datasets = {}
```

```toml
# muru.serve.toml
[places]
datasets = "/datasets"
```

```
docker run -v research:/datasets -v shop-data:/data registry.example.com/shop
```

A [named value](environment.md#named-values) the project declares is
set for the container the same way, by the `[vars]` table of
`muru.serve.toml`, a `MURU_SERVE_VAR_NAME` variable, `--var NAME=VALUE`
or the `[tool.muru.serve.vars]` table:

```toml
[tool.muru.vars]
queue = "shop-default"
broker = {}
```

```
docker run -e MURU_SERVE_VAR_BROKER=redis://queue:6379/0 registry.example.com/shop
```

`muructl serve` does not start while a named value with no value is
not set, and says which.

`muructl serve` does not start while a place with no default is not
bound, and says which. The directory must be there at start unless the
place says [`create`](places.md#making-the-directory). The application
reads `MURU_PLACE_DATASETS`, and so does a command run in the image.

## Secrets

A [secret](secrets.md) the project names is the container's variable
of the same name: `DB_PASSWORD` for `DB_PASSWORD = { secret =
"db_password" }`. A Kubernetes Secret given as a variable needs nothing
more:

```yaml
env:
  - name: DB_PASSWORD
    valueFrom:
      secretKeyRef: { name: shop, key: db-password }
```

A Secret mounted as a file is bound in `muru.serve.toml`, in the image,
or in the serve file:

```toml
# muru.serve.toml
[secrets]
api_key = { file = "/run/secrets/shop/api-key" }
```

```yaml
volumeMounts:
  - name: shop-secrets
    mountPath: /run/secrets/shop
    readOnly: true
```

For `API_KEY = { secret = "api_key", as = "file" }` the application is
given `API_KEY_FILE=/run/secrets/shop/api-key`; without `as = "file"`
it is given the file's contents as `API_KEY`. `--secret
NAME=file:PATH`, `--secret NAME=env:VARIABLE` and a
`MURU_SERVE_SECRET_NAME` variable bind a name over the files.

`muructl serve` says where each value comes from as it starts, and does
not start while a secret has none. [Configuration](../how-it-works/configuration.md#the-layers-in-each-mode)
shows how the image's `muru.serve.toml`, the serve file and the
project's settings are laid over each other. The values reach the application
under a [clean environment](#a-clean-environment) too.

## Services beside the application

A project's [services](services.md#in-a-container), such as a queue's
worker or a replication sidecar, run in the container beside the
application. `--services`, `MURU_SERVE_SERVICES` or `services` in the
serve table chooses which, and a service with `required = true` is part
of the container's health.

## Inside the container

`muructl` inside the container talks to `muructl serve` over the admin
socket in the run directory, so the commands that read or adjust a
running application work through `docker exec` or `kubectl exec`:

```
docker exec shop muructl status
docker exec shop muructl logs --access --follow
docker exec shop muructl debug stacks
docker exec shop muructl restart --all
```

The commands that name an application or a release take the one being
served when given none. Only someone who may exec into the container can
use them. The debugging commands need no added capability: with every
capability dropped, `no-new-privileges` and the runtime's default
seccomp profile, the host still reads its workers' stacks and profiles,
as their parent, as the [Kubernetes
guide](kubernetes.md#looking-inside-a-pod) describes. Commands that
manage releases, hosts or the daemon say they need the daemon.

The project's declared [commands](commands.md#the-projects-own-commands)
run the same way, through the `muructl serve` in the container, with
their output in the container's log:

```
docker exec shop muructl command list
docker exec shop muructl command run backup
docker exec shop muructl exec -- python manage.py showmigrations
```

A command also runs in a container of its own, where nothing is serving,
which is how a migration is run before the new image serves. `muructl`
runs it itself, with the image's interpreter, the project's environment
variables and the places `muructl serve` would give the application in
the same container, and exits with its status:

```
docker run --rm --env-file shop.env registry.example.com/shop:1.0.0 \
    muructl command run migrate
```

A background worker for a queue runs the same way, as a container's
command for as long as it runs: [a background
worker](kubernetes.md#a-background-worker) shows one as a Kubernetes
Deployment of its own.

## Stopping

muructl is the container's process 1 and runs as an init of its own, as
`tini` would, so nothing in the container is left a zombie. An image that
brings `tini` or runs under `docker run --init` sets `MURU_NO_INIT=1`.

SIGTERM, which `docker stop` and Kubernetes send, stops the container in
order:

1. `/readyz` starts failing at once.
2. For `--shutdown-delay`, the listener keeps accepting and serving, with
   every connection closing after its response (`Connection: close`,
   GOAWAY on HTTP/2) and at once when idle, so clients reconnect to
   another replica.
3. The listener closes and the requests in flight finish.
4. The workers stop, closing their WebSockets with 1001, and the
   container exits 0.

Two lines mark the sequence, with `kind` values of their own in JSON logs:

```
muru: stopping: readiness now fails; serving for the shutdown delay of 5s, then draining for up to 25s
muru: stopped accepting connections; 3 still open, draining
```

The first, `serve.stopping`, comes at SIGTERM, and the second,
`serve.draining`, when the listener closes.

All of it fits inside `--shutdown-budget`; whatever has not finished by
then is killed. A budget has to cover the requests, then the workers'
`exit_grace` for their shutdown work (`--timeout exit_grace=`), then a
second for the edge. The edge stops waiting for requests `exit_grace`
plus 1 second before the end of the budget, and each worker is told how
long it has. With the defaults, a stuck request gets 5 seconds, the
workers 2 and the edge 1, inside the budget of 8. A project command running through the container, as
`kubectl exec` starts one, gets SIGTERM when the stop begins and SIGKILL
if it is still running when the budget ends, and the `muructl command run`
that started it says it was stopped. A second SIGTERM, or a second Ctrl-C,
ends the delay early.

The delay is 0 by default, which suits Docker and Compose, where a
stopping container stops receiving connections at once. Under Kubernetes
a pod goes on receiving connections for a few seconds after SIGTERM,
while the Service's endpoints and the ingress catch up, so a Deployment
sets a delay, and a budget under its `terminationGracePeriodSeconds` (30
seconds unless set):

```yaml
env:
  - {name: MURU_SERVE_SHUTDOWN_DELAY, value: "5s"}
  - {name: MURU_SERVE_SHUTDOWN_BUDGET, value: "25s"}
```

No `preStop` hook is needed. The budget is 8 seconds by default, under the
10 that `docker stop` gives before SIGKILL; an application with long
requests or a long shutdown raises both the budget and the platform's
grace period, with
`stop_grace_period` in Compose or `terminationGracePeriodSeconds` in
Kubernetes.

## A proxy in the same pod

A proxy that runs as a second container of the pod, such as nginx
serving TLS or an authenticating proxy, can reach the application on a
Unix socket in a volume both containers mount. `--listen` takes
`unix:` and the socket's absolute path:

```yaml
spec:
  securityContext:
    fsGroup: 2000
  volumes:
    - name: shared
      emptyDir: {}
  containers:
    - name: shop
      image: registry.example.com/shop
      args: ["--listen", "unix:/shared/http.sock", "--trusted-proxy", "unix"]
      volumeMounts:
        - name: shared
          mountPath: /shared
    - name: proxy
      image: nginx
      volumeMounts:
        - name: shared
          mountPath: /shared
```

The proxy sends requests to `unix:/shared/http.sock`; for nginx that is
`proxy_pass http://unix:/shared/http.sock:;`.

| Setting | Default | Meaning |
| --- | --- | --- |
| `--listen unix:/PATH`, `MURU_SERVE_LISTEN`, `listen` | | the socket, at an absolute path in the shared volume; a name without a directory is refused |
| `--listen-group GROUP`, `MURU_SERVE_LISTEN_GROUP`, `listen_group` | the group of the socket's directory | the socket's group, as a name or a number |
| `--listen-mode MODE`, `MURU_SERVE_LISTEN_MODE`, `listen_mode` | `0660` | the socket's mode, in octal |

With `fsGroup` the volume's directory has that group and both
containers' processes are in it, so the socket's default group and mode
let the proxy connect with nothing more set. `--listen-group` and
`--listen-mode` are refused with an `IP:PORT` address.

The socket's peers are `unix`, not `loopback`: the proxy's forwarding
headers are applied with `--trusted-proxy unix`, and without it they are
removed and the application sees `127.0.0.1` as the client. The proxy's
connections have a proxy's share of connections and keep-alive timeout
either way, as [behind a proxy](behind-a-proxy.md#a-proxy-on-a-unix-socket)
describes.

A socket file left in the volume by a container that restarted is
replaced when the new one starts, and removed when serve stops. The
probes and metrics stay on the admin port, `--admin-listen`, which is an
`IP:PORT` address.

## Compose

A Compose service built from the image above:

```yaml
services:
  shop:
    build: .
    ports: ["8080:8080"]
    environment:
      MURU_SERVE_PROCESSES: "4"
    read_only: true
    tmpfs: ["/run/muru:uid=10001,gid=0,mode=0770", /tmp]
    healthcheck:
      test: ["CMD", "muructl", "probe", "ready"]
      interval: 5s
    stop_grace_period: 10s
```

The root filesystem is read-only, with the run directory and `/tmp` as
memory-backed mounts. Docker makes a tmpfs owned by root, so the run
directory's gives it to the image's user and group 0, as the image
makes its own `/run/muru`. Files in them count against the container's memory
limit when it has one, as [request bodies and /tmp in
memory](#request-bodies-and-tmp-in-memory) describes. The health check asks `muructl probe ready` inside
the container, so `docker compose ps` shows the service healthy once its
workers are ready. `docker compose exec shop muructl status` and the
other commands of [inside the container](#inside-the-container) work as
they do under `docker exec`. The admin port is not published here; publish
9090 as well for a Prometheus outside the Compose network.

For a Kubernetes Deployment, see [a Kubernetes
Deployment](kubernetes.md).
