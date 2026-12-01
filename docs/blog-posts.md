# Blog posts

These blog posts show Muru at work, with the commands and what they print.

The guide
[Hosting Python web applications with Muru](https://grahamdumpleton.me/guides/hosting-python-with-muru/)
is the up-to-date list of the posts on Muru. The posts below are in the
guide's order.

## Where it started

- [Twenty years of mod_wsgi, and what comes next](https://grahamdumpleton.me/posts/2026/11/twenty-years-of-mod-wsgi/):
  where Muru came from and what it is meant to become, a system for
  hosting WSGI and ASGI applications and gRPC services from a laptop
  through to production.

## A first look

- [A first look at Muru](https://grahamdumpleton.me/posts/2026/11/a-first-look-at-muru/):
  `muructl run` serving a first WSGI application, with its startup
  lines, the access log, the error page for a browser and for an API
  client, and a reload where a broken import leaves the previous release
  serving.

- [Muru: looking inside the workers](https://grahamdumpleton.me/posts/2026/11/muru-looking-inside-the-workers/):
  a soft timeout, the requests in flight, and a worker's stacks,
  profile, trace and memory with `muructl debug`, and a `breakpoint()`
  attached to from another terminal.

## How it is put together

- [Muru: how it fits together](https://grahamdumpleton.me/posts/2026/11/muru-how-it-fits-together/):
  the processes of a development run, the edge, the host and its
  workers, the path a request takes through them, and how the parts are
  arranged under the daemon and in a container.

- [Muru: import once, fork many](https://grahamdumpleton.me/posts/2026/11/muru-import-once-fork-many/):
  the host importing the application once and forking the workers, the
  import check that falls back to an import in each worker, the hooks
  around the fork, and the process and thread settings.

## Features

- [Muru: HTTPS in development](https://grahamdumpleton.me/posts/2026/11/muru-https-in-development/):
  `muructl run --https` with a development certificate, HTTP/2 over TLS,
  more host names on the certificate, and HTTPS only.

- [Muru: WSGI and ASGI together](https://grahamdumpleton.me/posts/2026/11/muru-wsgi-and-asgi-together/):
  a Flask view handing WebSockets to an ASGI handler, an ASGI
  application mounted beside a WSGI one in the same workers, and a gRPC
  mount.

## The daemon

- [Muru: releases, not restarts](https://grahamdumpleton.me/posts/2026/11/muru-releases-not-restarts/):
  the daemon deploying each change as a release, a failed release
  leaving the old one serving, a switch with no failed requests,
  rollback, previews and a blue/green switch, and the daemon stopped and
  started again with its hosts kept.

- [Muru: canaries without a service mesh](https://grahamdumpleton.me/posts/2026/11/muru-canaries-without-a-service-mesh/):
  a canary through 10% and 50% of the traffic judged by gates, a bad
  release rolled back on its own, steps approved by hand, and a cookie
  that keeps each client on one release.

## Containers

- [Muru: a better tenant in a container](https://grahamdumpleton.me/posts/2026/11/muru-a-better-tenant-in-a-container/):
  `muructl serve` as a container's main process, an image built with
  `muructl build`, the container's CPU and memory limits, the memory
  guard, probes on the admin port and the shutdown budget.

- [Muru: working with Kubernetes, not around it](https://grahamdumpleton.me/posts/2026/11/muru-working-with-kubernetes-not-around-it/):
  a Deployment with probes on the admin port, a shutdown delay under
  which a rolling update refuses no connections, a HorizontalPodAutoscaler
  scaling on Muru's capacity metric, and a migration run as a Job.

## Scaling

- [Muru: scaling from what the workers report](https://grahamdumpleton.me/posts/2026/11/muru-scaling-from-what-the-workers-report/):
  the daemon's scaling policy in its two modes, `muructl scale status`
  with a diagnosis of each worker group, and the events that say why
  it scaled.

- [Muru: scaling to zero](https://grahamdumpleton.me/posts/2026/11/muru-scaling-to-zero/):
  a release with no workers forking one for the next request, a host
  stopped when idle and started again by a request, and a worker budget
  shared between applications.

## Overlays

- [Muru: overlays on a schedule](https://grahamdumpleton.me/posts/2026/11/muru-overlays-on-a-schedule/):
  overlays applied from files, a read-only mode on a schedule,
  maintenance mode with its own page, a cutover to a pinned release at a
  set time, and a deploy freeze.

- [Muru: noticing and responding](https://grahamdumpleton.me/posts/2026/11/muru-noticing-and-responding/):
  client classes and rate limits for crawlers, conditions over Muru's
  own figures, an overlay a condition turns on, and a webhook that
  activates overlays.

## Development tools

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

## Coding agents

- [Muru: working with coding agents](https://grahamdumpleton.me/posts/2026/11/muru-working-with-coding-agents/):
  `muructl mcp serve` giving a coding agent Muru's operations as tools,
  a skill installed in the project, and an agent deploying a broken
  release, finding a deadlock in the worker stacks, rolling back and
  deploying a fix.
