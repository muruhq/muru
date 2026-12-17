# How Muru works

Muru serves a Python web application with a few processes, each with a
job of its own. This page describes the parts, the path a request takes
through them, the ways of running them, releases and configuration. The
pages listed at the end go further.

## The parts

```mermaid
flowchart LR
  C[Clients] -->|HTTP and TLS| E[Edge]
  E -->|worker link| W1[Worker]
  E -->|worker link| W2[Worker]
  H[Host] -. fork .-> W1
  H -. fork .-> W2
  D[Controller] -->|routing| E
  D -->|start, stop, scale| H
```

**The edge** accepts client connections. It speaks HTTP/1.1 and HTTP/2,
terminates TLS, matches each request to a virtual host and a route, and
forwards it to a worker. Some requests it answers itself: it serves
static files, sends redirects and error pages, compresses responses and
passes requests on to other HTTP servers. The edge is written in Rust
and runs no Python.

**The host** imports your application once and forks **workers** from
it. It first checks that the import left behind no connection, thread or
child process that a fork would break, and when one did, each worker
imports the application itself instead. Each worker is a process with a
Python interpreter, your application imported, and a small Rust layer
that talks to the edge. A WSGI application runs on a pool of threads in
each worker, an ASGI application on an event loop. The host replaces a
worker that exits, and a log relay beside it writes their output.
[Process models, threads and the GIL](process-models.md) and
[Preload and fork safety](preload.md) say more.

**The controller** decides what runs: which releases exist, how many
workers each has, and which release each request goes to. It tells the
hosts what to start and stop, gives the edge its routing, and serves the
admin API that `muructl` and the dashboard use. It is never on the path
a request takes.

`muructl status --processes` shows the parts as a tree. Under
`muructl run`, whose one process holds the controller and the edge, it
looks like this:

```console
$ muructl status --processes
edge  0.5 req/s  0 err/s  p50 3.1 ms  p95 9.4 ms  in flight 0  ws 0  conns 1  tls 0/s  in 0B/s  out 118B/s

PID    ROLE           WHAT                          UP    CPU      RSS   REQ/S   BUSY   QUEUE      P95   GIL/LAG
4100   run            controller and edge, :8080   12m   1.1%   24.0MB
4105   └─ host        app:application (r1)         12m   0.0%   71.0MB     0.5    0/8       0   9.4 ms    0.1 ms
4106      ├─ relay    output to muructl            12m   0.0%    7.0MB
4107      ├─ worker   worker 0                     12m   3.0%   96.0MB     0.3    0/4           9.4 ms    0.1 ms
4108      └─ worker   worker 1                     12m   2.8%   95.0MB     0.2    0/4           8.8 ms    0.1 ms
```

## The path a request takes

1. The edge accepts the connection, completes the TLS handshake and
   reads the request head, applying the request limits and the trusted
   proxy headers.

2. The edge matches the request to a virtual host and a route. A route
   the edge serves itself ends here.

3. For an application, the edge chooses a release by the traffic
   policy, a worker group by the request's path, and the worker in that
   group with the most free threads, or for a request that runs on an
   event loop the fewest requests on its loop. When every slot is
   taken, the request waits in the edge for the first slot to free on
   any of the group's workers, up to its queue timeout.

4. The request crosses a private link to the worker: the method, path
   and headers already parsed, then the body as it arrives, at the pace
   the application reads it.

5. In the worker, a thread or the event loop runs the application,
   which sees an ordinary WSGI environ or ASGI scope.

6. The response comes back the same way, and the edge writes it to the
   client at the client's pace. A file the application returns is sent
   by the edge from the file, without passing through the worker.

[The worker protocol](worker-protocol.md) describes the link.

## Three ways to run the same parts

- **`muructl run`** serves an application while you develop it. One
  process holds the controller and the edge, and starts a host and
  workers for the application. A change to the code starts a new
  release, which takes over when it is ready.
  [Run your first WSGI app](../tutorials/first-wsgi-app.md) starts here.

- **The daemon**, started with `muructl daemon start`, serves
  applications on a machine. The daemon is the controller, and starts
  the edge as a process of its own and a host for each release. When
  the daemon restarts, the edge and the hosts keep serving, and it takes
  them over again. [The daemon](../howto/daemon.md) describes it.

- **`muructl serve`** runs one application in a container. As under
  `muructl run`, one process holds the controller and the edge, here set
  for production, with the probes and metrics on a port of their own.
  [Serve your app in a container](../tutorials/serving-in-a-container.md)
  starts here, and [In a container](../howto/containers.md) describes it.

## Releases

A release is the application's code with the settings fixed when it was
created: its entrypoint, its interpreter, its workers and the rest.
Under the daemon, each deploy makes a new release, which starts beside
the one serving, with a host and workers of its own. Traffic moves to it
once it is ready, all at once or a share at a time under a rollout, and
a release that fails to start never takes any. The old release is kept
warm for a while, so a rollback moves traffic back at once. Moving
traffic, for a switch, a canary or a rollback, changes only where the
edge sends requests, and restarts no process.
[Releases and traffic policies](releases-and-traffic.md) says more.

## Configuration

Configuration comes in three kinds:

- **Project settings** say what a release of the code is: its
  entrypoint, its workers, its static files. They live in `[tool.muru]`
  in `pyproject.toml`, or in `muru.toml`, and change with the code. A
  `muru.local.toml` beside them holds a developer's own settings for
  `muructl run`.

- **The daemon's configuration** says how the daemon runs: its
  addresses, limits, logs and metrics. It is one file, changed with
  `muructl daemon config`.

- **Deployments** say what the daemon serves: the applications, their
  settings on this machine, their releases and routes. They live in the
  daemon's state, changed by commands such as `muructl deploy` or files
  given to `muructl apply`.

`muructl run` takes its settings from the project, `muru.local.toml`
and its flags, and `muructl serve` from the project, `MURU_SERVE_`
environment variables and its flags. Neither has a daemon configuration
or deployments. [Three kinds of configuration](configuration.md) says
more.

## Going further

The pages of this section, in an order for reading:

```{toctree}
:maxdepth: 1

process-models
preload
configuration
releases-and-traffic
scaling
worker-protocol
```
