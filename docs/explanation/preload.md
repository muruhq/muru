# Preload and fork safety

Muru imports your application once, in a host process, and forks workers
from it. This page explains why, what can go wrong when an import does too
much, and how Muru notices before it bites.

## Why import once

A worker that imports the application itself spends seconds on imports and
holds its own copy of every module. Forking from a host that has already
imported everything gives each worker those modules for the price of a
fork, shared through copy-on-write memory. Replacing a worker is therefore
cheap, and many workers do not cost many times the memory.

The catch is the fork itself. A fork copies memory but not the things that
live outside it: a socket is a kernel object shared by both processes, a
thread exists only in the process that started it, and a child process has
one parent. An import that opened a database connection, started a
background thread or launched a helper process leaves the workers with a
connection two processes think they own, a thread that silently does not
exist, or a child nobody reaps. These bugs are intermittent, and they show
up in production rather than on the first request.

## The import check

Muru does not take the advice on trust. In the default mode, `preload =
auto`, the host imports the application inside a recorder that notes every
file descriptor, thread and child process the import leaves behind, and
attributes each to the module whose import created it. If the import is
clean, the host forks from it. If it is not, the terminal says exactly what
was found and what to do:

```
muru.host[98353]: preload: the import of shop.db left a connected socket (fd 7, to 127.0.0.1:5432); close it in a pre_fork hook and reopen it in post_fork, or open it lazily on first use
muru.host[98353]: preload: falling back to per-worker imports, which costs slower worker replacement and no shared memory; set preload to false to silence this
```

and the host starts over with each worker importing the application
itself, which is always safe. The application runs either way; what you
lose in the fallback is the fast restart and the shared memory, and the
message tells you how to get them back.

The check looks for:

- sockets and pipes still open after the import, with the peer address
  when it can be read, which catches database connections, Redis clients,
  message queue consumers and the pipes of helper processes;
- threads started during the import, which catches schedulers, metrics
  exporters and connection pool reapers started at module level, each
  Python thread named as `threading` has it and with the module its code
  is in, and a thread running an instrumentation module's code put down
  to that module rather than to the application;
- child processes, which catches anything launched with `subprocess` or a
  multiprocessing pool at import time.

An event loop created at import time is caught through the descriptors it
opens.

## The three modes

| `--preload` | Behaviour |
| --- | --- |
| `auto` (default) | Preload when the import check passes; otherwise fall back to per-worker imports and say so |
| `true` | Preload, and fail to start when the check does not pass. For production, where a silent fallback would hide a regression |
| `false` | Import in every worker, without the check. For applications that cannot be made fork-safe, or to silence the message |

The same setting lives in a project's `[tool.muru]` table.

## Modules loaded on first use

Some modules are only imported when a request first needs them: a
framework imports a view module the first time it resolves a URL, and an
`import` inside a function runs when the function is first called. Such
a module is loaded in each worker separately, after the fork, and its
time goes to whichever request needs it first. The
[toolbar](../howto/toolbar.md)'s Timing panel shows the modules a
request loaded this way and what imported them, and `muructl debug
status` counts the modules each worker has loaded since the fork.

`preload_modules` lists modules for the host to import before the fork:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
preload_modules = ["shop.views.reports", "openpyxl"]
```

The host imports them in order after the entrypoint and the mounts, and
before the `on_load` and `pre_fork` hooks, under the import check like
the rest of the load, so a module that opens a connection as it is
imported is reported as the entrypoint would be. A module that cannot be
imported fails the load, as an entrypoint that cannot be imported does,
and `muructl check` imports the list and reports it. With per-worker
imports, after the fallback or with `preload = false`, each worker
imports the list as part of its own load, before it serves. The list is
the release's: every worker group's workers have the modules, whichever
mounts the group serves.

A release's table for `muructl apply` takes `preload_modules` too, which
replaces the list in the source's `[tool.muru]` table, and
`--print-config` shows the list and where it came from.

The other way round, [`lazy_imports`](../howto/lazy-imports.md) defers a
module the application imports as it loads, so the host does not load
it before the fork and a worker loads it only when a request first uses
it.

## Hooks: doing it at the right time

Most things that are wrong at import time are right a moment later. A hooks
module, named with `--hooks` or in `[tool.muru]`, can define any of these
functions, each taking the context described below:

| Hook | Runs | Use it for |
| --- | --- | --- |
| `on_load` | once in the host, after the import | checks and warm-up that are safe to share |
| `pre_fork` | once in the host, after `on_load` and before the import check and the first fork | closing anything that must not cross the fork, so the check does not report it |
| `post_fork` | in each worker, right after the fork | opening connections, starting threads, seeding random state |
| `on_ready` | in each worker, before it takes requests | signalling readiness to something else |
| `on_drain` | in each worker when it is told to stop, before in-flight requests finish | stopping background work |
| `on_exit` | in each worker after its last request, before its `atexit` callbacks | flushing and closing |
| `on_reopen_logs` | in each worker on SIGUSR1 | log rotation |

So a connection pool created at import time becomes: create it lazily, or
close it in `pre_fork` and open it in `post_fork`. A background thread
becomes: start it in `post_fork`. When the fallback to per-worker imports is
in effect, `on_load` and `pre_fork` run in each worker before its
`post_fork`, so hooks behave the same in both modes. An exception in a hook
stops the worker, and the terminal says which hook and why.

The host's log follows the same order. It says `preloaded APP in 6 ms`
once the application is imported, with the import's own time, and only
then runs `on_load`, so what the hook prints comes after that line. Each
of the host's hooks the module defines then has a line of its own once
it returns, `on_load hook ran in 500 ms` and `pre_fork hook ran in 2 ms`,
so a slow hook is not taken for a slow import.

Callbacks registered with `atexit` run in each worker as it stops, after
the `on_exit` hook and while the event loop still runs, and in a worker
that fails to start. Callbacks registered during preload run in every
worker, as those registered after the fork do. Anything created during
preload and cleaned up from `atexit` is therefore cleaned up by the first
worker to exit, while the others are still using it: a
`tempfile.TemporaryDirectory` made at import time is deleted when the
first worker stops. Create such things in `post_fork` instead. A worker
does not wait for its non-daemon threads when it stops; a callback can
stop and join a thread of its own.

## Apple's system frameworks after the fork

On macOS a worker forked from the host has only the thread that forked
it, and a copy of the state Apple's system frameworks had in the host:
their locks, their one-time setup and their connections to system
services. Muru starts no thread in the host, but the host may have had
other threads before it forks: a module can start a thread while it
imports and end it again, as `grpc` does, and the import check does not
report a thread that is no longer running. macOS does not support using
those frameworks in a child forked from a process that has had another
thread at any time, even one that has since ended. Some of them check,
and end the worker when it uses them. This happens on macOS alone.

Which call ends a worker depends on what the application imports in the
host. Muru sets up libnotify, which an account lookup uses, before the
host forks its first worker, so a worker is not ended for that. The
proxy lookup that `requests` and `urllib` make before they connect is
not covered: after the host has imported `grpc`, or another module whose
native library uses Apple's frameworks from a thread of its own, a
worker that makes an outgoing request is ended by the Objective-C
runtime. Making the same call in the host before the fork, in a
`pre_fork` hook for instance, does not prevent this: the workers crash
in another place instead.

The worker exits with SIGABRT, the host's log says it `exited with
signal SIGABRT, restarting`, and the worker started in its place is
ended the same way at its first such request. The worker's output has
Apple's message about `fork()`, naming the class whose setup it
stopped:

```
objc[83413]: +[Swift.__SharedStringStorage initialize] may have been in progress in another thread when fork() was called. We cannot safely call it or ignore it in the fork() child process. Crashing instead. Set a breakpoint on objc_initializeAfterForkError to debug.
```

Set `preload` to `false` for such an application on macOS:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
preload = "false"
```

or give `--preload false` to `muructl run` or `muructl deploy`. Each
worker then imports the application itself after the fork, so the
frameworks are set up in the worker that uses them, and this works
whatever the application imports and calls. What it costs is the memory the workers would share and the
time each worker takes to import the application when it starts.

For the proxy lookup alone there is a narrower way out: `NO_PROXY`, set
in the application's environment to cover the hosts it calls, makes
`requests` and `urllib` connect to those hosts without looking up the
system's proxy settings.

## Knowing where you are

`muru.context()` returns a small object saying where the current code runs:
the application name, the release, the worker's index (or `None` in the
host), the interface and the process model. It is safe to call outside Muru
too, where it returns development defaults, so library code can call it
unconditionally. Hooks receive the same object.

## Factories

If your entrypoint is a factory, a function that builds the application,
`--factory` (or `factory = true` in `[tool.muru]`) calls it in each worker
after `post_fork`. That is the fork-safe default, since whatever the
factory opens then belongs to the worker. `factory_phase = "host"` calls it
once in the host instead, when the factory is known to be clean and the
build is expensive enough to be worth sharing.

## What the daemon adds

In production the same host code runs under the daemon, with releases that
can run side by side. The import check is the reason `auto` is the default
everywhere: an import that is not fork-safe is reported on the laptop, not
discovered on the server. The design specification's
[section 6.1 and 6.2](../project/design/06-python-runtime.md) describe the
host lifecycle and the fork sequence in full, including the garbage
collector handling that keeps forked memory shared.
