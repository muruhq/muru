# Tracing with wrapture

Muru traces an application with [wrapture](https://wrapture.readthedocs.io):
the calls it makes while it serves a request, its database queries,
template renders and outgoing HTTP calls, recorded as one tree per request
and written wherever wrapture's configuration sends them. Nothing in the
application changes.

## Turning it on

Add wrapture, and the instrumentation packages for what the application
uses, to the project's dependencies, then set `tracing` and give wrapture
its configuration in the same `pyproject.toml`:

```toml
[project]
dependencies = ["flask", "wrapture", "wrapture-instrumentation"]

[tool.muru]
entrypoint = "shop.app:app"
tracing = true

[[tool.wrapture.instrument]]
name = "flask"

[[tool.wrapture.instrument]]
name = "sqlite3"
statement = true

[[tool.wrapture.sink]]
type = "printer"
```

`muructl run` then prints each request's tree as it is served, from the
worker that served it:

```
muru.worker[1]: GET /books (shop.app.wsgi_app)
muru.worker[1]:   books()
muru.worker[1]:     sqlite3:Connection.execute(sql='<48 chars>', parameters='<0 values>')
muru.worker[1]:     sqlite3:Connection.execute -> '<Cursor>' [115us]
muru.worker[1]:   books -> '<str 505 chars>' [1.8ms]
muru.worker[1]: shop.app.wsgi_app -> '200 OK' [3.0ms, body 3us over 1 chunk]
```

With `tracing = true`, the configuration is the one wrapture finds itself:
the file `WRAPTURE_CONFIG` names, else `wrapture.toml`, else the
`[tool.wrapture]` table of `pyproject.toml`, in the project's directory.
To name the file, give `tracing` as a table:

```toml
[tool.muru.tracing]
config = "tracing/wrapture.toml"
```

A relative path is relative to the project's directory. `tracing = false`
turns tracing off and leaves the configuration in place.

When the release loads, its start-up says where the configuration came
from and what it instruments, once, from the host, or from the first
worker when each worker imports the application for itself:

```
muru.host[4821]: tracing on: wrapture configuration from [tool.wrapture] in ./pyproject.toml, instrumenting flask, sqlite3
```

Tracing needs Python 3.12 or later and wrapture 1.0.0b5 or later in the
project's environment. When either is missing, or no configuration is
found, or the configuration cannot be applied, the release serves
untraced, and its start-up says so in one line, followed by the reason
logged with its traceback:

```
muru.host[4821]: warning: the release is served untraced: tracing needs the wrapture package in the project's environment; add it to the project's dependencies (No module named 'wrapture')
```

## Requests

A framework's instrumentation, `flask` or `django` for instance, records
each request as the root of its tree, with the matched route, and with the
framework's own settings, such as the paths it ignores.

An application no instrumentation records requests for, a WSGI or ASGI
callable of its own or a framework with no instrumentation, has its
requests recorded by wrapture's request middleware, which Muru wraps
around the entry point with `tracing_middleware`:

```toml
[tool.muru]
entrypoint = "shop.app:app"
tracing = true

[tool.muru.mounts.feed]
path = "/feed"
entrypoint = "feed.asgi:app"
tracing_middleware = true
```

`tracing_middleware = true` in `[tool.muru]` wraps the entrypoint, and in a
mount's table wraps that mount. The request event is labelled with the
entry point as the table names it, `feed.asgi:app` here. Where a framework's
instrumentation records the request too, the middleware's boundary is the
outer one and records it, and the framework's passes through, so a
framework's request settings no longer apply; leave `tracing_middleware`
off for those. While tracing is off, `tracing_middleware` has no effect,
so a project can say which entry points to wrap and leave tracing itself
to each developer.

## gRPC calls

With tracing on, each call to a [gRPC](grpc.md) entry point or mount is
recorded as the root of its tree, with no `tracing_middleware` needed. The
event is a `server` block labelled with the method's path,
`package.Service/Method`, with the keys wrapture's gRPC server
instrumentation records: `system` (`grpc`), `service`, `operation`,
`client`, and `code`, the status the call ended with. A `traceparent` in
the call's metadata is joined, so a traced client and the call's events
are one trace. A streaming call's event lasts as long as its stream. A
call the handler ends with `abort()` records the code it gave, an exception
the handler raises marks the event failed, a call the client cancels
records `CANCELLED`, and a call to a method no mount registered records
`UNIMPLEMENTED`.

## In the toolbar

Under `muructl run`, each request's record in the [development
toolbar](toolbar.md) gains panels from what wrapture recorded while the
request was served:

- **Trace:** the request's tree, from the request down to each call,
  query and template render beneath it, each with when it started and
  how long it took on the request's clock, after the time it waited for
  a worker. An operation that an exception escaped, or one an exception
  was noted against with `wrapture.note_exception`, is marked failed:
  a red outline on its bar and a ✕ beside its name. Flask's and
  Django's instrumentation note an exception their error handling
  caught against the request, so the request is the span marked.

- **SQL:** the request's queries, grouped by statement with how many
  times each ran and their total time, the most run first, then each
  query in order. A statement run once per row of an earlier query, the
  N+1 pattern, shows as one statement run many times. Statements that
  differ only in the values written into them group together. The
  statement is shown when the instrumentation records it, as the sqlite3
  and SQLAlchemy instrumentations do with `statement = true`, and
  otherwise the operation's name.

- **Outbound:** the request's calls to other services, from the
  instrumentation of HTTP clients (`requests`, `httpx`, `urllib3`,
  `aiohttp`'s client, `urllib.request`, `http.client`), `xmlrpc.client`
  and gRPC clients. They are grouped by method, host and path, with how
  many times each endpoint was called and their total time, the most
  called first, so an endpoint called once per row of a query shows as
  one line called many times. A path segment that names a row rather
  than the endpoint, digits, a UUID or a long hexadecimal string, is
  grouped as `{id}`, so `/stock/1` and `/stock/2` are one endpoint,
  `/stock/{id}`; then each call in order, with when it
  started, how long it took, its method, its URL as the instrumentation
  records it, without its query, and its status, or the type of the
  exception it raised. A gRPC call reads as its service and method, with
  its status code. A client built on another one, such as `requests` on
  `urllib3`, counts once, as the outer call. The panel is there only for
  a request that made a call.

- **Exceptions:** the exceptions that escaped an operation, and those
  noted against one as handled, with where they happened.

What a request's panels keep is limited: at most 400 operations of a
request's tree, with the rest counted and the panel saying how many were
not kept, and long names and statements are cut. Work on a thread the
application starts without copying the request's context is not part of
any request and is not shown. While wrapture records a request, a WSGI
response's body passes through its middleware, so a file the application
returns with `wsgi.file_wrapper` is sent by the worker rather than by the
edge for that request. The daemon and `muructl serve` add nothing for the
toolbar, so tracing costs there only what the wrapture configuration's
own sinks do.

## Tracing every development run

`tracing` in the project's run table, `[tool.muru.run]` (or `[run]` in a
`muru.toml`), takes the place of the project's `tracing` for `muructl
run` and nowhere else, so a project can trace every development run for
everyone who checks it out, beside the toolbar, while the daemon and
`muructl serve` go untraced:

```toml
[tool.muru.run]
toolbar = true
tracing = true
```

It takes the same values, `true`, `false` or a table with `config`:

```toml
[tool.muru.run.tracing]
config = "tracing/dev.toml"
```

`muructl run --tracing` turns tracing on for one run, and `--no-tracing`
turns it off, over every settings file.

## Tracing on one machine

`tracing` in a project's `muru.local.toml` takes the place of the
project's, for `muructl run` on that machine, so a developer can trace
their own runs without a change to the committed settings:

```toml
# muru.local.toml
tracing = true
```

or, with a configuration of their own:

```toml
[tracing]
config = "my-tracing.toml"
```

Its `[run]` table takes `tracing` too, as it takes every key of the
project's run table. The order, highest first, is the flags,
`muru.local.toml`'s `tracing`, its `[run]` table's, the project's run
table's, then `[tool.muru]`'s. The project still needs wrapture in its
dependencies, and the `tracing_middleware` keys stay the project's.
`muructl run --print-config` shows which file `tracing` came from.

## Preloading and the workers

The configuration is applied before anything of the application is
imported, so its patches are in place for the application's own imports.
What it sends events to, its sinks, starts in each worker:

- **Preload.** The host applies the configuration before it imports the
  application, and each worker starts the sinks after it is forked. The
  host holds no sink, thread or open file of wrapture's when it forks, and
  what it does while it loads the application is not traced.

- **Per-worker imports.** With `preload = false`, each worker applies the
  configuration and starts the sinks before it imports the application,
  so the application's import is traced too, to the configuration's sinks.

Each worker writes its own output. A file sink names a file per process
with `{pid}` in its path, as in `path = "traces/trace-{pid}.jsonl"`, and a
relative path is relative to the configuration file's directory. The
path is a setting of wrapture's configuration file and is written in
wrapture's form, which Muru passes on as it is. What a
sink holds is delivered as the worker stops.

## Beside other instrumentation modules

Tracing is set up by an instrumentation module of Muru's own,
`muru._tracing`, which comes before the modules the
[instrumentation list](instrumentation.md) names. Its request middleware
is therefore the outermost wrapper of an entry point. The module is not
listed by hand. With [`lazy_imports`](lazy-imports.md) on, the module
that defers imports comes before it, so wrapture's own imports can be
deferred too.

## Checking

`muructl run --print-config` shows `tracing` and the entrypoint's
`tracing_middleware`. Under the daemon, `muru._tracing` is the first of a
release's instrumentation modules, and `muructl deployment export` shows it
with the configuration file and the entry points it wraps in its
settings.
