# Learning Muru

This page is for someone new to Muru. It suggests an order in which to
read the documentation, in eight stages that build on one another. The
tutorials are lessons, each done from start to finish, and the how-to
guides are recipes for a task, to read once the lesson has shown the
way. The [blog posts](blog-posts.md) and [workshops](workshops.md) show
the same ground another way, and each stage names the ones that go with
it.

## 1. What Muru is

After this stage you can say what the parts of Muru are, what each
does with a request, and how `muructl run`, the daemon and
`muructl serve` arrange them.

- [How Muru works](how-it-works/index.md): the edge, the host and its
  workers, the controller, releases and the three kinds of
  configuration.

You are ready to move on when you can say which process accepts a
request, which one runs your code, and which one decides what runs.

Blog posts:
[Twenty years of mod_wsgi, and what comes next](https://grahamdumpleton.me/posts/2026/11/twenty-years-of-mod-wsgi/)
and
[Muru: how it fits together](https://grahamdumpleton.me/posts/2026/11/muru-how-it-fits-together/).
Workshop:
[Where Muru fits among Python web servers](workshops.md#meet-muru).

## 2. Serving your app with `muructl run`

After this stage you can serve your own application while you develop
it, over HTTP and HTTPS, with its settings kept in the project.

- [Run your first WSGI app](tutorials/first-wsgi-app.md): install
  muructl and serve a small application.

- [Your first Django site](tutorials/first-django-site.md) or
  [Run an ASGI app with WebSockets](tutorials/asgi-websockets.md),
  whichever is closer to your application.

- [Flask and Django](howto/flask-and-django.md),
  [Starlette and FastAPI](howto/starlette-and-fastapi.md) and
  [ASGI applications](howto/asgi.md): your framework.

- [Settings for muructl run](howto/run-settings.md): flags and the
  project's `[tool.muru]` table.

- [Interpreters and environments](howto/interpreters.md): the Python and
  the environment your application runs on.

- [Environment variables](howto/environment.md): the variables your
  processes are given.

- [Static files](howto/static-files.md): directories the edge serves.

- [HTTPS in development](howto/https.md): a local certificate and
  HTTP/2.

An application that already runs under gunicorn can be moved across with
[From gunicorn to Muru](tutorials/from-gunicorn.md), once you have done
stages 4 and 7.

You are ready to move on when your own application runs under
`muructl run` with its settings in its `pyproject.toml`.

Blog posts:
[A first look at Muru](https://grahamdumpleton.me/posts/2026/11/a-first-look-at-muru/),
[Muru: HTTPS in development](https://grahamdumpleton.me/posts/2026/11/muru-https-in-development/)
and
[Muru: WSGI and ASGI together](https://grahamdumpleton.me/posts/2026/11/muru-wsgi-and-asgi-together/).
Workshops:
[Serve an app and read what it tells you](workshops.md#meet-muru),
[Reload, HTTPS and HTTP/2 on your laptop](workshops.md#meet-muru),
[WSGI and ASGI from one server](workshops.md#meet-muru),
[Keep the run settings with the project](workshops.md#developing-with-muructl-run),
[A Flask project under muructl run](workshops.md#developing-with-muructl-run),
[A Django project under muructl run](workshops.md#developing-with-muructl-run),
[FastAPI and Starlette on the event loop](workshops.md#developing-with-muructl-run)
and
[Reload and HTTPS beyond the defaults](workshops.md#developing-with-muructl-run).

## 3. Looking inside while developing

After this stage you can see what each request did, find a slow or
failing one, and look into a worker while it runs.

- [Debugging a page](tutorials/debugging-a-page.md): the toolbar and the
  record of each request.

- [A slow request](tutorials/a-slow-request.md): timeouts, a request in
  progress and a profile.

- [Inspecting requests in development](howto/toolbar.md): the toolbar
  and the request records.

- [The dashboard](howto/dashboard.md): workers, requests and latency in
  a browser.

- [Inspecting workers](howto/debugging.md): stacks, profiles, memory and
  a debugger.

- [Logging](howto/logging.md): application output and access logs.
- [Request filters](howto/request-filters.md): saying which requests the
  access log writes.

- [Check Muru itself](howto/doctor.md): what is wrong with Muru rather
  than your application.

- [Tracing with wrapture](howto/tracing.md), to go further: each
  request's calls and queries as a tree.

You are ready to move on when you can tell from the toolbar or from
`muructl debug` where a slow request spends its time.

Blog posts:
[Muru: looking inside the workers](https://grahamdumpleton.me/posts/2026/11/muru-looking-inside-the-workers/),
[Muru: a toolbar on every page](https://grahamdumpleton.me/posts/2026/11/muru-a-toolbar-on-every-page/)
and
[Muru: tracing in the toolbar](https://grahamdumpleton.me/posts/2026/11/muru-tracing-in-the-toolbar/).
Workshops:
[When a request hangs](workshops.md#developing-with-muructl-run)
and
[Stop a request at a breakpoint](workshops.md#developing-with-muructl-run).

## 4. The daemon on your own machine

After this stage you can run the daemon on your own machine, deploy
releases to it, roll back, and serve a working copy through it.

- [Deploy with the daemon and roll back](tutorials/deploy-and-roll-back.md):
  a first deploy, a release that fails and a rollback.

- [Develop behind your local daemon](tutorials/developing-behind-a-daemon.md):
  a project deployed as a snapshot, its directory served through the
  daemon as a detour, changed, broken and fixed, then deployed and
  rolled back.

- [Move to a new Python version](tutorials/a-new-python-version.md):
  the same source on 3.13 and on the free-threaded 3.14t, side by side,
  with the traffic moved to the new one and rolled back.

- [Developing locally with Muru](howto/local-development.md): the
  recommended way to use Muru on your own machine: `muructl run` and a
  detour for development, the daemon for finished work deployed as
  snapshots, and how a project moves between them.

- [The daemon](howto/daemon.md): starting it and deploying
  applications.

- [See what Muru is running on a machine](howto/instances.md): the
  daemons, runs and serves on a machine.

- [Develop behind a local daemon with a detour](howto/detours.md): your
  working copy served as a release.

- [Commands and files](howto/commands-and-files.md): a node run by
  command, from files, or both.

- [Three kinds of configuration](how-it-works/configuration.md): project
  settings, the daemon's configuration and deployments.

You are ready to move on when you can deploy a release, see a broken one
kept from traffic, and roll back.

Blog post:
[Muru: releases, not restarts](https://grahamdumpleton.me/posts/2026/11/muru-releases-not-restarts/).
Workshops:
[Deploy without dropping a request](workshops.md#meet-muru)
and
[Try Muru without changing your deployment](workshops.md#meet-muru).

## 5. Commands and services

After this stage you can run commands and migrations with a release,
keep services running beside it, and give it its directories and
credentials.

- [Commands and migrations](tutorials/commands-and-migrations.md): a
  command, a migration as a gate, and a run on a schedule.

- [A background service beside your app](tutorials/a-background-service.md):
  a worker sharing a place and a secret with the application, under
  `muructl run` and the daemon, and across a deploy.

- [Running commands](howto/commands.md): commands with a release's
  interpreter, environment and settings.

- [Services](howto/services.md): commands the daemon keeps running.

- [Database migrations](howto/migrations.md): a schema two releases
  share.

- [Named places](howto/places.md): directories declared by name and
  bound on each machine.

- [Secrets](howto/secrets.md): credentials kept out of the
  configuration.

You are ready to move on when a deploy runs your migration before the
release takes traffic.

## 6. Workers and scaling

After this stage you can choose the processes and threads for an
application, keep its workers healthy, and have the daemon scale them
with demand.

- [Scaling under load](tutorials/scaling-under-load.md): a scaling
  policy under load, and down to zero.

- [Process models, threads and the GIL](how-it-works/process-models.md):
  what runs your code in the workers.

- [Preload and fork safety](how-it-works/preload.md): the import in the
  host and what a fork leaves behind.

- [Worker groups](howto/worker-groups.md): processes and threads for
  parts of an application.

- [Scaling](howto/scaling.md): workers added and drained with demand.

- [How scaling decides](how-it-works/scaling.md): what the autoscaler
  reads each second, and how it grows and shrinks a group.

- [Memory limits](howto/memory.md): workers that grow too large.

- [Timeouts](howto/timeouts.md): requests and workers that run too
  long.

- [Worker recycling](howto/recycling.md): workers replaced after a number of
  requests or a lifetime.

- [Deferring imports](howto/lazy-imports.md): imports deferred to first
  use.

- [A worker that needs a resource to itself](howto/exclusive-workers.md):
  one worker at a time.

You are ready to move on when you can read `muructl scale status` and
say what limits a worker group.

Blog posts:
[Muru: import once, fork many](https://grahamdumpleton.me/posts/2026/11/muru-import-once-fork-many/),
[Muru: when lazy imports help](https://grahamdumpleton.me/posts/2026/11/muru-when-lazy-imports-help/),
[Muru: scaling from what the workers report](https://grahamdumpleton.me/posts/2026/11/muru-scaling-from-what-the-workers-report/)
and
[Muru: scaling to zero](https://grahamdumpleton.me/posts/2026/11/muru-scaling-to-zero/).
Workshops:
[Import once, fork safely](workshops.md#meet-muru),
[Processes, threads and the GIL](workshops.md#meet-muru)
and
[Hooks from load to exit](workshops.md#developing-with-muructl-run).

## 7. Moving traffic between releases

After this stage you can move traffic to a new release a share at a
time, judged by gates, and change what a site does while something
holds.

- [Your first canary](tutorials/first-canary.md): a canary that rolls a
  bad release back and promotes a good one.

- [Responding to traffic](tutorials/responding-to-traffic.md):
  conditions, and overlays they turn on.

- [Releases and traffic policies](how-it-works/releases-and-traffic.md):
  releases side by side and the traffic between them.

- [Traffic between releases](howto/traffic.md): switching, splitting,
  pinning and previewing.

- [Rollouts](howto/rollouts.md): canaries and blue/green switches judged
  by gates.

- [Upgrading in place on a host with limited memory](howto/upgrading-in-place.md):
  a canary on a node that cannot hold two copies.

- [Conditions](howto/conditions.md): when something holds over Muru's
  own figures.

- [Overlays](howto/overlays.md): configuration laid over the routes by
  hand or on a schedule.

- [Client classes and rate limits](howto/client-classes.md): classifying
  clients and limiting their rates.

You are ready to move on when a canary has rolled a bad release back on
its own.

Blog posts:
[Muru: canaries without a service mesh](https://grahamdumpleton.me/posts/2026/11/muru-canaries-without-a-service-mesh/),
[Muru: overlays on a schedule](https://grahamdumpleton.me/posts/2026/11/muru-overlays-on-a-schedule/)
and
[Muru: noticing and responding](https://grahamdumpleton.me/posts/2026/11/muru-noticing-and-responding/).
Workshop:
[Canary a release and let it roll back](workshops.md#meet-muru).

## 8. Production

After this stage you can run an application on a server under systemd,
or in a container under Docker or Kubernetes.

On a server:

- [Two sites on one node](tutorials/two-sites-on-one-node.md): two sites
  by name, over HTTP and HTTPS.

- [Running under systemd](howto/systemd.md): the daemon as a system
  service.

- [Virtual hosts and TLS](howto/virtual-hosts.md): sites by name, with a
  certificate each.

- [Behind a load balancer or proxy](howto/behind-a-proxy.md): which
  proxies to trust.

- [Per-application users](howto/users.md): the edge and each
  application as a user of its own.

- [Keeping data between releases](howto/data-directory.md): the data
  directory every release shares.

- [Metrics](howto/metrics.md): Prometheus metrics.

- [Events and webhooks](howto/events.md): changes of state and the sinks
  that receive them.

- [Upgrading Muru](howto/upgrading.md): a new version of muructl and the
  daemon.

- [Disk space](howto/disk-space.md): clearing old releases and caches.

- [Run more than one daemon on one machine](howto/named-instances.md):
  named instances.

In a container:

- [Serve your app in a container](tutorials/serving-in-a-container.md):
  an image under Docker and Compose, its health check, a clean stop and
  a new version.

- [In a container](howto/containers.md): an image with `muructl serve`
  as its main process.

- [A Kubernetes Deployment](howto/kubernetes.md): probes, rolling
  updates and sizing in a pod.

You are ready to move on when your application serves from where it is
meant to run, with its metrics and events watched.

Blog posts:
[Muru: a better tenant in a container](https://grahamdumpleton.me/posts/2026/11/muru-a-better-tenant-in-a-container/)
and
[Muru: working with Kubernetes, not around it](https://grahamdumpleton.me/posts/2026/11/muru-working-with-kubernetes-not-around-it/).
Workshop:
[What you would have put nginx in front for](workshops.md#meet-muru).

## As you need them

These pages cover what the edge does and how to extend Muru. Read them
as you need them, in any order.

At the edge:

- [Response compression](howto/compression.md)
- [Request and response headers](howto/headers.md)
- [Custom error pages and maintenance mode](howto/error-pages.md)
- [Uploads](howto/uploads.md)
- [File hints](howto/file-hints.md)
- [Authentication sub-requests](howto/auth-subrequests.md)
- [Internal redirects](howto/internal-redirects.md)
- [HTTP upstreams](howto/upstreams.md)
- [Managed HTTP servers](howto/managed-servers.md)
- [Connections and keep-alive](howto/connections.md)
- [gRPC services](howto/grpc.md)
- [Mounts](howto/mounts.md)
- [Handing requests between WSGI and ASGI](howto/handoff.md)
- [The worker protocol](how-it-works/worker-protocol.md)

Extending Muru:

- [Adding panels to the toolbar](howto/panels.md)
- [Instrumentation modules](howto/instrumentation.md)
- [Writing a client of the admin API](howto/admin-api-client.md)
