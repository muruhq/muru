# Python API

The `muru` package is installed in the interpreter that runs your
application. It is safe to import anywhere, including outside Muru and in
tests, where every function returns development defaults.

## `muru.context()`

Returns a `muru.Context`, a frozen dataclass saying where the current code
runs:

| Field | Value |
| --- | --- |
| `app` | The application name as `muructl deploy` gave it; under `muructl run` and `muructl serve` the name the terminal and the commands use: `--name` (or `MURU_SERVE_NAME` for `muructl serve`) when given, else `app` in `[tool.muru]`, else `[project] name` from the project's `pyproject.toml`, with underscores and dots as hyphens, else the entrypoint's top-level module with underscores as hyphens, so `shop_site.wsgi:application` is `shop-site` |
| `release` | The release identifier; under `muructl run` the one the terminal names, `r1`, then `r2` after a reload |
| `group` | The [worker group](../howto/worker-groups.md); `default` for the release's own workers and in the host |
| `worker_id` | The worker's index within its group, from 0, or `None` in the host (and outside Muru); the environment variable `MURU_WORKER_ID` holds the same in a worker |
| `interface` | `wsgi`, `asgi` or `grpc`, detected from the callable or declared with `--interface` |
| `process_model` | `threaded`, `process-per-request` (one thread per worker) or `free-threaded` (on a free-threaded interpreter) for WSGI; `async` for ASGI |
| `development` | `True` in a development run, `muructl run` without `--allow-public` or `muructl detour run`, where `MURU_DEVELOPMENT` is `1` as well; `False` under the daemon and `muructl serve` |

Outside Muru the defaults are `app="default"`, `release="dev"`,
`group="default"`, `worker_id=None`, `interface="wsgi"`,
`process_model="threaded"` and `development=False`.

## Lifecycle hooks

A hooks module, named with `--hooks` or `hooks` in `[tool.muru]`, may define
any of these module-level functions. Each takes the `Context` and its
return value is ignored.

| Hook | Where and when |
| --- | --- |
| `on_load(context)` | In the host, once, after the application is imported |
| `pre_fork(context)` | In the host, once, after `on_load` and before the import check and the first fork |
| `post_fork(context)` | In each worker, right after the fork |
| `on_ready(context)` | In each worker, after `post_fork`, before it accepts requests |
| `on_drain(context)` | In each worker when it is told to stop, before requests in flight finish |
| `on_exit(context)` | In each worker after its last request and lifespan shutdown, before its `atexit` callbacks |
| `on_reopen_logs(context)` | In each worker that receives SIGUSR1 |

With per-worker imports (preload `false`, or the fallback when the import
check fails), `on_load` and `pre_fork` run in each worker before its
`post_fork`, so a hooks module behaves the same whichever way the
application was loaded. An exception in `on_load`, `pre_fork`, `post_fork`
or `on_ready` stops that process with a traceback in the log; exceptions in
the other three are logged and otherwise ignored. With `--single` there is
no fork, so `pre_fork` does not run.

[Preload and fork safety](../how-it-works/preload.md) explains what the
hooks are for.

## Signals Muru keeps

Muru handles some signals itself in the host and in each worker, from the
moment the process starts, before the instrumentation modules or the
application are imported:

| Process | Signals |
| --- | --- |
| The host | SIGTERM, SIGINT, SIGCHLD, SIGUSR1, SIGUSR2 |
| A worker | SIGTERM, SIGINT, SIGUSR1, SIGUSR2, SIGQUIT |

- **A stop while loading.** SIGTERM or SIGINT while the host preloads the
  application ends the host cleanly: the import is abandoned, the
  instrumentation modules' `load_finished` is told `stopped`, and the
  host says it was stopped. In a worker that has not started serving,
  through its imports, `post_fork`, lifespan startup and `on_ready`, the
  start is abandoned, and what had started shuts down as a stop would:
  lifespan shutdown, `on_exit`, the `atexit` callbacks and the
  instrumentation modules' `worker_stopped`. Once the worker serves, a
  stop drains its requests as usual.

- **A reopen or reclaim while loading.** SIGUSR1 and SIGUSR2 do not end
  a process that is still loading. A worker acts on them once it serves:
  `on_reopen_logs` runs then.

- **Other code cannot take them.** `signal.signal()` for one of these
  signals is refused in that process: the handler is not installed, a
  warning in the log names the signal and the module and line the call
  came from, and the call returns the handler in force, so the code goes
  on. This covers the application, its hooks and the instrumentation
  modules, and `loop.add_signal_handler()`, which calls
  `signal.signal()`. Other signals are installed as usual. A C extension
  that calls `sigaction` itself, or `faulthandler.register()`, is not
  checked. To act when a worker stops or reopens its logs, use the
  `on_drain`, `on_exit` and `on_reopen_logs` hooks.

## Instrumentation callbacks

An instrumentation module, listed in `[[tool.muru.instrumentation]]`,
may define any of these module-level functions; see
[Instrumentation modules](../howto/instrumentation.md) for where they
are listed and when they are imported. Their return values are ignored,
and an exception from one is logged and otherwise ignored.

| Callback | Where and when |
| --- | --- |
| `configure(settings)` | Wherever the module is imported, once, straight after the import, with a `dict` of its entry's settings |
| `load_started(context)` | Straight after `configure`, before the next module is imported |
| `before_import(context, target)` | Before the hooks module, the entrypoint and each mount is imported, in listed order |
| `after_import(context, target)` | After each of those imports, in reverse order, with `target.error` set when it failed |
| `load_finished(context, outcome)` | Once the load is done or has failed, in reverse order; `outcome` is `fork`, `serve`, `fallback`, `refused`, `failed` or `check` |
| `worker_started(context)` | In each worker, in listed order, just before the `post_fork` hook |
| `wrap_application(context, target, application, interface)` | In each worker, once for each entry point, after any factory and before the event loop and lifespan start; a return value other than `None` is served in place of `application` |
| `worker_stopped(context)` | In each worker that ran `worker_started`, in reverse order, as the last thing it does, after `on_exit`, the `atexit` callbacks and the event loop stopping, also when it failed to start or to serve |

`target` has `kind` (`hooks`, `entrypoint`, `mount` or `module`, the
last for one of the release's `preload_modules`), `name` (a mount's
name, empty for the others), `spec` (the module, or
`module:callable`) and `error` (what a failed import raised, for
`after_import`). `interface` is `wsgi`, `asgi` or `grpc`.

## `muru.is_subrequest()`

`muru.is_subrequest(environ_or_scope)` returns whether the edge made the
request for itself: an [internal redirect](../howto/internal-redirects.md),
a request for an [error page](../howto/error-pages.md) or an
[authentication sub-request](../howto/auth-subrequests.md). It is `True`
when a WSGI environ carries `muru.subrequest`, or an ASGI scope's
`extensions["muru"]` carries `subrequest`. For a client's own request,
and outside Muru, it is `False`.

## `muru.uploads`

The files the edge stored for a request on an
[upload route](../howto/uploads.md). `uploads.files(environ_or_scope)`
lists them in the order they arrived, `uploads.get(environ_or_scope,
ref)` finds the one a form's `FIELD.ref` value names, and
`uploads.is_precheck(environ_or_scope)` says whether the request is a
precheck, sent with its headers alone. Each `Upload` has `field`,
`name`, `content_type`, `size`, `ref`, `sha256` and `digests`, `open()`
for a readable, seekable file, `save(dest, overwrite=False)` to give the
file a permanent name, and `path` for libraries that need one. Outside
Muru `files()` is empty, `get()` is `None` and `is_precheck()` is
`False`.

## `muru.RequestTimeout`

The exception the soft timeout raises in the thread of a request that
has run past it (see the [timeouts guide](../howto/timeouts.md)). It is
a `BaseException` subclass, so handlers that catch `Exception` do not
swallow it; catch it by name to answer the request yourself, and use
`finally` for clean-up. It is never raised outside Muru, or in an ASGI
application, whose task is cancelled instead.

## `muru.request_id()`

The id of the request being served, the same 26-character ULID as the
`X-Request-ID` response header and `muru.request_id` in the environ, or
`None` outside a request and outside Muru. It is a context variable, so
it follows a request into the tasks it starts and across a
[handoff](../howto/handoff.md).

## `muru.loop()`

The worker's event loop, for code on an application thread that
schedules work on it with `call_soon_threadsafe` or
`asyncio.run_coroutine_threadsafe`. A worker has one when it serves an
ASGI application or hands requests to one; otherwise, in the host and
outside Muru, it is `None`.

## `muru.asgi.register()`

Runs the lifespan of an ASGI application that requests are
[handed to](../howto/handoff.md#applications-with-a-lifespan) but no
mount serves, and returns the application.

## `muru.asgi.websocket`

`Handler`, `Socket` and `ConnectionClosed`: the WebSocket adapter, an ASGI
application that runs a socket's events as calls on an object, on
threads of the event loop's pool for synchronous code (see [WebSockets
as callbacks](../howto/handoff.md#websockets-as-callbacks)).

## `muru.HandoffNotEnabled`

The `RuntimeError` subclass `handoff()` raises when the request's mount
does not enable handing requests to the other interface; its message
names the setting to add (see [handing requests between WSGI and
ASGI](../howto/handoff.md)).

## `muru.logging`

The platform's logging defaults (the [logging guide](../howto/logging.md)
says how they are set):

| Name | Purpose |
| --- | --- |
| `default_config()` | The defaults as a `logging.config.dictConfig` dictionary: the root logger at the level in `MURU_LOG_LEVEL`, with a handler on standard error in the format in `MURU_LOG_FORMAT`. Outside Muru they are `WARNING` and `standard` |
| `formatter(format)` | The `logging.Formatter` for a format name: `standard`, `json`, or a format string |
| `JsonFormatter` | The `json` format: one object per record with `time`, `level`, `logger`, `message`, `app`, `release`, `group`, `worker`, and `exception` and `stack` when present |
| `STANDARD_FORMAT` | The `standard` format string, `%(levelname)s %(name)s: %(message)s` |

## `muru.panels`

Panels the application adds to the [development toolbar](../howto/toolbar.md)
for the requests a development run records ([adding panels](../howto/panels.md)
says how). Outside such a request every panel keeps nothing.

| Name | Purpose |
| --- | --- |
| `ValuesPanel(name, title)` | Declares a panel of names with values |
| `TablesPanel(name, title, *, tables)` | Declares a panel of tables, `tables` mapping each caption to its columns |
| `SpansPanel(name, title)` | Declares a panel of spans on the request's clock |
| `TextPanel(name, title, *, markdown=False)` | Declares a panel of text, plain or markdown |
| `panel.current()` | The declared panel for the request being served: a `Values`, `Tables`, `Spans` or `Text` |
| `Values`: `values[name] = value` | Sets a value, shown as text |
| `Tables.table(caption)` | The table with that caption, a `Table`; `ValueError` for a caption the panel does not have |
| `Table.add_row(cells)` | Adds a row, each cell shown as text, and returns whether it was kept |
| `Spans.add(span)` | Adds a `Span` with those beneath it, and returns whether it was kept |
| `Spans.span(name, category="")` | A context manager timing its block as a span, beneath an enclosing block's of the same panel |
| `Text.write(text)` | Adds a block of text, after a blank line, and returns whether it was kept |
| `active` | On every panel: whether it keeps anything for the request being served |
| `now()`, `at(reading)` | On every panel: milliseconds on the request's clock, now or for a `time.perf_counter()` reading; 0 when it keeps nothing |
| `add_dropped(count)` | On every panel: counts entries the code left out, shown with those past the limits |
| `Span(name, start=0.0, duration=0.0, category="", children=[], failed=False, at=None, segments=[])` | A span, its times in milliseconds on the request's clock: a period from `start` for `duration`, or an event at `at`, and a period may be made of `segments`; `Spans.add()` raises `ValueError` for one that is not well formed |
| `Segment(start, duration, label="", detail="")` | One period of a span made of several, with a label and a line of detail for its tooltip |
| `on_first_record(callback)` | Runs `callback` once, as the worker starts recording its first request |
| `PANEL_LIMIT`, `REQUEST_LIMIT`, `TEXT_LIMIT` | 500 entries a panel keeps for a request, 2,000 a request keeps, 65,536 characters a text panel keeps |

## `muru.__version__`

The installed version of the runtime library, as a string, or `0+unknown`
when the package is imported from a source tree without being installed.

## `muru.host`

The host entry point (`python -m muru.host`), which `muructl` starts. It is
internal and its arguments change without notice.
