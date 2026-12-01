# Workshops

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

## Meet Muru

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

## Developing with muructl run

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

## On your own machine

The [muru-workshops repository](https://github.com/muruhq/muru-workshops)
says how to run the workshops locally and how to subscribe to them from
your own JupyterLab.
