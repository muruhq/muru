# Blog posts and workshops

Blog posts show Muru at work, with the commands and what they print, and
workshops let you try it in a browser.

## The blog posts

The guide
[Hosting Python web applications with Muru](https://grahamdumpleton.me/guides/hosting-python-with-muru/)
is the up-to-date list of the posts on Muru. The posts below are in the
guide's order.

### Where it started

- [Twenty years of mod_wsgi, and what comes next](https://grahamdumpleton.me/posts/2026/11/twenty-years-of-mod-wsgi/):
  where Muru came from and what it is meant to become, a system for
  hosting WSGI and ASGI applications and gRPC services from a laptop
  through to production.

### A first look

- [A first look at Muru](https://grahamdumpleton.me/posts/2026/11/a-first-look-at-muru/):
  `muructl run` serving a first WSGI application, with its startup
  lines, the access log, the error page for a browser and for an API
  client, and a reload where a broken import leaves the previous release
  serving.

- [Muru: looking inside the workers](https://grahamdumpleton.me/posts/2026/11/muru-looking-inside-the-workers/):
  a soft timeout, the requests in flight, and a worker's stacks,
  profile, trace and memory with `muructl debug`, and a `breakpoint()`
  attached to from another terminal.

### How it is put together

- [Muru: how it fits together](https://grahamdumpleton.me/posts/2026/11/muru-how-it-fits-together/):
  the processes of a development run, the edge, the host and its
  workers, the path a request takes through them, and how the parts are
  arranged under the daemon and in a container.

- [Muru: import once, fork many](https://grahamdumpleton.me/posts/2026/11/muru-import-once-fork-many/):
  the host importing the application once and forking the workers, the
  import check that falls back to an import in each worker, the hooks
  around the fork, and the process and thread settings.

### Features

- [Muru: HTTPS in development](https://grahamdumpleton.me/posts/2026/11/muru-https-in-development/):
  `muructl run --https` with a development certificate, HTTP/2 over TLS,
  more host names on the certificate, and HTTPS only.

- [Muru: WSGI and ASGI together](https://grahamdumpleton.me/posts/2026/11/muru-wsgi-and-asgi-together/):
  a Flask view handing WebSockets to an ASGI handler, an ASGI
  application mounted beside a WSGI one in the same workers, and a gRPC
  mount.

### The daemon

- [Muru: releases, not restarts](https://grahamdumpleton.me/posts/2026/11/muru-releases-not-restarts/):
  the daemon deploying each change as a release, a failed release
  leaving the old one serving, a switch with no failed requests,
  rollback, previews and a blue/green switch, and the daemon stopped and
  started again with its hosts kept.

- [Muru: canaries without a service mesh](https://grahamdumpleton.me/posts/2026/11/muru-canaries-without-a-service-mesh/):
  a canary through 10% and 50% of the traffic judged by gates, a bad
  release rolled back on its own, steps approved by hand, and a cookie
  that keeps each client on one release.

### Containers

- [Muru: a better tenant in a container](https://grahamdumpleton.me/posts/2026/11/muru-a-better-tenant-in-a-container/):
  `muructl serve` as a container's main process, an image built with
  `muructl build`, the container's CPU and memory limits, the memory
  guard, probes on the admin port and the shutdown budget.

- [Muru: working with Kubernetes, not around it](https://grahamdumpleton.me/posts/2026/11/muru-working-with-kubernetes-not-around-it/):
  a Deployment with probes on the admin port, a shutdown delay under
  which a rolling update refuses no connections, a HorizontalPodAutoscaler
  scaling on Muru's capacity metric, and a migration run as a Job.

### Scaling

- [Muru: scaling from what the workers report](https://grahamdumpleton.me/posts/2026/11/muru-scaling-from-what-the-workers-report/):
  the daemon's scaling policy in its two modes, `muructl scale status`
  with a diagnosis of each worker group, and the events that say why
  it scaled.

- [Muru: scaling to zero](https://grahamdumpleton.me/posts/2026/11/muru-scaling-to-zero/):
  a release with no workers forking one for the next request, a host
  stopped when idle and started again by a request, and a worker budget
  shared between applications.

### Overlays

- [Muru: overlays on a schedule](https://grahamdumpleton.me/posts/2026/11/muru-overlays-on-a-schedule/):
  overlays applied from files, a read-only mode on a schedule,
  maintenance mode with its own page, a cutover to a pinned release at a
  set time, and a deploy freeze.

- [Muru: noticing and responding](https://grahamdumpleton.me/posts/2026/11/muru-noticing-and-responding/):
  client classes and rate limits for crawlers, conditions over Muru's
  own figures, an overlay a condition turns on, and a webhook that
  activates overlays.

### Development tools

- [Muru: a toolbar on every page](https://grahamdumpleton.me/posts/2026/11/muru-a-toolbar-on-every-page/):
  `muructl run --toolbar` adding a toolbar to every HTML page with each
  request's timings, routing, response, logs and hints, and
  `muructl debug request` printing the same record.

- [Muru: tracing in the toolbar](https://grahamdumpleton.me/posts/2026/11/muru-tracing-in-the-toolbar/):
  each request's calls, SQL queries and outbound requests traced with
  wrapture and shown in the toolbar, hints that find an N+1 query, and
  the fix seen in the next release.

- [Muru: when lazy imports help](https://grahamdumpleton.me/posts/2026/11/muru-when-lazy-imports-help/):
  the import report and its advice, imports deferred with
  `__lazy_modules__`, modules preloaded in the host, and the import
  times a page and a worker see.

### Coding agents

- [Muru: working with coding agents](https://grahamdumpleton.me/posts/2026/11/muru-working-with-coding-agents/):
  `muructl mcp serve` giving a coding agent Muru's operations as tools,
  a skill installed in the project, and an agent deploying a broken
  release, finding a deadlock in the worker stacks, rolling back and
  deploying a fix.

## The workshops

The workshops are guided JupyterLab sessions that run Muru in the
browser, with nothing to install. The instructions are in a side panel
with actions you click to run each step, and each workshop checks what
you have done as you go. Start them on
[Binder](https://mybinder.org/v2/gh/muruhq/muru-workshops/main?urlpath=lab),
with no account, or in
[GitHub Codespaces](https://codespaces.new/muruhq/muru-workshops?quickstart=1),
with a GitHub account.

The workshops are in two collections, each numbered in the order to take
them.

### Meet Muru

What Muru does while you develop, and how its daemon deploys releases
without downtime.

1. **Where Muru fits among Python web servers**: how serving a Python
   application is divided into parts, then a small WSGI application
   under `muructl run`, the edge, host and worker processes that serve
   it, and what happens when a request or a worker fails.

2. **Serve an app and read what it tells you**: a Flask application
   under `muructl run`, its startup lines, the access log and its
   errors-only mode, output tagged by worker, the error page for a
   browser and for an API client, and the dashboard.

3. **Reload, HTTPS and HTTP/2 on your laptop**: a reload in development
   with no request refused, a syntax error that leaves the previous
   release serving, then HTTPS with a development certificate and
   HTTP/2 over TLS.

4. **Import once, fork safely**: what a fork leaves behind when an
   application opens a socket and starts a thread at import, how Muru's
   import check finds both, and a `post_fork` hook that lets the workers
   be forked from a preloaded host again.

5. **Processes, threads and the GIL**: Muru's process and thread
   settings, and a view that waits and a view that computes measured
   under one thread, eight threads and two processes.

6. **WSGI and ASGI from one server**: a Flask application and a FastAPI
   application mounted in one release, in the same worker processes,
   and WebSockets from a browser pane and the terminal.

7. **Deploy without dropping a request**: the daemon, a deploy and an
   instant rollback under a steady stream of requests with none
   unanswered, and the processes behind them.

8. **Canary a release and let it roll back**: a held release previewed
   by header, a canary through 10% and 50% that is promoted, and a
   release with a bug whose error rate gate rolls it back on its own.

9. **What you would have put nginx in front for**: static files,
   precompressed variants, compression, a file the application names,
   the site's own error pages and maintenance mode, from one
   configuration file.

10. **Try Muru without changing your deployment**: an existing gunicorn
    command run unchanged under the daemon, Muru's own workers beside it
    given the traffic by a canary, and an instant rollback.

### Developing with muructl run

A Flask, Django or FastAPI project taken through development under
`muructl run`. Workshops 2 to 4 can be taken in any order, or only the
one for your framework.

1. **Keep the run settings with the project**: a long `muructl run`
   command line moved into the project's `[tool.muru]` and
   `[tool.muru.run]` tables and `muru.local.toml`, a flag that wins for
   one run, and what `--print-config` writes for the daemon.

2. **A Flask project under muructl run**: an application factory, a
   database pool per worker, `app.logger` at `INFO`, Muru's error page
   through `FLASK_PROPAGATE_EXCEPTIONS`, and Flask's static files.

3. **A Django project under muructl run**: `wsgi.py` as `startproject`
   wrote it, the admin's styles through `staticfiles_urlpatterns()`,
   Django's debug page beside Muru's error page, and the same project
   from `asgi.py`.

4. **FastAPI and Starlette on the event loop**: the lifespan in each
   worker, where `async def`, plain `def` and `asyncio.to_thread` run
   and how many of each at once, `--sync-threads`, and a blocking call
   that the loop stall timeout ends.

5. **Hooks from load to exit**: all seven hooks printing where they
   run, at startup, through a reload, on `SIGUSR1`, without a preload,
   and around an ASGI lifespan.

6. **Reload and HTTPS beyond the defaults**: templates and data counted
   as source, a request in flight during a reload, another name on the
   development certificate, `--https-only`, a certificate from a local
   CA, and every flag moved into the project's run table.

7. **When a request hangs**: the soft timeout and where it says the
   request was, the hard timeout for code that swallows it, the GIL
   stall timeout for a worker stuck in C, and an access log of only what
   needs attention.

8. **Stop a request at a breakpoint**: `breakpoint()` in a request, the
   worker waiting for a debugger with the timeouts standing aside,
   `muructl debug attach` from another terminal, and a session in a
   worker with no breakpoint waiting.

### On your own machine

The [muru-workshops repository](https://github.com/muruhq/muru-workshops)
says how to run the workshops locally and how to subscribe to them from
your own JupyterLab.
