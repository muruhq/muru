# Three kinds of configuration

Muru's settings are of three kinds, each with its own place:

| | What it says | Where it lives | How it changes |
| --- | --- | --- | --- |
| Project settings | What the application is: its entrypoint, workers, timeouts | `[tool.muru]` in `pyproject.toml`, or `muru.toml`; `muru.local.toml` for one machine | Edited with the code |
| The daemon's configuration | How the daemon runs: listeners, limits, logs | One file of the daemon's | `muructl daemon config` |
| Deployments | What the daemon serves: applications, releases, hosts, routes | The daemon's state | Commands, or files given to `muructl apply` |

`muructl run` and `muructl serve` use project settings, with their own
flags, and no daemon configuration or deployments. The daemon uses all
three.

## Project settings

Project settings live with the code, in the `[tool.muru]` table of
`pyproject.toml` or at the top level of a `muru.toml`; a project with
both reads only the `muru.toml`. They say what the application is,
wherever it runs:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
processes = 2

[tool.muru.run]
port = 9000
```

`[tool.muru.run]` says how `muructl run` serves the project, and
`[tool.muru.serve]` how `muructl serve` does. The daemon reads neither.

### Which table a setting goes in

Within the project's settings, each table answers one question:

| Table | Says |
| --- | --- |
| `[tool.muru.mounts.NAME]` | which entrypoint serves a path |
| `[tool.muru.groups.NAME]` | which processes serve a request: how many, with how many threads, their worker timeouts, memory and recycling |
| `[[tool.muru.requests]]` | what a request may do: its largest body, its timeouts, how its upload is received, its compression and response headers |
| `[tool.muru]` | the same for every request no rule covers |

Routes, virtual hosts and the daemon's `[limits]` table are the
operator's, in applied files and the daemon's configuration. What the
application asks for a request there is bounded by the operator's
[caps](#caps-and-defaults).

A group and a rule select requests the same way, by `paths` and
`match`, and are often written as a pair. Crawlers given one worker and
ten seconds:

```toml
[tool.muru.groups.crawlers]
match = { client_class = ["ai-crawler"] }
processes = 1

[[tool.muru.requests]]
match = { client_class = ["ai-crawler"] }
timeouts = { request_deadline = "10s" }
```

[Worker groups](../howto/worker-groups.md), [mounts](../howto/mounts.md)
and [settings for some requests](../howto/request-settings.md) cover
each.

### One machine's settings

`muru.local.toml`, beside the project and never committed, holds one
developer's settings for `muructl run` on one machine: its own `[run]`
table, where the project's places are, its named values, tracing. The
entrypoint, the workers and the rest of what the application is are
refused there, and the daemon and `muructl serve` do not read it.

## Without a daemon

`muructl run` takes each setting from the first of its flags,
`muru.local.toml`, the project's file and the default. `--print-config`
prints what a run would use, each setting with where it came from:

```text
$ muructl run --print-config --threads 2
# The settings this muructl run would use, and where each came from.
...
entrypoint = "shop.wsgi:application"    # [tool.muru] in ./pyproject.toml
processes = 2                           # [tool.muru] in ./pyproject.toml
threads = 2                             # command line
...

[run]
port = 9000                  # [tool.muru.run] in ./pyproject.toml
access_log = "errors"        # [run] in ./muru.local.toml
...
```

`muructl serve` takes each from the first of its flags, a
`MURU_SERVE_` variable such as `MURU_SERVE_PROCESSES`, the project's
file (or the one `--config` names in its place) and the default, and
also has `--print-config`.

[Settings for muructl run](../howto/run-settings.md) and
[in a container](../howto/containers.md#settings) give the details.

## The daemon's configuration

The daemon reads one file of its own: `/etc/muru/muru.toml` for the
system daemon, or `muru.toml` in a user's configuration directory. It
says how the daemon runs, whatever it serves: the listeners, the
request limits, the trusted proxies, the secret stores, logs and
metrics. It also holds what the node gives every application: Python
logging defaults, variables passed through from the daemon's
environment, and named places and values.

```console
$ muructl daemon config path
$ muructl daemon config set limits.max_body_size 50MB
$ muructl daemon config show --full
```

`set`, `edit` and `replace` check the file as the daemon would, write
it and have the daemon reload it. A file edited by hand takes effect
with `muructl daemon reload`, and the few settings read only at start,
which the reload names, with `muructl daemon restart`.

An application, a host or a route in this file is refused, with a
message to give it to `muructl apply`. Client classes, rate limits and
conditions may be defined here, for every deployment to use.
[The daemon](../howto/daemon.md#the-daemons-configuration-file) covers
the file, and [its reference](../reference/configuration/daemon.md)
lists every key.

## Deployments

What the daemon serves is in its state: applications, their releases,
hosts, routes, upstreams and overlays. Commands change it:
`muructl deploy` makes a release, `muructl app set` puts settings on an
application, `muructl rollback` moves traffic back. Files change it
too: `muructl apply -f deploy.d/` makes the state match what the files
declare. Hosts and routes come from files alone.

An applied file is read when it is applied, by `muructl apply` or by
`--apply` on `muructl daemon start`, and not watched after. A listener,
a limit or another table of the daemon's own file in it is refused.

Files say which deployment they belong to with a `deployment` key, and
those without one, like everything commands make, belong to `default`.
A deployment is applied and pruned as a unit, and `muructl deployment
list` shows them. `muructl deployment show` prints the state as files
would declare it.

[Commands and files](../howto/commands-and-files.md) shows each way of
working and what happens where they meet, and [applied
files](../reference/configuration/deployment.md) lists every key.

## Where a release's settings come from

A release records its settings when it is made, and keeps them. Each
is the first that is given of:

1. the release's own: a flag of `muructl deploy`, or a key of the
   release's table in an applied file;

2. the application's: `muructl app set`, or the application's
   `[app.NAME]` table in an applied file, for the environment, secrets,
   worker counts, recycling, the host's timeouts and the memory policy;

3. the project's settings in the release's source;

4. the default.

Nothing comes from the release before. Environment variables and
secrets are taken by name from all three, over what the daemon passes
through. Tables such as worker groups, mounts and logging come from the
project, or from the release's table in an applied file, which
replaces them. The daemon's logging defaults and request limits lie
under the release's own, and places and named values are resolved each
time the release's processes start.

So a setting that follows the code goes in the project. One that belongs
to this machine, such as a database URL, a secret or a worker count,
goes on the application. One for a single release goes on the release.

`muructl deploy --dry-run` shows each setting a deploy would give and
where from, `muructl app show` the application's, and `muructl release
show` a release's. `muructl deployment show --effective` lists every
serving release's:

```text
$ muructl deployment show --app shop --effective
# Muru effective state: muructl 1.0.0 on web1, 2026-11-02T02:10:00Z, state version 812.
# No active overlay changes this configuration.

# The releases' settings, places and vars and the routes' limits, and the layer each came from:
#   shop@r3: entrypoint = shop.wsgi:application ([tool.muru])
#   shop@r3: processes = 4 (deploy flags)
#   shop@r3: threads = 8 (the application)
#   shop@r3: sync_threads = 8 (default)
...
```

[The daemon](../howto/daemon.md#settings-on-the-application),
[environment variables](../howto/environment.md) and
[named places](../howto/places.md) say more.

## Caps and defaults

The application asks for what a request may do, and the operator caps
what it may ask. Six limits work this way, the same under `muructl
run`, `muructl serve` and the daemon:

| Limit | Where the application asks for nothing | The most it may have, where the operator sets no cap |
| --- | --- | --- |
| `max_body_size` | 10MB | 100MB |
| `request_deadline` | 60s | 10m |
| `queue_timeout` | 5s | 30s |
| `body_idle_timeout` | 60s | 5m |
| `response_idle_timeout` | 60s | 5m |
| `websocket_max_message_size` | 1MB | 64MB |

The application asks in its `[tool.muru]` table, in a
[`[[tool.muru.requests]]` rule](../howto/request-settings.md) and, for
`queue_timeout`, in a [worker group](../howto/worker-groups.md). The
operator caps in a `limits` table, with the same six keys, or with an
option:

| The operator's | Caps |
| --- | --- |
| `--max-body-size`, `--websocket-max-message-size` and `--timeout` | a `muructl run` or a `muructl serve` |
| `[run.limits]` in `muru.local.toml` | a `muructl run` on one machine |
| `[serve.limits]` in the serve file, `MURU_SERVE_MAX_BODY_SIZE`, `MURU_SERVE_WEBSOCKET_MAX_MESSAGE_SIZE`, `MURU_SERVE_TIMEOUT` | a `muructl serve` |
| the daemon's `[limits]` | every request of the node |
| a virtual host's `limits` | the host's requests |
| `[app.NAME.limits]` in an applied file, `muructl app set NAME --limit` | the application's requests, for every release of it |
| a route's `limits` | the route's requests |

A request's limit is worked out in three steps:

1. what the application asks for the request, or the default;
2. lowered to the cap of the most specific of the route, the
   application and the virtual host that states one;
3. lowered to the node's cap, which bounds everything.

A cap lowers and never raises: it gives no request more than was asked
for it.

| Case | The application asks | The operator's caps | The request has |
| --- | --- | --- | --- |
| Nobody says anything | | | 10MB |
| The application asks within the cap | 50MB | | 50MB |
| The application asks for more than the cap | 500MB | | 100MB, and it is reported |
| The operator raises the cap for it | 500MB | node 1GB | 500MB |
| The operator raises the cap and the application asks nothing | | node 1GB | 10MB |
| The operator's cap is under the default | | host 1MB | 1MB |
| A route's cap is used before its host's | 50MB | host 1MB, route 200MB | 50MB |
| The node bounds a wider cap | 500MB | route 1GB | 100MB, and it is reported |

A limit the application asked for and a cap lowered is reported by
`muructl run` and `muructl serve` as they start and by `muructl deploy`,
with the cap and what raises it. `muructl release show`, `muructl
deployment show --effective` and `--print-config` show it afterwards,
and the 413 or 504 page of a request a cap bounded names the cap.

A route to an upstream or to static files has no application, so its
`limits` are the values its requests have, lowered to the host's and
the node's caps. [Timeouts](../howto/timeouts.md) covers each limit.
