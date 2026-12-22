# How-to guides

Recipes for specific tasks, assuming you already know the basics. The
[tutorials](../tutorials/index.md) are the place to learn them.

## Your application

- [Flask and Django](flask-and-django.md): serving either framework's
  WSGI application, static files included.
- [ASGI applications](asgi.md): ASGI over HTTP and WebSockets, lifespan
  and the event loop.
- [Starlette and FastAPI](starlette-and-fastapi.md): serving either
  framework's ASGI application.
- [Developing locally with Muru](local-development.md): the
  recommended way to work on your own machine: `muructl run` and
  detours for development, a user daemon that holds finished work as
  snapshots, the names and ports they use, certificates, and which file
  each command reads.
- [Settings for muructl run](run-settings.md): every setting of a
  development run, from flags or the project's `[tool.muru]` table.
- [Develop behind a local daemon with a detour](detours.md): a
  development run served through a daemon's routing as a release of the
  application.
- [A public address for a development run](tunnel.md): a quick tunnel
  to a development run, entry links, and paths open to webhooks.
- [Interpreters and environments](interpreters.md): the interpreter, the
  environment Muru builds with uv, and the runtime library.
- [HTTPS in development](https.md): HTTPS and HTTP/2 with a local
  certificate.
- [Managing certificates](certificates.md): the certificate store,
  what is served and when it expires, and certificates for names of
  your own.
- [Mounts](mounts.md): several WSGI and ASGI entrypoints in one release,
  by path.
- [Handing requests between WSGI and ASGI](handoff.md): choosing the
  interface in code, request by request.
- [gRPC services](grpc.md): gRPC beside WSGI and ASGI, or on its own.

## Deploying

- [The daemon](daemon.md): starting it and deploying applications.
- [Commands and files](commands-and-files.md): running a node by
  command, from files kept in version control, or both.
- [Running under systemd](systemd.md): the daemon as a system service.
- [Per-application users](users.md): the edge and each application as a
  user of its own.
- [A named Cloudflare Tunnel](named-tunnel.md): the daemon or
  `muructl serve` running the agent of a tunnel, with a listener the
  agent alone reaches.
- [Secrets](secrets.md): credentials delivered to a release without
  appearing in its configuration.
- [Running commands](commands.md): management commands with a release's
  interpreter, environment and settings.
- [Database migrations](migrations.md): changing a schema while two
  releases share it.
- [Environment variables](environment.md): the variables a project
  gives its processes, as text, secrets, places and templates built
  from places and other variables.
- [Keeping data between releases](data-directory.md): the data
  directory every release of an application shares, for databases and
  saved files.
- [Named places](places.md): directories a project declares by name and
  each machine binds, for data sets, reports and other files outside the
  source.
- [In a container](containers.md): an image and `muructl serve` as its
  main process.
- [A Kubernetes Deployment](kubernetes.md): probes, rolling updates and
  sizing in a pod.
- [Upgrading Muru](upgrading.md): a new version of muructl and the
  daemon.
- [Disk space](disk-space.md): clearing old releases, applications and
  caches.
- [See what Muru is running on a machine](instances.md): the daemons,
  development runs and serves on a machine, and what they left behind.
- [Run more than one daemon on one machine](named-instances.md): named
  instances, whose locations follow from their names.

## Releases and traffic

- [Traffic between releases](traffic.md): switching, splitting, pinning
  and previewing.
- [Rollouts](rollouts.md): canaries and blue/green switches judged by
  gates.
- [Upgrading in place on a host with limited memory](upgrading-in-place.md):
  a canary by hand, with the releases sized at each step, on a node
  that cannot hold two full copies.
- [A worker that needs a resource to itself](exclusive-workers.md): one
  worker stopped before its replacement starts, and a deploy that stops
  the old release first.
- [Overlays](overlays.md): configuration laid over the routes by hand or
  on a schedule.
- [Conditions](conditions.md): when something holds over Muru's own
  figures, such as an error rate or a crawler surge.
- [Client classes and rate limits](client-classes.md): classifying
  clients, limiting their rates and restricting methods.

## Routing and HTTP

- [Virtual hosts and TLS](virtual-hosts.md): several sites on one node
  by name, with a certificate each.
- [Behind a load balancer or proxy](behind-a-proxy.md): which proxies to
  trust and which of their headers to believe.
- [Request and response headers](headers.md): headers a host or a route
  removes, sets and adds.
- [Static files](static-files.md): directories the edge serves itself.
- [File hints](file-hints.md): files an application hands to the edge to
  send.
- [Uploads](uploads.md): request bodies the edge receives and stores
  before the application sees them.
- [Internal redirects](internal-redirects.md): a request an application
  hands back to the edge to serve from elsewhere.
- [Rewrite rules](rewrite-rules.md): paths served as other paths, and
  redirects, from configuration.
- [Custom error pages and maintenance mode](error-pages.md): the pages
  for errors the edge answers, and taking an application offline.
- [Authentication sub-requests](auth-subrequests.md): a decision from an
  application before the edge serves a route.
- [HTTP upstreams](upstreams.md): routes to HTTP servers Muru does not
  run.
- [Managed HTTP servers](managed-servers.md): gunicorn, uvicorn and
  others run as releases, for a cutover.
- [Services](services.md): commands the daemon keeps running beside the
  applications, such as a cache or a queue worker.
- [Response compression](compression.md): compressing responses at the
  edge.
- [Connections and keep-alive](connections.md): connection limits and
  idle timeouts.

## Workers

- [Worker groups](worker-groups.md): separate processes and threads for
  parts of an application.
- [Settings for some requests](request-settings.md): body size,
  timeouts, uploads, compression and headers by path, method, host or
  client class.
- [Scaling](scaling.md): workers added and drained with demand, and the
  node's budget.
- [Timeouts](timeouts.md): what stops a request, or replaces a worker,
  that runs too long.
- [Worker recycling](recycling.md): replacing workers after a number of
  requests or a lifetime.
- [Memory limits](memory.md): replacing workers that grow too large.

## Observing and debugging

- [Logging](logging.md): application output, access logs and Python
  logging.
- [Request filters](request-filters.md): saying which requests the
  access log writes and `muructl requests --follow` prints.
- [Metrics](metrics.md): Prometheus metrics from the edge and the
  workers.
- [Events and webhooks](events.md): every change of state, and sinks
  that receive them.
- [The dashboard](dashboard.md): charts, workers, requests and logs in
  a browser, read-only.
- [Inspecting workers](debugging.md): stacks, profiles, memory and a
  debugger in running workers, a report to attach to a bug report, and
  a bundle of a whole system for triage.
- [Check Muru itself](doctor.md): every socket and file of an
  installation with its owner and condition, checks of one part against
  another, and the state store read on its own.
- [Inspecting requests in development](toolbar.md): the debug toolbar
  on each page, timings in the browser, and a record of each request a
  development run serves.
- [Adding panels to the toolbar](panels.md): the application's own
  panels of values, tables, spans or text in the debug toolbar.
- [Instrumentation modules](instrumentation.md): tools such as import
  timers and APM agents, set up for a release apart from the
  application.
- [Tracing with wrapture](tracing.md): each request's calls, queries
  and renders recorded as a tree, with no change to the application.
- [Deferring imports](lazy-imports.md): imports deferred to first use
  with `__lazy_modules__` and unwrapt, when that pays off, and the
  import report that says what to defer.

## The command line

- [Tab completion in your shell](shell-completion.md): muructl's
  commands, subcommands and flags completed in bash, zsh and fish.

## Coding agents

- [Coding agents](coding-agents.md): an AI coding agent driving Muru
  over MCP during a coding session.

## Your own tools

- [Writing a client of the admin API](admin-api-client.md): the
  `.proto` files of the installed release, stubs generated from them,
  and calls to the admin socket.
- [Adding a command to muructl](external-commands.md): a tool of your
  own run as `muructl NAME`, what it is told, and where it keeps its
  settings.
- [Packing a project's source](source-archives.md): the files of a
  project as one archive, the same bytes for the same files, with its
  digest and commit.

```{toctree}
:hidden:

flask-and-django
asgi
starlette-and-fastapi
local-development
run-settings
detours
tunnel
interpreters
https
certificates
mounts
handoff
grpc
daemon
commands-and-files
systemd
users
named-tunnel
secrets
environment
commands
migrations
data-directory
places
containers
kubernetes
upgrading
disk-space
instances
named-instances
traffic
rollouts
upgrading-in-place
exclusive-workers
overlays
conditions
client-classes
virtual-hosts
behind-a-proxy
headers
static-files
file-hints
uploads
internal-redirects
rewrite-rules
error-pages
auth-subrequests
upstreams
managed-servers
services
compression
connections
worker-groups
request-settings
scaling
timeouts
recycling
memory
logging
request-filters
metrics
events
dashboard
debugging
doctor
toolbar
panels
instrumentation
tracing
lazy-imports
shell-completion
coding-agents
admin-api-client
external-commands
source-archives
```
