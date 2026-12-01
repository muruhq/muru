# Preload and fork safety

Muru imports your application once, in the host, and forks the workers
from it. This page says what that gives the application, what a fork
breaks, how Muru finds it and what you change.

## Importing once

When the host has imported the application, its log says so with the
time it took, before it forks the first worker:

```
muru.host[98353]: preloaded shop.wsgi:application in 412 ms
```

Each worker starts with the application already imported, so it is
ready as soon as it is forked, and a worker that is replaced, recycled
or added by scaling costs no import. The workers share the memory the
import filled until they write to it, so ten workers do not take ten
times the memory: the USS column of
[`muructl debug status`](../howto/debugging.md#status) counts only the
memory a worker holds alone.

## What a fork breaks

A fork copies the host's memory, but not everything an import can
leave behind:

- **A connection** opened by the import, to a database or Redis for
  instance, is one socket that every worker inherits. Their queries
  and replies cross on it.

- **A thread** started by the import, a scheduler or a metrics exporter
  for instance, runs only in the host. In a worker it does not exist,
  and nothing says so.

- **A child process** started by the import belongs to the host, and no
  worker can wait for it.

These bugs come and go with timing, so they show up under load rather
than on the first request.

## The import check

While the host imports the application, Muru notes each connected
socket, thread and child process the import leaves behind, and which
module's import made it. When it finds one, the log names it and says
what to do:

```
muru.host[98353]: preload: the import of shop.db left a connected socket (fd 7, to 127.0.0.1:5432); close it in a pre_fork hook and reopen it in post_fork, or open it lazily on first use
muru.host[98353]: preload: falling back to per-worker imports, which costs slower worker replacement and no shared memory; set preload to false to silence this
```

The host then starts again with each worker importing the application
itself, which is always safe. The application serves either way: what
the fallback costs is the shared memory and the fast worker starts.

The check reports:

- **Connected sockets**, with the address of the other end. A
  listening socket and a regular file are shared safely and not
  reported. An event loop created at import time is found through the
  socket pair it opens.

- **Threads** still running, each Python thread with its name and the
  module its code is in, or the
  [instrumentation module](../howto/instrumentation.md) that started it.

- **Child processes** still running, and the pipes to them.

It runs once the `on_load` and `pre_fork` hooks have run, so what a
hook closes is not reported. A thread that started and ended during the
import is not reported either; on macOS that can still matter, as the
last section says. When other threads are running as the host forks a
worker, such as one a library started after the check, the log says so
at that fork:

```
muru.host[98353]: forking worker 0 while 1 other thread is running; it does not exist in the worker, so start it from a post_fork hook instead
```

A thread an [instrumentation module](../howto/instrumentation.md)
started, which the module should have stopped in its `load_finished`,
is named with the module, and the others are counted as the
application's:

```
muru.host[98353]: forking worker 0 while 2 other threads are running; they do not exist in the worker: instrumentation module wrapture.muru's thread wrapture-sampler should be stopped in its load_finished, before the fork; start the other from a post_fork hook instead
```

## The `preload` setting

`preload` says what the host does with the check. It is a string, in
the project's `[tool.muru]` table or with `--preload` on `muructl run`,
`muructl serve` or `muructl deploy`:

| `preload` | What the host does |
| --- | --- |
| `"auto"` (the default) | Imports the application and forks from it when the check finds nothing; otherwise logs what it found and falls back to per-worker imports |
| `"true"` | Imports the application, and fails the release when the check finds anything, with the line `preload is true, so the import check failing stops the release` |
| `"false"` | Imports nothing and runs no check; each worker imports the application itself |

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
preload = "true"
```

`"true"` stops a release whose import is no longer clean from going
unnoticed in production. `"false"` is for an application that cannot be
made safe to fork from, and for the case on macOS the last section
describes.

## Hooks

Most things that cannot cross the fork are fine made a moment later,
in the worker. A hooks module, named with `hooks` in `[tool.muru]` or
`--hooks`, defines any of these functions, each called with the
[context](../reference/python-api.md#muru-context):

| Hook | Runs |
| --- | --- |
| `on_load` | In the host, once, after the application is imported |
| `pre_fork` | In the host, once, after `on_load` and before the import check and the first fork |
| `post_fork` | In each worker, right after the fork |
| `on_ready` | In each worker, before it takes requests |
| `on_drain` | In each worker when it is told to stop |
| `on_exit` | In each worker after its last request |
| `on_reopen_logs` | In each worker on SIGUSR1 |

So a connection made at import time is closed in `pre_fork` and made
again in the worker, and a background thread is started in `post_fork`:

```python
# shop/hooks.py
from shop import metrics
from shop.db import engine


def pre_fork(context):
    engine.dispose()


def post_fork(context):
    metrics.start_exporter()
```

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
hooks = "shop.hooks"
```

The host's log has a line for each of its hooks the module defines,
once it returns, such as `on_load hook ran in 500 ms`, after the
`preloaded` line. With per-worker imports, `on_load` and `pre_fork` run
in each worker before its `post_fork`, so the same hooks module works
with every `preload`.
An exception in `on_load`, `pre_fork`, `post_fork` or `on_ready` stops
that process, with its traceback in the log; one in the other three is
logged and the worker carries on. The line names the hook, from the host
and from a worker alike:

```
muru.host[41210]: the on_load hook failed
muru.worker[0]: worker 0 failed to start: the post_fork hook failed: RuntimeError: no database
```

A factory called in each worker that raises is named the same way, as
`the factory shop.app:create failed`.

Callbacks registered with `atexit` during the import run in every
worker as it stops. A temporary directory made at import time and
removed by such a callback is therefore removed when the first worker
stops, while the others still use it: make it in `post_fork` instead.

An entrypoint that is a factory, `factory = true`, is called in each
worker after `post_fork`, so what it opens belongs to the worker.
[Lifecycle hooks](../reference/python-api.md#lifecycle-hooks) in the
Python API reference has each hook's exact place.

## Modules loaded on first use

Some modules are imported only when a request first needs them, such as
a view module a framework imports when it first resolves a URL to it.
Each worker then loads the module for itself, on a request. The
MODULES column of [`muructl debug status`](../howto/debugging.md#status)
counts them for each worker, and the [toolbar](../howto/toolbar.md)'s
Timing panel shows which a request loaded.

`preload_modules` has the host import them before the fork, after the
entrypoint and its mounts and before the `on_load` hook, under the
import check:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
preload_modules = ["shop.views.reports", "openpyxl"]
```

A module in the list that cannot be imported fails the load. With
per-worker imports, each worker imports the list before it serves.
[Deferring imports](../howto/lazy-imports.md) does the opposite, keeping
a module out of the host's import until a request uses it, and its
import report says which modules to list here.

## Apple's system frameworks after the fork

On macOS, a worker can be ended by Apple's system frameworks when it
uses them after the fork. The worker exits with SIGABRT, the host's log
says it `exited with signal SIGABRT, restarting`, and the worker started
in its place is ended the same way at its first such request. The
worker's output has Apple's message about `fork()`:

```
objc[83413]: +[Swift.__SharedStringStorage initialize] may have been in progress in another thread when fork() was called. We cannot safely call it or ignore it in the fork() child process. Crashing instead. Set a breakpoint on objc_initializeAfterForkError to debug.
```

macOS does not support using these frameworks in a child forked from a
process that has had another thread at any time, even one that has
ended. Muru starts no thread in the host, but an import can start one
and end it, as importing `grpc` does, and the import check does not
report a thread that has ended. Muru sets up libnotify, which an account
lookup uses, before the first fork, so that lookup is safe. The proxy
lookup that `requests` and `urllib` make before they connect is not:
after the host has imported `grpc`, or another module whose native
library uses these frameworks from a thread of its own, a worker that
makes an outgoing request is ended. Making the same call in a `pre_fork`
hook moves the crash elsewhere rather than preventing it.

For such an application on macOS, set `preload` to `"false"`:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
preload = "false"
```

or give `--preload false` to `muructl run` or `muructl deploy`. Each
worker then imports the application itself and sets the frameworks up
in its own process, whatever the application imports and calls, at the
cost of the shared memory and each worker's import time.

For the proxy lookup alone, `NO_PROXY` in the application's environment,
covering the hosts it calls, makes `requests` and `urllib` connect to
those hosts without looking up the system's proxy settings.

This happens on macOS alone; the
[platforms reference](../reference/platforms.md) lists it among the
differences from Linux.
