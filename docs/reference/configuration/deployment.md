<!-- Generated from crates/muru-config by tests/reference.rs; do not edit. -->

# Applied files

The keys of the files `muructl apply` reads, which say what the daemon serves: applications and their releases, hosts, routes, upstreams, services and overlays, with the client classes, request filters, rate limits and conditions that belong to them. A file of this kind kept beside a project's code is named `muru.deploy.toml`, since `muru.toml` there is the project's settings, which have other keys. `muructl deploy` reads a file of that name in its source directory: the `deployment` key and the `[app.NAME]` table of the application it deploys, and it refuses one that holds a release table, another application's table, hosts or routes. A table of the daemon's own configuration here, such as `[[listener]]` or `[limits]`, is refused. A client class, request filter, rate limit or condition may not have the name of one the daemon's own file defines. A relative path is taken from the file's directory, except a release's own static directories and error pages, which are taken from its source directory; apply sends the daemon the absolute paths.

The JSON Schema of the same keys, for an editor that checks TOML against one, is `https://docs.muruhq.dev/en/latest/schema/deployment.schema.json`.

[Configuration](../../how-it-works/configuration.md) says which settings are the node's and which are one application's, and how this file is laid with the others.

(config-deployment)=
## Top level

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `app` | table of tables, {ref}`[app.NAME] <config-deployment-app-name>` |  | Applications by name. |
| `client_class` | array of tables, {ref}`[[client_class]] <config-deployment-client-class>` |  | Client classification rules, in order, from the daemon's own file or an applied one. |
| `condition` | table of tables, {ref}`[condition.NAME] <config-deployment-condition-name>` |  | Named conditions over Muru's own signals, from the daemon's own file or an applied one. |
| `deployment` | string | `"default"` | The deployment the file's tables belong to: a named set of applications, hosts, routes and the rest that is applied, pruned and removed together. Files with the same name are one deployment. A key of applied files alone. |
| `host` | table of tables, {ref}`[host.NAME] <config-deployment-host-name>` |  | Virtual hosts by name. |
| `overlay` | table of tables, {ref}`[overlay.NAME] <config-deployment-overlay-name>` |  | Overlays by name: partial configuration laid over the routes and applications while active. |
| `rate_limit` | table of tables, {ref}`[rate_limit.NAME] <config-deployment-rate-limit-name>` |  | Rate limits by name, from the daemon's own file or an applied one. |
| `request_filter` | array of tables, {ref}`[[request_filter]] <config-deployment-request-filter>` |  | Request filters: names for some requests, which `access_log`, `access_log_exclude` and the lists of `muructl requests --follow` choose them by, from the daemon's own file or an applied one. A filter here is for every application, and takes the place of one of its name that an application or its project defines. |
| `route` | array of tables, {ref}`[[route]] <config-deployment-route>` |  | Routes, in the order written. |
| `service` | table of tables, {ref}`[service.NAME] <config-deployment-service-name>` |  | Services by name: commands the daemon keeps running. |
| `snapshot` | boolean | `false` | Whether `muructl deploy` deploys a snapshot of the source: the project's files packed as `muructl source pack` packs them and stored by the daemon, which the release runs from, in place of the source directory itself. `--snapshot` and `--no-snapshot` say so for one deploy. A key of the `muru.deploy.toml` that `muructl deploy` reads alone; `muructl apply` does nothing with it. |
| `upstream` | table of tables, {ref}`[upstream.NAME] <config-deployment-upstream-name>` |  | HTTP upstreams by name. |

(config-deployment-app-name)=
## `[app.NAME]`

An application's table and its releases.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `access_log` | string or array of strings | its virtual host's, or the `[logs]` table's | Which of the application's requests the access log writes: those that match one of these request filters, in place of its virtual host's and the `[logs]` table's. A `path:` entry is compared with the path the application sees. |
| `access_log_exclude` | array of strings |  | The application's requests the access log leaves out, by request filter, besides those its virtual host and the `[logs]` table leave out. |
| `client_class` | array of tables, {ref}`[[client_class]] <config-deployment-client-class>` |  | Client classes for this application alone: rules tried, before the project's own, for a request to it that the node's rules left `default`. A class here takes the place of the project's class of the same name. A list file is taken from this file's directory and read again when it changes. |
| `concurrency` | integer | the source's, else 1000 | Requests an ASGI worker's event loop takes at once, for every release, over the source's. |
| `data_dir` | string | STATE/data/APP | The application's data directory, shared by every release, an absolute path; its media and uploads parts are made in it. |
| `env` | table of strings or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-placevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-templatevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-inputvalue>` |  | Environment variables every release deployed after this is applied takes, over the source's `[tool.muru.env]` and under the release's own; a secret is given by reference, never by value. |
| `group` | string | the user's primary group | The group, else the user's primary group. |
| `keep_releases` | integer | the daemon's keep_releases, else every release is kept | How many of the application's releases are kept beside the one that serves and the one a rollback restores. After a release takes all of the application's traffic the daemon removes the older ones, as `muructl release prune --keep` does, with their logs. |
| `limits` | table, {ref}`[app.NAME.limits] <config-deployment-app-name-limits>` |  | The most the application may have for a request: caps on what its releases ask, in place of its virtual host's `limits` and within the daemon's `[limits]`. A route's own are used in their place. They apply to the releases that serve, with no new release. `max_queued_requests` is the application's own limit and not a cap. |
| `loop` | string | the source's, else asyncio | The event loop a worker runs its ASGI and gRPC applications on, for every release, over the source's. It does nothing in a worker that serves only WSGI. `asyncio`: Python's own. `uvloop`: uvloop's, which the project's environment must have installed, or the release fails. |
| `max_lifetime` | string | the source's, else never | How long a worker lives before it is replaced, for every release, over the source's. |
| `max_requests` | integer | the source's, else never | Requests a worker serves before it is replaced, for every release, over the source's. |
| `max_surge` | integer | the source's, else 1 | How many workers a group may run over its count while workers are swapped, for every release, over the source's. |
| `max_unavailable` | integer | the source's, else 0 | How many workers a group may run under its count while workers are swapped, for every release, over the source's. |
| `media_dir` | string | `"media"` | The media part, the one part ever served, a relative one taken from `data_dir`. |
| `memory` | table, {ref}`[app.NAME.memory] <config-deployment-app-name-memory>` |  | The memory policy for every release, each key over the source's. |
| `places` | table of strings or tables, {ref}`[app.NAME.places.NAME] <config-deployment-app-name-places-name>` |  | Where the application's named places are on this node, by name, for every release of it: an absolute path, a path relative to the file's directory or a place reference, or a table with `path`, `create` and `mode`. Over the daemon's own `[places]`. |
| `priority` | integer | `0` | Which applications' scale-ups the node's budget admits first, the highest first. |
| `processes` | integer | the source's, else 1 | Worker processes for every release, over the source's. |
| `release` | table of tables, {ref}`[app.NAME.release.ID] <config-deployment-app-name-release-id>` |  | Releases by identifier. |
| `request_filter` | array of tables, {ref}`[[request_filter]] <config-deployment-request-filter>` |  | Request filters for this application alone: names for some of its requests, which its `access_log` and `access_log_exclude` and the lists of `muructl requests APP --follow` choose them by. One here takes the place of the project's filter of its name, and one the node defines the place of both. |
| `schedule` | array of tables, {ref}`[[app.NAME.schedule]] <config-deployment-app-name-schedule>` |  | Scheduled capacity. |
| `secrets` | table of tables, {ref}`[app.NAME.secrets.NAME] <config-deployment-app-name-secrets-name>` |  | Where the secrets the application's project names are kept on this node, by the secret's name: a store of the daemon's file and a key in it. Every release deployed after this is applied takes them. A secret with no entry here is found by the daemon's `[secrets.default]`, and with neither the release is refused. |
| `service` | table of tables, {ref}`[app.NAME.service.NAME] <config-deployment-app-name-service-name>` |  | What this node changes of the services the application's releases declare, by the service's name: every release deployed after this is applied takes them over its own. |
| `serving` | string | the one release an apply adds, else the one that serves | The release that serves the application's traffic, a declared one or one the daemon has. The other releases an apply adds are started held, and naming a release the daemon has promotes it. An apply that adds more than one release of the application needs it. |
| `switch_interval` | string | the source's, else Python's own, 5ms | How long a thread computing in Python keeps the GIL once another waits for it, for example 2ms, for every release, over the source's. A value the application's own code sets holds over it. |
| `sync_threads` | integer | the source's, else 8 | Threads for synchronous code called from an ASGI application, for every release, over the source's. |
| `threads` | integer | the source's, else 4 | Application threads per worker for every release, over the source's. |
| `timeouts` | table, {ref}`[app.NAME.timeouts] <config-deployment-app-name-timeouts>` |  | The host's timeouts for every release, each over the source's. |
| `umask` | string | the daemon's own umask | The file creation mask, in octal, for example 027. |
| `uploads_dir` | string | `"uploads"` | The uploads part, never served, a relative one taken from `data_dir`. |
| `user` | string | the daemon's own user | The user the application's hosts and workers run as, when the daemon runs as root. |
| `vars` | table of strings |  | The values of the application's named values on this node, by name, for every release of it, each in place of the one the project's `[tool.muru.vars]` declares: text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` another named value, `${app:NAME}` the application, by `name`, `release`, `revision` or `deployment`, and `$$` a `$`. Over the daemon's own `[vars]`. |

(config-deployment-app-name-env-name)=
## `[app.NAME.env.NAME]`

A secret reference in an `[env]` table.

The same keys apply at `[service.NAME.env.NAME]`, `[app.NAME.release.ID.env.NAME]`, `[app.NAME.service.NAME.env.NAME]` and `[app.NAME.release.ID.commands.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `as` | string | `"env"` | How the value is delivered: `env` as the variable, or `file` as a file only the release's user can read, whose path is in `NAME_FILE`. |
| `secret` | string or table, {ref}`[app.NAME.secrets.NAME] <config-deployment-app-name-secrets-name>` | required | Which secret. In a project's settings, the name the project gives it, such as `db_password`: lowercase letters, digits and underscores. Each way of running the application binds the name to where the value comes from. In an operator's file, a name or a table with the `store` and the `key`. |

(config-deployment-app-name-env-name-placevalue)=
## `[app.NAME.env.NAME]`

A place in an `[env]` table: the variable is given the absolute path of the place's directory, or of a directory in it.

The same keys apply at `[service.NAME.env.NAME]`, `[app.NAME.release.ID.env.NAME]`, `[app.NAME.service.NAME.env.NAME]` and `[app.NAME.release.ID.commands.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `place` | string | required | The place, as `NAME` or `NAME:SUBDIR`: one the project declares or a binding defines, or `data`, `media`, `uploads`, `static` or `source`. |

(config-deployment-app-name-env-name-templatevalue)=
## `[app.NAME.env.NAME]`

A template in an `[env]` table: the variable is given the text with its references replaced, each time a process starts. A value written as a string is never a template.

The same keys apply at `[service.NAME.env.NAME]`, `[app.NAME.release.ID.env.NAME]`, `[app.NAME.service.NAME.env.NAME]` and `[app.NAME.release.ID.commands.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `template` | string | required | The text, in which `${place:NAME}` is a place's absolute path, `${env:NAME}` is the value of another variable the process starts with, `${var:NAME}` is a value `[tool.muru.vars]` declares, `${app:NAME}` is the application the process belongs to (`${app:name}`, `${app:release}`, `${app:revision}`, the commit the release came from, empty when none is known, and `${app:deployment}`) and `$$` is a `$`. Any other `$` is refused. A reference to the variable's own name is the value it has without this entry; one to a variable that is not set, or to a secret, is refused. A command's table takes `${input:NAME}` too, and a service's `${service:index}` and `${service:run_dir}`. |

(config-deployment-app-name-env-name-inputvalue)=
## `[app.NAME.env.NAME]`

An input in the `env` table of a command: the variable is given the value the run has for the input, which may be a secret one.

The same keys apply at `[service.NAME.env.NAME]`, `[app.NAME.release.ID.env.NAME]`, `[app.NAME.service.NAME.env.NAME]` and `[app.NAME.release.ID.commands.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `input` | string | required | The input's name, one the command declares. |

(config-deployment-app-name-limits)=
## `[app.NAME.limits]`

An application's `limits` table: the operator's caps on what it may ask for a request, and how many of its requests may wait for a worker.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | the wider cap, else 5m | The longest a client may pause while sending a body. |
| `max_body_size` | string | the wider cap, else 100MB | The largest request body, for example 100MB. |
| `max_queued_requests` | integer | `0` | How many of the application's requests may wait for a worker at once, those of all its worker groups together: one more is answered 503. 0 for no limit but the edge's. |
| `queue_timeout` | string | the wider cap, else 30s | The longest a request may wait for a worker. |
| `request_deadline` | string | the wider cap, else 10m | The longest a request may take to produce its response head. |
| `response_idle_timeout` | string | the wider cap, else 5m | The longest a worker may pause mid-response, and a client may take nothing of one. |
| `websocket_max_message_size` | string | the wider cap, else 64MB | The largest WebSocket message a client may send, for example 64MB. |

(config-deployment-app-name-memory)=
## `[app.NAME.memory]`

The `[memory]` table of a release or a `[tool.muru]` table: the limits a worker's memory is held to. A managed HTTP release (`kind = 'http'`) takes `soft_limit`, `soft_for` and `hard_limit` alone, which hold each instance's process group to them.

The same keys apply at `[app.NAME.release.ID.memory]` and `[app.NAME.release.ID.groups.NAME.memory]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `check_interval` | string | `"5s"` | How often memory is measured. |
| `hard_limit` | string | off; under `muructl serve` with a memory limit, a share of it | Over this the worker leaves routing at once and is replaced, for example 1200MB. |
| `measure` | string | `"uss"` | What is measured: uss (the default), pss or rss. `uss`: Unique set size: pages no other process shares, the default, since preloaded pages are shared copy-on-write. `pss`: Proportional set size: shared pages counted in proportion. `rss`: Resident set size: every resident page. |
| `reclaim_first` | boolean | `true` | Whether to collect garbage and trim the heap before recycling over the soft limit. |
| `soft_for` | string | `"2m"` | How long the worker may stay over the soft limit. |
| `soft_limit` | string |  | Over this for soft_for, the worker reclaims and then recycles, for example 800MB; off when absent. |

(config-deployment-app-name-places-name)=
## `[app.NAME.places.NAME]`

The table form of a place's binding.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `create` | string |  | Whether the directory is made when it is missing, in place of what the declaration says. `no`: Nothing is made, and a missing directory stops the start. `dir`: The directory alone is made; its parent must exist. `parents`: The directory and every missing directory above it are made. |
| `mode` | integer |  | The permissions of each directory that is made, as an octal number such as 0o750, in place of what the declaration says. |
| `path` | string | required | The directory: an absolute path, a relative path, or a place reference such as `media:reports`. |

(config-deployment-app-name-release-id)=
## `[app.NAME.release.ID]`

A release definition, the `[app.NAME.release.ID]` table: the keys a deploy takes, which `muructl apply` reads. What a table leaves out comes from the `[tool.muru]` table of its source.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `accel_redirect` | boolean | `false` | Treat an `X-Accel-Redirect` response header as an internal redirect, for the default mount and any mount that does not say otherwise. |
| `bind` | string | `"unix"` | How an `http` release's instances bind: `unix` (the default) or `port`. `unix`: A Unix socket per instance under the release's run directory. `port`: A free loopback port per instance. |
| `build` | table, {ref}`[app.NAME.release.ID.build] <config-deployment-app-name-release-id-build>` |  | When and how the environment is built on the node. |
| `bytecode` | string | `"redirect"` | Where compiled bytecode goes. `redirect`: A writable directory of the release's own under the state directory, so nothing lands in the source tree (the default). `source`: `__pycache__` beside the source, as Python does by default; what a release with precompiled bytecode uses. `off`: No bytecode is written. |
| `cgi_local_redirect` | boolean | `false` | Treat a 200 response with a `Location` starting with `/` and no body as an internal redirect, the CGI convention. |
| `command` | array of strings |  | The command an `http` release runs. Each argument is a template: `${server:bind}` is the address an instance listens on in the server's own form, `${server:socket}` its socket's path, `${server:port}` its port and `${server:index}` its index, beside `${place:NAME}` and `${env:NAME}`; `$$` is a `$`. A command that names none of the first three has the profile's own flags added. |
| `commands` | table of tables, {ref}`[app.NAME.release.ID.commands.NAME] <config-deployment-app-name-release-id-commands-name>` |  | Commands the application declares, by name: run with the release on request, with inputs. |
| `concurrency` | integer | `1000` | Requests an ASGI worker's event loop takes at once. |
| `cwd` | string | `source` | The directory an `http` release's command runs in; `source` when absent, and one of the two is required. A relative path is taken from the file's directory. |
| `entrypoint` | string | the source's `[tool.muru]` | The application as module:callable, else from the source's `[tool.muru]` table. |
| `env` | table of strings or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-placevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-templatevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-inputvalue>` |  | Environment variables for the workers: a value, a secret reference resolved when the release starts, a place, whose absolute path the variable is given, or a template built from places and other variables. |
| `error_override` | table, {ref}`[host.NAME.error_override] <config-deployment-host-name-error-override>` |  | Replace the application's own error responses with error pages. |
| `error_pages` | table of tables, {ref}`[host.NAME.error_pages.STATUS] <config-deployment-host-name-error-pages-status>` |  | Custom error pages, by status or status:reason. |
| `factory` | boolean | `false` | Whether the entrypoint is a factory. |
| `factory_phase` | string | `"worker"` | When a factory is called. `worker`: In each worker, after the post_fork hook. `host`: Once in the host, during preload. |
| `groups` | table of tables, {ref}`[app.NAME.release.ID.groups.NAME] <config-deployment-app-name-release-id-groups-name>` |  | Worker groups by name. |
| `grpc_web_origins` | array of strings |  | The origins whose pages may call the release's gRPC methods through gRPC-Web, answered with CORS: scheme, host and port, or `*`; none when empty. |
| `handoff` | string |  | The interface the default mount's requests may be handed to; none when absent. `asgi`: Continue the request as an ASGI application on the event loop. `wsgi`: Continue the request as a WSGI callable on the thread pool. |
| `hooks` | string |  | The module holding the lifecycle hooks, as a Python module name. |
| `import_report` | boolean | the source's | Record the host's imports for `muructl debug imports`; when given, it takes the place of the source's `import_report`. |
| `instances` | integer | `1` | How many instances of the command an `http` release runs. |
| `instrumentation` | array of tables, {ref}`[[app.NAME.release.ID.instrumentation]] <config-deployment-app-name-release-id-instrumentation>` |  | The instrumentation modules, in order; when given, they replace the list in the source's `[tool.muru]` table. |
| `interface` | string | `"auto"` | The interface, when declared rather than detected. `auto`: Detect from the callable: a coroutine function or an object with an `async def __call__` is ASGI, anything else WSGI. `wsgi`: PEP 3333. `asgi`: ASGI 3. `grpc`: gRPC services: the entrypoint is a registration function given a server to add grpcio servicers to. |
| `kind` | string | `"workers"` | What the release runs: `workers` from an entrypoint, the default, or `http`, an HTTP server started from `command`. `workers`: Muru's own workers, from an entrypoint. `http`: An HTTP server Muru starts and supervises, from a command. |
| `lazy_imports` | boolean | the source's | Defer imports with unwrapt; when given, it takes the place of the source's `lazy_imports`. |
| `liveness` | table, {ref}`[app.NAME.release.ID.liveness] <config-deployment-app-name-release-id-liveness>` |  | A check that each running instance of an `http` release still answers; one that fails it is stopped and started again. |
| `logging` | table, {ref}`[app.NAME.release.ID.logging] <config-deployment-app-name-release-id-logging>` |  | How Python logging is set up in the workers. |
| `loop` | string | `"asyncio"` | The event loop a worker runs its ASGI and gRPC applications on. It does nothing in a worker that serves only WSGI. `asyncio`: Python's own. `uvloop`: uvloop's, which the project's environment must have installed, or the release fails. |
| `maintenance` | table, {ref}`[host.NAME.maintenance] <config-deployment-host-name-maintenance>` |  | What maintenance mode lets through. |
| `max_body_size` | string | `"10MB"` | The largest body of a request the release serves, for example 50MB, which the edge enforces. |
| `max_lifetime` | string |  | How long a worker lives before it is replaced, for example 1h, with jitter; off when absent. |
| `max_queued_requests` | integer | `0` | How many requests may wait for a worker at once, in each worker group, which the edge enforces: one more is answered 503. 0 for no limit but the application's and the edge's. |
| `max_requests` | integer |  | Requests a worker serves before it is replaced, with jitter; off when absent. |
| `max_surge` | integer | `1` | How many workers a group may run over its count while workers are swapped: recycled, or restarted on request. A replacement is started before the old worker stops while the group is within it; with 0 the old worker stops first. |
| `max_unavailable` | integer | `0` | How many workers a group may run under its count while workers are swapped. Both this and `max_surge` 0 is refused. |
| `memory` | table, {ref}`[app.NAME.memory] <config-deployment-app-name-memory>` |  | The memory policy for the workers. |
| `metadata` | table of strings |  | What the deploy recorded about where the release's code came from: string keys to string values, `commit`, `ref`, `url`, `description` and `dirty` among them, which the release keeps and never gives the application. At most 32 keys. |
| `mounts` | table of tables, {ref}`[app.NAME.release.ID.mounts.NAME] <config-deployment-app-name-release-id-mounts-name>` |  | Mounts by name. |
| `preload` | string | `"auto"` | Whether the application is imported once, in the host, before the workers are forked from it. `auto`: Preload when the import check passes, otherwise import per worker. `true`: Preload, and fail the release when the import check does not pass. `false`: Import in every worker. |
| `preload_modules` | array of strings |  | Modules the host imports after the entrypoint and the mounts, so they are loaded once before the fork; when given, they replace the list in the source's `[tool.muru]` table. |
| `processes` | integer | `1` | The default group's worker processes. |
| `profile` | string |  | The server an `http` release runs: gunicorn, uvicorn, granian, mod_wsgi-express, uwsgi or generic. `gunicorn`: gunicorn: `--bind unix:PATH` or `--bind HOST:PORT`, stopped by TERM. `uvicorn`: uvicorn: `--uds PATH` or `--host HOST --port PORT`, stopped by TERM. `granian`: Granian: `--uds PATH` or `--host HOST --port PORT`, stopped by TERM. `mod_wsgi-express`: mod_wsgi-express: `--host HOST --port PORT`, stopped by TERM. `uwsgi`: uWSGI: `--http-socket PATH` or `--http-socket HOST:PORT`, with `--master` and a hook that makes TERM a graceful stop, which in uWSGI 2.0 would otherwise reload. `generic`: Any server: the command binds through `${server:bind}` and `stop_signal` says how it is stopped. |
| `python` | string | found at start | The interpreter: a path, or a request in uv's syntax. A relative path with a directory in it, such as `.venv/bin/python`, is taken from the file's directory. |
| `readiness` | table, {ref}`[app.NAME.release.ID.readiness] <config-deployment-app-name-release-id-readiness>` |  | How an `http` release's instances are known to be ready. |
| `reflection` | boolean | `false` | Serve gRPC server reflection for the services the release's gRPC mounts register (default false). |
| `requests` | array of tables, {ref}`[[app.NAME.release.ID.requests]] <config-deployment-app-name-release-id-requests>` |  | Rules for some of the release's requests: what they may do, their body size, timeouts, uploads, compression and response headers. The release's own keys are for every request no rule covers. |
| `restart` | table, {ref}`[service.NAME.restart] <config-deployment-service-name-restart>` |  | What happens when an `http` release's instance exits. |
| `rewrite` | array of tables, {ref}`[route.rewrite] <config-deployment-route-rewrite>` |  | Rewrite rules: paths of the application served as other paths of it, or redirected, tried in the order written against the path the release sees. |
| `scaling` | table, {ref}`[app.NAME.release.ID.scaling] <config-deployment-app-name-release-id-scaling>` |  | How the default group is scaled; static when absent. |
| `sendfile_header` | string |  | A second response header honored as `X-Muru-Sendfile` is, such as `X-Sendfile` for the frameworks that send that one. |
| `sendfile_roots` | array of strings |  | Directories a path in an `X-Muru-Sendfile` response header must lie in for the file to be served, for the default mount and any mount that does not say otherwise; with none every hint is refused. `source:SUBDIR`, or a relative path, is taken from the release's `source`, and `media:SUBDIR` from the media part. |
| `services` | table of tables, {ref}`[service.NAME] <config-deployment-service-name>` |  | Services the application declares, by name: commands kept running beside the release while it serves, in place of the source's own. |
| `source` | string or table, {ref}`[app.NAME.release.ID.source] <config-deployment-app-name-release-id-source>` |  | The source: a directory, where a relative path is taken from the file's directory, or `{ stored = "sha256:..." }`, a source the daemon holds for the application, by its digest. Required by `muructl apply` for a `workers` release. |
| `static` | array of tables, {ref}`[[app.NAME.release.ID.static]] <config-deployment-app-name-release-id-static>` |  | The application's own static directories, served by the edge from the release's source, which is the project directory under `muructl run`. |
| `stop_signal` | string | the profile's, `TERM` | The signal that stops an `http` release's instance gracefully: TERM, INT, QUIT, HUP, USR1, USR2 or WINCH. Required by the generic profile; the other profiles know their server's. |
| `switch_interval` | string | Python's own, 5ms | How long a thread computing in Python keeps the GIL once another waits for it, for example 2ms, as `sys.setswitchinterval` takes it. A value the application's own code sets holds over it, and it does nothing in a worker without a GIL. |
| `sync_threads` | integer | `8` | Threads for synchronous code called from an ASGI application. |
| `threads` | integer | `4` | Application threads per worker. |
| `timeouts` | table, {ref}`[app.NAME.release.ID.timeouts] <config-deployment-app-name-release-id-timeouts>` |  | The timeouts the host enforces on its workers, and those of a request the release serves, which the edge enforces. |
| `websocket_max_message_size` | string | `"1MB"` | The largest WebSocket message a client may send to the release, for example 16MB, which the edge enforces, closing the socket with 1009 for more. |

(config-deployment-app-name-release-id-build)=
## `[app.NAME.release.ID.build]`

The `[tool.muru.build]` table: when and how the release's environment is built from the lock. `when` is read by `muructl run` and the daemon alike; the rest describes the deployment flavor, which development ignores.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `compile_bytecode` | boolean | `true` | Compile bytecode at build time. |
| `extras` | array of strings |  | Extras the deployment environment includes. |
| `groups` | array of strings |  | Dependency groups beyond the defaults; dev is never included. |
| `source_builds` | boolean | `false` | Allow sdists to be built on the node. |
| `when` | string | `auto`; `never` under `muructl run --public` | When an environment is built: `auto` builds a missing one and leaves an existing one alone, `always` builds on every start and on a lock change, `never` builds nothing. `muructl serve` never builds one. `auto`: Build a missing environment; leave an existing one alone at start, and under `muructl run` build when the lock changes. `always`: Build before every start too. `never`: Build nothing. |

(config-deployment-app-name-release-id-commands-name)=
## `[app.NAME.release.ID.commands.NAME]`

A command an application declares, the `[tool.muru.commands.NAME]` or `[app.NAME.release.ID.commands.NAME]` table: a program to run, or a Python callable to call, with the release.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `before_fork` | boolean | `false` | A gate: the release's start runs the command once the host has preloaded and before it forks workers, and fails if it fails. |
| `before_promote` | boolean | `false` | A gate: a rollout's or blue/green promotion runs the command just before it moves all traffic to the release, and stops if it fails. |
| `call` | string |  | A callable as module:function, called with the inputs as keyword arguments, instead of `run`. |
| `description` | string |  | What the command does, for `muructl command list`. |
| `env` | table of strings or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-placevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-templatevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-inputvalue>` |  | Environment variables for this command alone, over the release's. A value is text, a secret reference, a place or a template, as in any `env` table, or `{ input = "NAME" }`, an input's value; a template takes `${input:NAME}` too. |
| `every_start` | boolean | `false` | Run a `before_fork` gate at every start of the release's host, not only until it has passed once. |
| `exclusive` | boolean | `false` | Run one at a time for the application: a run asked for while one is under way is refused. |
| `inputs` | table of tables, {ref}`[app.NAME.release.ID.commands.NAME.inputs.NAME] <config-deployment-app-name-release-id-commands-name-inputs-name>` |  | The values the command takes, by name. |
| `run` | array of strings |  | The program and its arguments, run without a shell; `python` is the release's interpreter. Each argument is a template: `${input:NAME}` is an input's value, beside `${place:NAME}` and `${env:NAME}`; `$$` is a `$`. |
| `schedule` | table, {ref}`[app.NAME.release.ID.commands.NAME.schedule] <config-deployment-app-name-release-id-commands-name-schedule>` |  | When the daemon runs the command by itself, with the application's current release: by a cron expression, when the daemon starts from nothing, or both. A command with a schedule needs a `timeout`. |
| `stop_timeout` | string | `"10s"` | How long a run that is stopped, at its `timeout`, by a signal or by what runs it shutting down, has after SIGTERM before it is killed. |
| `timeout` | string |  | How long it may run before it is stopped, for example 10m; no limit when absent. |

(config-deployment-app-name-release-id-commands-name-inputs-name)=
## `[app.NAME.release.ID.commands.NAME.inputs.NAME]`

An input a command takes.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `default` | string |  | The value when none is given. |
| `description` | string |  | What the value is, for `muructl command list` and prompts. |
| `pattern` | string |  | A regular expression the whole value must match. |
| `required` | boolean | `false` | The command refuses to run without it. |
| `secret` | boolean | `false` | The value is never shown, logged or put in an event, and may only be used in `env`. |

(config-deployment-app-name-release-id-commands-name-schedule)=
## `[app.NAME.release.ID.commands.NAME.schedule]`

When the daemon runs a command by itself.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `at_boot` | boolean | `false` | Run the command when the daemon starts from nothing: its first start, after a reboot or after a shutdown, but not when it takes over what a daemon left running. |
| `cron` | string |  | A cron expression, five fields or @daily and the like, as an overlay schedule's, read in `timezone`. |
| `inputs` | table of strings |  | Input values a scheduled run is given, by name; the others take their defaults. |
| `secret_inputs` | table of strings |  | Inputs taken from one of the daemon's secret stores, by name, each as STORE/KEY. |
| `timezone` | string | the system's | The IANA time zone `cron` is read in. |

(config-deployment-app-name-release-id-groups-name)=
## `[app.NAME.release.ID.groups.NAME]`

A worker group, the `[app.NAME.release.ID.groups.NAME]` or `[tool.muru.groups.NAME]` table: the paths it serves and its own sizes. Paths not claimed by a group go to the default group, which is the release's own settings. What a group's requests may do, their body size and deadlines, is set by a `[[tool.muru.requests]]` rule with the same `paths` and `match`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `concurrency` | integer | the release's | Requests an ASGI worker's event loop takes at once. |
| `loop` | string | the release's | The event loop a worker runs its ASGI and gRPC applications on. It does nothing in a worker that serves only WSGI. `asyncio`: Python's own. `uvloop`: uvloop's, which the project's environment must have installed, or the release fails. |
| `match` | table, {ref}`[request_filter.match] <config-deployment-request-filter-match>` |  | What the group asks of a request beside its path: the client classes, hosts and methods it takes, each list any of its entries; a group asking more comes before one asking less, and a group with lists and no `paths` takes every path. |
| `max_lifetime` | string | the release's | How long a worker of the group lives before it is replaced, for example 1h, with jitter. |
| `max_queued_requests` | integer | the release's | How many requests may wait for one of the group's workers at once, which the edge enforces: one more is answered 503. 0 for no limit but the application's and the edge's. |
| `max_requests` | integer | the release's | Requests a worker of the group serves before it is replaced, with jitter. |
| `max_surge` | integer | the release's | How many workers the group may run over its count while workers are swapped. |
| `max_unavailable` | integer | the release's | How many workers the group may run under its count while workers are swapped. |
| `memory` | table, {ref}`[app.NAME.memory] <config-deployment-app-name-memory>` |  | The group's own memory policy, each key the release's when absent. |
| `mounts` | array of strings |  | The named mounts the group's workers serve, beside the default mount, which every worker serves; every mount when absent. The group's paths must lie within them. |
| `optional` | boolean | `false` | Whether the release is ready without the group's workers: its requests wait until one listens. |
| `paths` | array of strings |  | Path patterns: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/reports` covers `/reports` and every path under it. Across all groups the path with more segments wins, and between two of a length the one with a literal segment where the other first has `*`. |
| `processes` | integer | the release's, or `scaling.min_workers` when higher | The group's worker processes. |
| `scaling` | table, {ref}`[app.NAME.release.ID.scaling] <config-deployment-app-name-release-id-scaling>` |  | How the group is scaled; static when absent. |
| `switch_interval` | string | the release's | How long a thread computing in Python keeps the GIL once another waits for it, for example 2ms, as `sys.setswitchinterval` takes it. A value the application's own code sets holds over it, and it does nothing in a worker without a GIL. |
| `sync_threads` | integer | the release's | Threads for synchronous code called from an ASGI application. |
| `threads` | integer | the release's | Application threads per worker. |
| `timeouts` | table, {ref}`[app.NAME.release.ID.timeouts] <config-deployment-app-name-release-id-timeouts>` |  | The group's own timeouts, each the release's when absent: those about a worker, `soft_timeout`, `hard_timeout`, `hard_drain_grace`, `start_timeout` and the stall timeouts, and `queue_timeout`, how long a request waits for one of the group's workers. No other key of the table is a group's. |

(config-deployment-app-name-release-id-instrumentation)=
## `[[app.NAME.release.ID.instrumentation]]`

One instrumentation module of a release: a tool such as an import timer or an APM agent, imported before the application and set up apart from it, with settings that only it is given.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `module` | string | required | The module, as a dotted Python module name. |
| `settings` | table |  | The settings its `configure` function is given, as a table of any values. |

(config-deployment-app-name-release-id-liveness)=
## `[app.NAME.release.ID.liveness]`

The `liveness` table of a managed HTTP release: a check made of each instance for as long as it runs.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `failures` | integer | `3` | How many failures in a row stop the instance; at least 1. |
| `interval` | string | `"10s"` | How often an instance is asked. |
| `path` | string |  | The path asked for with a GET, which passes with a 2xx or 3xx answer: the readiness `path` when absent, and without either any HTTP response passes. |
| `timeout` | string | `"2s"` | How long one answer may take. |

(config-deployment-app-name-release-id-logging)=
## `[app.NAME.release.ID.logging]`

The `[logging]` table: how Python logging is set up in the workers.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `python` | table, {ref}`[app.NAME.release.ID.logging.python] <config-deployment-app-name-release-id-logging-python>` |  | Python logging defaults. |

(config-deployment-app-name-release-id-logging-python)=
## `[app.NAME.release.ID.logging.python]`

The `[logging.python]` table: what loggers without handlers of their own do, set before the application is imported.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `capture_warnings` | boolean | `false` | Whether warnings.warn goes through the py.warnings logger. |
| `format` | string | `standard`; `json` under `muructl serve --log-format json` | The format of the platform handler: standard, json, or a logging format string. |
| `level` | string | `"WARNING"` | The root logger's level. `DEBUG`: Everything. `INFO`: Informational messages and above. `WARNING`: Python's default: warnings and above. `ERROR`: Errors and above. `CRITICAL`: Only critical messages. |
| `loggers` | table of strings |  | Levels for named loggers. |
| `warnings` | array of strings |  | Warnings filters in the syntax of Python's -W option, `action:message:category:module:lineno`, applied in order with `warnings.filterwarnings` before the application is imported, so a later one takes precedence. |

(config-deployment-app-name-release-id-mounts-name)=
## `[app.NAME.release.ID.mounts.NAME]`

A mount, the `[app.NAME.release.ID.mounts.NAME]` or `[tool.muru.mounts.NAME]` table: a path served by another entrypoint in the same workers. The release's own entrypoint is the default mount at /. What a mount's requests may do, their body size and deadlines, is set by a `[[tool.muru.requests]]` rule for its path.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `accel_redirect` | boolean | the release's | Treat an `X-Accel-Redirect` response header from the mount as an internal redirect. |
| `accept_redirects_from` | array of strings |  | Other applications whose internal redirects may reach the mount when it is internal; the release's own always may. |
| `cgi_local_redirect` | boolean | the release's | Treat a 200 response with a `Location` starting with `/` and no body as an internal redirect, the CGI convention. |
| `concurrency` | integer |  | Requests an ASGI mount runs at once on each worker, slots of its own at the edge; it shares the event loop's concurrency when absent. |
| `entrypoint` | string | required | The application as module:callable. |
| `handoff` | string |  | The interface the mount's requests may be handed to; none when absent. `asgi`: Continue the request as an ASGI application on the event loop. `wsgi`: Continue the request as a WSGI callable on the thread pool. |
| `interface` | string | `"auto"` | The interface, when declared rather than detected. `auto`: Detect from the callable: a coroutine function or an object with an `async def __call__` is ASGI, anything else WSGI. `wsgi`: PEP 3333. `asgi`: ASGI 3. `grpc`: gRPC services: the entrypoint is a registration function given a server to add grpcio servicers to. |
| `internal` | boolean | `false` | Reachable only through internal redirects: a client's request for its path is answered 404. |
| `max_connections` | integer |  | Open WebSockets an ASGI mount holds at once on each worker, apart from the requests it runs; each holds a request slot when absent. |
| `path` | string |  | The path prefix; the longest wins, on segment boundaries. A gRPC mount has none: its calls are matched by service name. |
| `sendfile_header` | string | the release's | A second response header honored as `X-Muru-Sendfile` is, such as `X-Sendfile`. |
| `sendfile_roots` | array of strings | the release's | Directories a path in an `X-Muru-Sendfile` response header must lie in for the file to be served; the release's when absent, and an empty list refuses every hint. `source:SUBDIR`, or a relative path, is taken from the release's source directory, and `media:SUBDIR` from the media part. |
| `threads` | integer or table, {ref}`[app.NAME.release.ID.mounts.NAME.threads] <config-deployment-app-name-release-id-mounts-name-threads>` |  | Threads of the mount's own, for a WSGI or gRPC mount; it shares the worker's pool when absent. |
| `tracing_middleware` | boolean | `false` | Wrap the mount's application in wrapture's request middleware when tracing is on, so each request records as one tree. For an application no framework instrumentation records requests for. |

(config-deployment-app-name-release-id-mounts-name-threads)=
## `[app.NAME.release.ID.mounts.NAME.threads]`

The table form of a mount's threads.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `max` | integer | required | The most requests the mount runs at once, on its reserved threads and borrowed ones together. |
| `reserved` | integer | required | Threads only the mount uses. |

(config-deployment-app-name-release-id-readiness)=
## `[app.NAME.release.ID.readiness]`

The `readiness` table of a managed HTTP release: how an instance is known to be ready.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `path` | string |  | The path probed with a GET until it answers 2xx or 3xx; without it, any HTTP response makes the instance ready. |
| `timeout` | string | `"60s"` | How long the instances get to become ready. |

(config-deployment-app-name-release-id-requests)=
## `[[app.NAME.release.ID.requests]]`

A rule for some of a release's requests, one of the `[[tool.muru.requests]]` or `[[app.NAME.release.ID.requests]]` entries: which requests it is for, selected as a worker group selects its own, and what those requests may do. A request takes each key from the rule that ranks first among those that match it and set the key, then from the release's own table. A rule asking with more `match` lists ranks before one asking with fewer; among rules asking as much, the path with more segments does, and between two of a length the one with a literal segment where the other first has `*`. A rule without `paths` ranks as `/`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `chunked_body` | string | `"reject"` | What becomes of a request body sent without a length, a chunked one: `reject` answers 411, and `stream` passes it to the application as it arrives, with no `CONTENT_LENGTH`, to be read to its end. Not with `upload`, which receives such a body itself. |
| `compression` | table, {ref}`[host.NAME.compression] <config-deployment-host-name-compression>` |  | How the responses are compressed, each key over the same key of the level beneath. It applies to the release's own static files as well. |
| `exact` | boolean | `false` | Whether each of `paths` covers that path alone, and not the paths under it. |
| `hash` | array of strings | `["sha256"]` | The digests computed while a file arrives: `sha256`, `sha384`, `sha512` or `sha1`. Needs `upload`. |
| `match` | table, {ref}`[request_filter.match] <config-deployment-request-filter-match>` |  | What the rule asks of a request beside its path: the client classes, hosts and methods it takes, each list any of its entries. |
| `max_body_size` | string | the release's | The largest body of a request the rule covers, for example 100MB. |
| `max_file_size` | string |  | The largest file of an upload, for example 10MB, where that is less than the body may be; a file is bounded by `max_body_size` when absent. Needs `upload`. |
| `max_files` | integer | `100` | The most files of one request. Needs `upload`. |
| `paths` | array of strings |  | Path patterns, matched against the path the release sees: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/reports` covers `/reports` and every path under it and `/sites/*/deploys` covers `/sites/a/deploys`. Every path when absent, and then `match` is needed. |
| `precheck` | boolean | `false` | Ask the application with the request's headers alone before the body is read. Needs `upload`. |
| `request_encoding` | string | `"reject"` | What becomes of a request body with a `Content-Encoding`: `reject` answers 415; `decode` has the edge decode gzip, zstd or br, with `max_body_size` bounding the decoded body, which the application reads to its end with no `CONTENT_LENGTH`, or which an `upload` stores; `pass` gives the application the body and the header as the client sent them. |
| `response_headers` | table, {ref}`[host.NAME.response_headers] <config-deployment-host-name-response-headers>` |  | Headers removed from, set on and added to the responses. It applies to the release's own static files as well. |
| `timeouts` | table, {ref}`[app.NAME.release.ID.requests.timeouts] <config-deployment-app-name-release-id-requests-timeouts>` |  | The timeouts of a request the rule covers. |
| `upload` | string |  | Have the edge receive the upload before the application is asked: `multipart` for a form's files, or `raw` for a body that is one file. |
| `websocket_max_message_size` | string | the release's | The largest WebSocket message a client may send on a socket the rule covers, for example 16MB. |

(config-deployment-app-name-release-id-requests-timeouts)=
## `[app.NAME.release.ID.requests.timeouts]`

The timeouts of one request that an application asks for, in the `timeouts` table of a requests rule. Each is lowered to the operator's cap.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | the release's, else 60s | Time a client may pause while sending a body. |
| `queue_timeout` | string | the release's, else 5s | Time a request may wait for a worker. |
| `request_deadline` | string | the release's, else 60s | Time a request may take to produce its response head. |
| `response_idle_timeout` | string | the release's, else 60s | Time a worker may pause mid-response, and a client may take nothing of one. |

(config-deployment-app-name-release-id-scaling)=
## `[app.NAME.release.ID.scaling]`

The `scaling` table of a release, a worker group or a `[tool.muru]` table: the mode, the bounds, and the windows and budgets that keep the autoscaler from churning. The release's own table is the default group's.

The same keys apply at `[app.NAME.release.ID.groups.NAME.scaling]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `advisory` | boolean | `false` | Decide and report without acting. |
| `churn_budget` | integer | `6` | Reaps allowed per hour per worker group before its scale-in is suspended. |
| `hold_after_growth` | string | `"5m"` | No scale-in this long after a scale-out. |
| `host_idle_timeout` | string |  | How long the release's host stays once every group has scaled to zero, after which it stops too and the next request starts it again; it stays while the release runs when omitted. In the release's own scaling table. |
| `idle_reap_after` | string | `"10m"` | A group wholly idle this long scales in without waiting for the scale-in window. |
| `max_spare` | integer | the larger of 3 and a quarter of `max_workers` | Spare mode: scale in while more idle workers than this remain. |
| `max_step_up` | integer | `4` | The most workers one scale-out adds. |
| `max_workers` | integer |  | The most workers; required by the spare and target modes. |
| `min_lifetime` | string | the larger of 15m and 30 times the time to ready | No worker younger than this is reaped. |
| `min_spare` | integer | `1` | Spare mode: scale out when fewer idle workers than this remain. |
| `min_workers` | integer | `1` | The fewest workers. |
| `mode` | string | `"static"` | How the group is scaled. `static`: A fixed worker count, the default. `spare`: Keep between min_spare and max_spare idle workers, Apache-style. `target`: Track a slot utilization and a queue wait target. |
| `reap_interval` | string | `"60s"` | At most one worker reaped per this interval. |
| `scale_in_window` | string | `"10m"` | How long every scale-in condition must hold. |
| `scale_out_window` | string | `"5s"` | How long a scale-out condition must hold. |
| `slot_utilization` | number | `0.7` | Target mode: the share of slots to keep busy, between 0 and 1. For a group with an event loop, also the share of a core each worker is to use. |
| `wait_p95` | string |  | Spare and target modes: scale out while the p95 of the requests' waits is over this, for example 100ms, and do not scale in. The waits are those in the edge's queue for a worker, and those for a worker's event loop. Off when absent. |

(config-deployment-app-name-release-id-source)=
## `[app.NAME.release.ID.source]`

A source the daemon holds for the application.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `stored` | string | required | Its digest, as `sha256:` and 64 hexadecimal digits: what `muructl source pack` reports of the archive it was stored from. |

(config-deployment-app-name-release-id-static)=
## `[[app.NAME.release.ID.static]]`

A directory of an application's own files, an entry of the `[[tool.muru.static]]` or `[[app.NAME.release.ID.static]]` array: a path prefix the edge serves from a directory under the release's source, with the application taking what no file answers. Served by `muructl run` and the daemon alike, from the release the request was routed to.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cache` | table, {ref}`[route.cache] <config-deployment-route-cache>` |  | The cache headers files are sent with. |
| `case` | string | `"strict"` | `strict` (the default), which matches names as they are on disk, or `insensitive`. |
| `dir` | string | required | The directory: `source:` for the release's source directory, `static:` for the release's built static files or `media:` for the application's media part, each with an optional directory inside it after the colon; or a path, absolute, or relative to the source directory as `source:` is. |
| `fallback` | string |  | The file served for paths with no file of their own, for a single-page application under the prefix. |
| `index` | array of strings | `["index.html"]` | The files tried, in order, when a directory is requested. |
| `path` | string | required | The path prefix, such as `/static/`; the longest wins, on segment boundaries, and `/` is not allowed, since every path would then be looked up as a file first. |
| `redirect_slash` | boolean | `true` | Whether a directory asked for without a trailing slash is redirected to the slash form. |

(config-deployment-app-name-release-id-timeouts)=
## `[app.NAME.release.ID.timeouts]`

The `[timeouts]` table of a release or a `[tool.muru]` table: the timeouts the host enforces on its workers, and the four the edge enforces on a request the release serves, which are otherwise the virtual host's or the daemon's `[limits]`.

The same keys apply at `[app.NAME.release.ID.groups.NAME.timeouts]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | the host's, else `body_idle_timeout` in `[limits]` | Time a client may pause while sending a body to what is served here. |
| `exit_grace` | string | `"2s"` | How long a worker has for its shutdown work (lifespan shutdown, the `on_exit` hook and `atexit` callbacks) after its requests have had `websocket_drain_grace` and `shutdown_timeout`, before it is killed. |
| `gil_stall_timeout` | string | `"30s"` | How long a worker may go with no thread running Python, or with no report to its host, before it is replaced as for the hard timeout. |
| `hard_drain_grace` | string | `"10s"` | How long a worker being replaced is given to finish its other requests before it is told to stop. |
| `hard_timeout` | string |  | How long a request may run in a worker before the worker is replaced, for example 60s; off when absent. Must exceed the soft timeout by at least 5s. |
| `loop_stall_timeout` | string | `"10s"` | How long an ASGI worker's event loop may go without running before the worker is replaced as for the hard timeout. |
| `queue_timeout` | string | the host's, else `queue_timeout` in `[limits]` | Time a request served here may wait for a worker, which the edge enforces; the virtual host's when absent, or else the daemon's `[limits]` value. |
| `request_deadline` | string | the host's, else `request_deadline` in `[limits]` | Time a request served here may take to produce its response head. |
| `response_idle_timeout` | string | the host's, else `response_idle_timeout` in `[limits]` | Time a worker here may pause mid-response, and a client may take nothing of one. |
| `shutdown_timeout` | string | `"5s"` | How long a worker told to stop is given before it is killed, counted from when its WebSockets are closed. |
| `soft_timeout` | string |  | How long a request may run in a worker before it is interrupted by raising `muru.RequestTimeout` in its thread, for example 30s; off when absent. |
| `start_timeout` | string | `"120s"` | How long a start may take, at least 1s: the host loading the application, and each worker from its fork to its first report to its host, after which the worker's stacks are logged and it is killed as a failed start. |
| `websocket_drain_grace` | string | `"0s"` | How long a worker told to stop keeps its open WebSockets before it closes them with 1001. |

(config-deployment-app-name-schedule)=
## `[[app.NAME.schedule]]`

An `[[app.NAME.schedule]]` entry: capacity for a window, shorthand for an overlay named `APP.NAME` that sets only the floor, the ceiling, how scale-in behaves and a deploy freeze.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cap_workers` | integer |  | At most this many workers during the window, whatever the policy and the autoscaler choose. |
| `cron` | string |  | A recurring window's start times. |
| `duration` | string |  | A recurring window's length. |
| `end` | string |  | A one-off window's end. |
| `freeze_deploys` | boolean | `false` | Refuse deploys and rollouts during the window. |
| `group` | string | `"default"` | The worker group; the default group without it. |
| `max_workers` | integer |  | The most workers during the window. |
| `min_workers` | integer |  | The fewest workers during the window. |
| `name` | string | required | The schedule's name, unique within the application. |
| `scale_in` | string | `"normal"` | `hold` keeps the group from scaling in during the window; `normal`, the default, leaves it to the autoscaler. |
| `start` | string |  | A one-off window's start, as for an overlay's schedule. |
| `timezone` | string | the daemon's system time zone | The time zone of local times. |
| `warm_up` | string |  | How long before each window the floor applies, such as 30m. |

(config-deployment-app-name-secrets-name)=
## `[app.NAME.secrets.NAME]`

Which secret: a store declared in the daemon's file, and a key in it.

The same keys apply at `[app.NAME.env.NAME.secret]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `key` | string | required | The key within the store. |
| `store` | string | required | The store's name. |

(config-deployment-app-name-service-name)=
## `[app.NAME.service.NAME]`

What a node's operator changes of a service a project declares, the `[app.NAME.service.SERVICE]` table: the keys that are the node's to decide. The command is the release's.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `autostart` | boolean |  | Whether the service starts with its release on this node. |
| `env` | table of strings or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-placevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-templatevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-inputvalue>` |  | Variables over the service's own, by name: a value, a secret reference, a place or a template. |
| `instances` | integer |  | How many copies of the command run. |
| `on_idle` | string |  | Whether the service runs on while the application's host is stopped for idleness. `run`: It runs on. `stop`: It stops with the host and starts when a request wakes it. |
| `restart` | table, {ref}`[service.NAME.restart] <config-deployment-service-name-restart>` |  | What happens when an instance exits, in place of the project's table. |
| `stop_timeout` | string |  | How long an instance asked to stop has before it is killed. |

(config-deployment-app-name-timeouts)=
## `[app.NAME.timeouts]`

The host's timeouts an application's table sets for its releases: those of a release's `timeouts` table that a deploy flag can set, and not the limits on the requests the edge serves, which belong to a release, a route or a virtual host.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `exit_grace` | string |  | How long a worker has for its shutdown work. |
| `gil_stall_timeout` | string |  | How long a worker may go with no thread running Python before it is replaced. |
| `hard_drain_grace` | string |  | How long a worker being replaced is given to finish its other requests before it is told to stop. |
| `hard_timeout` | string |  | How long a request may run in a worker before the worker is replaced. |
| `loop_stall_timeout` | string |  | How long an ASGI worker's event loop may go without running before the worker is replaced. |
| `shutdown_timeout` | string |  | How long a worker told to stop is given before it is killed. |
| `soft_timeout` | string |  | How long a request may run in a worker before it is interrupted by raising `muru.RequestTimeout` in its thread. |
| `start_timeout` | string |  | How long a start may take: the host loading the application, and each worker from its fork to its first report. |
| `websocket_drain_grace` | string |  | How long a worker told to stop keeps its open WebSockets. |

(config-deployment-client-class)=
## `[[client_class]]`

A `[[client_class]]` rule. A request gets the class when every input the rule names matches, each input matching when any of its entries does; rules are tried in order and a request that matches none is class `default`.

The same keys apply at `[[app.NAME.client_class]]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `address_list` | string |  | A file of addresses and networks, one a line, as for `user_agent_list`. |
| `addresses` | array of strings |  | Client addresses and networks, such as 203.0.113.0/24, or the words loopback, private and unix: unix is the clients that are the peers of Unix socket listeners, which no address covers. |
| `cookies` | table of strings |  | Cookies by name, each value matched by a regular expression. |
| `headers` | table of strings |  | Request headers by name, each value matched by a regular expression: a CDN's verdict, say. |
| `ja4` | array of strings |  | JA4 fingerprints of the client's TLS ClientHello, or their beginnings ending in `*`. |
| `ja4_list` | string |  | A file of JA4 fingerprints, one a line, as for `user_agent_list`. |
| `name` | string | required | The class's name, as logs, metrics, rate limits and applications see it. |
| `user_agent` | array of strings |  | User-Agent substrings, compared without regard to case. |
| `user_agent_list` | string |  | A file of User-Agent substrings, one a line, relative to the configuration file's directory and read again when it changes. |
| `user_agent_regex` | array of strings |  | Regular expressions matched against the User-Agent header. |
| `verify` | string |  | `dns` confirms the client's address by reverse and forward lookup against `verify_domains`; until it is confirmed the rule does not match. |
| `verify_domains` | array of strings |  | The domains a verified name must be, or end in. |

(config-deployment-condition-name)=
## `[condition.NAME]`

A named condition over Muru's own signals: when it fires and when it resolves, evaluated by the daemon every second. Nothing acts on a condition but what names it.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `clear_for` | string | `"0s"` | How long the condition must be clear at every evaluation before it resolves. |
| `clear_when` | string |  | The expression that resolves it; without one, it resolves when `when` has not held for `clear_for`. |
| `for` | string | `"0s"` | How long `when` must hold at every evaluation before the condition fires, such as `1m`. |
| `min_requests` | integer | `100` | The requests a share, error rate or latency needs in its window to be a figure; fewer leave the term unknown. |
| `when` | string | required | The expression that fires the condition, such as `error_rate{app='shop'} > 0.2`. |

(config-deployment-host-name)=
## `[host.NAME]`

A virtual host, the `[host.NAME]` table.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `access_log` | string or array of strings | `access_log` in `[logs]` | Which of the host's requests the access log writes: those that match one of these request filters, in place of the `[logs]` table's. An application's own replaces it. |
| `access_log_exclude` | array of strings |  | The requests the access log leaves out, by request filter, besides those the `[logs]` table leaves out. |
| `access_log_file` | string |  | A file in the daemon's log directory that takes the host's records in place of `access.log`, for example `shop.log`. |
| `access_log_format` | string | `access_log_format` in `[logs]` | How the host's records are written: `json` or `combined`. |
| `access_log_query` | string | `access_log_query` in `[logs]` | What the host's records keep of the query string: `keep`, `mask` or `drop`. |
| `canonical` | string |  | The name the host is known by, for `use_canonical_name`. |
| `canonical_redirect` | boolean or string | `false` | Redirect requests for the host's other names to the canonical name: `true` or `"temporary"` answers 307, `"permanent"` answers 308, which a client remembers. |
| `compression` | table, {ref}`[host.NAME.compression] <config-deployment-host-name-compression>` |  | How responses to the host's requests are compressed, each key replacing the daemon's `[compression]` value. A route's own replace them. |
| `default` | boolean | `false` | Answer requests whose host matches no virtual host, which are otherwise refused with 421. |
| `error_override` | table, {ref}`[host.NAME.error_override] <config-deployment-host-name-error-override>` |  | Replace the application's own error responses with error pages. |
| `error_pages` | table of tables, {ref}`[host.NAME.error_pages.STATUS] <config-deployment-host-name-error-pages-status>` |  | Custom error pages, by status or status:reason. |
| `https_redirect` | boolean or string | `false` | Redirect plain HTTP requests to HTTPS: `true` or `"temporary"` answers 307, `"permanent"` answers 308, which a client remembers. |
| `limits` | table, {ref}`[host.NAME.limits] <config-deployment-host-name-limits>` |  | The most an application reached through the host may have for a request: caps on what it asks, within the daemon's `[limits]`. An application's own `limits` and a route's are used in their place. |
| `listeners` | array of strings |  | The listener addresses it answers on; every listener when empty. |
| `maintenance` | table, {ref}`[host.NAME.maintenance] <config-deployment-host-name-maintenance>` |  | What the host's maintenance mode lets through, while `muructl maintenance on --host` has it on. |
| `names` | array of strings |  | The names it answers to: exact names, or `*.example.com` for one label. Compared case-insensitively, without a port or trailing dot. |
| `rate_limits` | array of strings |  | The `[rate_limit.NAME]` tables applied to every request for the host, before a route's. |
| `request_headers` | table, {ref}`[host.NAME.request_headers] <config-deployment-host-name-request-headers>` |  | Headers removed from, and set on, the host's requests before anything is asked to serve them. A route's own are applied after them. |
| `response_headers` | table, {ref}`[host.NAME.response_headers] <config-deployment-host-name-response-headers>` |  | Headers removed from, set on and added to every response to the host's requests. A route's own are applied after them. |
| `tls` | string or table, {ref}`[host.NAME.tls] <config-deployment-host-name-tls>` |  | Its certificate, for TLS listeners: `"certs:NAME"`, the entry `NAME` of the daemon's certificate store, or a `{ certificate, key }` table of PEM files. |
| `use_canonical_name` | boolean | `false` | Give the application the canonical name as SERVER_NAME rather than the name matched. |

(config-deployment-host-name-compression)=
## `[host.NAME.compression]`

The `[compression]` table: how the edge compresses responses. Every key is optional. A virtual host and a route take the same table, where a key left out is the level beneath's.

The same keys apply at `[route.compression]` and `[app.NAME.release.ID.requests.compression]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Whether responses are compressed at all. |
| `encodings` | array of strings | `["br", "zstd", "gzip"]` | The encodings offered in preference order: br, zstd and gzip. An empty list is refused; `enabled = false` turns compression off. |
| `level` | string | `"default"` | How hard to compress: fast, default or best. |
| `min_size` | string | `"1KB"` | The smallest body worth compressing, for example 1KB; at least 1 byte. |
| `types` | array of strings | `["text/*", "application/json", "application/javascript", "application/xml", "image/svg+xml"]` | The content types compressed: exact types or a family as text/*. An empty list is refused. |

(config-deployment-host-name-error-override)=
## `[host.NAME.error_override]`

Replacing an application's own error responses with error pages, the `error_override` table.

The same keys apply at `[route.error_override]` and `[app.NAME.release.ID.error_override]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `statuses` | array of integers |  | The statuses whose responses are replaced. |
| `when` | string | `"all"` | When a listed response is replaced: `all` (the default), `empty_body`, `not_json` or `html_only`. |

(config-deployment-host-name-error-pages-status)=
## `[host.NAME.error_pages.STATUS]`

A custom error page: one entry of an `error_pages` table, keyed by status (`404`) or status and reason (`"503:maintenance"`). Exactly one of `file`, `template` and `path` is given.

The same keys apply at `[route.error_pages.STATUS]`, `[app.NAME.release.ID.error_pages.STATUS]` and `[overlay.NAME.routes.NAME.error_pages.STATUS]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `content_type` | string | `"text/html; charset=utf-8"` | The content type of a template. |
| `file` | string |  | A file sent as the body, with the content type its name implies. A relative path is taken from the source directory for a release's own page (in `[tool.muru]`, `muru.toml` or the release's table), and from the file's directory for any other page in a file `muructl apply` reads, the daemon's own file included. |
| `path` | string |  | An application path the edge asks for the page, as an internal sub-request that sees `muru.original_status` and `muru.error_reason`. |
| `template` | string |  | A MiniJinja template the edge renders for each error, such as `<h1>{{ status }} {{ title }}</h1>`. Its values are `status`, `title`, `reason`, `description`, `request_id`, `retry_after`, `host`, `path`, `method`, `scheme`, `query`, `url`, `app` and `release`. It is checked when the configuration is applied. |

(config-deployment-host-name-limits)=
## `[host.NAME.limits]`

The operator's caps on the limits an application may ask for a request: a `limits` table of a virtual host, an application or a route, `[serve.limits]` in the serve file and `[run.limits]` in muru.local.toml. A cap is the most an application may have: it lowers what the application asks, or the built-in default where it asks nothing, and never raises or supplies a value.

The same keys apply at `[route.limits]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | the wider cap, else 5m | The longest a client may pause while sending a body. |
| `max_body_size` | string | the wider cap, else 100MB | The largest request body, for example 100MB. |
| `queue_timeout` | string | the wider cap, else 30s | The longest a request may wait for a worker. |
| `request_deadline` | string | the wider cap, else 10m | The longest a request may take to produce its response head. |
| `response_idle_timeout` | string | the wider cap, else 5m | The longest a worker may pause mid-response, and a client may take nothing of one. |
| `websocket_max_message_size` | string | the wider cap, else 64MB | The largest WebSocket message a client may send, for example 64MB. |

(config-deployment-host-name-maintenance)=
## `[host.NAME.maintenance]`

What maintenance mode lets through, the `maintenance` table of a release.

The same keys apply at `[app.NAME.release.ID.maintenance]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `bypass_cookie` | string |  | A `name=value` cookie that lets a client through. |
| `exempt_addresses` | array of strings |  | Client addresses, or ranges in CIDR form, served as usual, or the words loopback, private and unix: unix is the clients that are the peers of Unix socket listeners, which no address covers. |
| `exempt_paths` | array of strings |  | Path prefixes served as usual while the application is in maintenance. |
| `retry_after` | string | `"60s"` | The `Retry-After` the maintenance page carries, for example 5m. |

(config-deployment-host-name-request-headers)=
## `[host.NAME.request_headers]`

What a virtual host or a route does to the headers of a request before anything is asked to serve it: the `request_headers` table. The names are removed first, then the headers set.

The same keys apply at `[route.request_headers]` and `[overlay.NAME.routes.NAME.request_headers]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `remove` | array of strings |  | Headers removed from the request, by name. |
| `set` | table of strings |  | Headers set on the request, by name, each replacing any the client sent. |

(config-deployment-host-name-response-headers)=
## `[host.NAME.response_headers]`

What a virtual host or a route does to the headers of a response: the `response_headers` table. The names are removed first, then the headers set, then those added.

The same keys apply at `[route.response_headers]`, `[overlay.NAME.routes.NAME.response_headers]` and `[app.NAME.release.ID.requests.response_headers]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `add` | table of strings or arrays of strings |  | Headers added to the response beside any it has, by name: a value, or a list of values for a header sent more than once. |
| `remove` | array of strings |  | Headers removed from the response, by name. |
| `set` | table of strings |  | Headers set on the response, by name, each replacing any the response has. |

(config-deployment-host-name-tls)=
## `[host.NAME.tls]`

A certificate chain and private key, as PEM files.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `certificate` | string | required | The certificate chain, leaf first. A relative path is taken from the file's directory. |
| `key` | string | required | The private key. A relative path is taken from the file's directory. |

(config-deployment-overlay-name)=
## `[overlay.NAME]`

An `[overlay.NAME]` table: changes to named routes and to applications, applied over the base configuration while the overlay is active, by its schedule or by hand.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `advisory` | boolean | `false` | Its schedule only raises overlay.would_activate events; it is activated by hand only. |
| `apps` | table of tables, {ref}`[overlay.NAME.apps.NAME] <config-deployment-overlay-name-apps-name>` |  | Changes to applications, by name. |
| `cooldown` | string | `"10m"` | For an overlay its condition activates: how long after it ends its condition cannot activate it again. |
| `latch` | boolean | `false` | Once its schedule or its condition activates it, it stays active, past the window or the condition resolving, until a person ends it. |
| `max_per_hour` | integer | `4` | For an overlay its condition activates: the most activations by its condition in an hour. |
| `min_active` | string | `"5m"` | For an overlay its condition activates: the least it stays active, however soon the condition resolves. |
| `preconditions` | table, {ref}`[overlay.NAME.preconditions] <config-deployment-overlay-name-preconditions>` |  | What must hold for the overlay to activate. |
| `priority` | integer |  | Which of two active overlays setting the same field wins: the higher. Overlays that would conflict must both set one. |
| `routes` | table of tables, {ref}`[overlay.NAME.routes.NAME] <config-deployment-overlay-name-routes-name>` |  | Changes to routes, by the route's `name`. |
| `trigger` | table, {ref}`[overlay.NAME.trigger] <config-deployment-overlay-name-trigger>` |  | When the overlay is active on its own; by hand only without it. |
| `warm_up` | table, {ref}`[overlay.NAME.warm_up] <config-deployment-overlay-name-warm-up>` |  | What to start ahead of its schedule's windows. |

(config-deployment-overlay-name-apps-name)=
## `[overlay.NAME.apps.NAME]`

What an overlay changes on an application: its maintenance mode, and its scheduled capacity, for its default worker group or `group`. Capacity does not conflict between overlays: the highest floor and ceiling stand.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `answer` | string | `"read_only"` | How refused methods are answered, with the values a route's `methods.answer` takes. |
| `cap_workers` | integer |  | At most this many workers, whatever the policy and the autoscaler choose (issue 712): the lowest across overlays applies, and it wins over a floor. |
| `deny` | array of strings |  | Methods refused on each of the application's routes. |
| `freeze_deploys` | boolean | `false` | Refuse deploys and rollouts of the application unless overridden. |
| `group` | string | `"default"` | The worker group the capacity applies to; the default group without it. |
| `maintenance` | boolean |  | Maintenance mode while the overlay is active. |
| `max_workers` | integer |  | The most workers, a ceiling over the group's own. |
| `min_workers` | integer |  | The fewest workers, a floor over the group's own. |
| `mode` | string |  | The site mode on each of the application's routes. |
| `scale_in` | string | `"normal"` | `hold` keeps the group from scaling in; `normal` (the default) leaves it to the autoscaler's rules. |

(config-deployment-overlay-name-preconditions)=
## `[overlay.NAME.preconditions]`

What must hold for an overlay to activate.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `probe` | string |  | A path the `release_ready` release must answer with 2xx or 3xx, asked through the edge, such as /healthz. |
| `release_ready` | string |  | A release that must be ready, as app@release, or as release when the overlay changes routes of one application only. |

(config-deployment-overlay-name-routes-name)=
## `[overlay.NAME.routes.NAME]`

What an overlay changes on a route.

The same keys apply at `[overlay.NAME.routes.NAME.client_routes.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `answer` | string | `"read_only"` | How refused methods are answered, with the values a route's `methods.answer` takes. |
| `client_routes` | table of tables, {ref}`[overlay.NAME.routes.NAME] <config-deployment-overlay-name-routes-name>` |  | Routes for client classes at the route's host and path, by class: each a copy of the route with these changes, or the route for that class already there with them. |
| `deny` | array of strings |  | Methods refused, as the route's `methods.deny`. |
| `error_pages` | table of tables, {ref}`[host.NAME.error_pages.STATUS] <config-deployment-host-name-error-pages-status>` |  | Error pages, by status or status:reason, each in place of the route's page for the same key. |
| `mode` | string |  | The site mode. |
| `rate_limits` | array of strings |  | The rate limits, in place of the route's. |
| `request_headers` | table, {ref}`[host.NAME.request_headers] <config-deployment-host-name-request-headers>` |  | The headers removed from and set on the route's requests, in place of the route's `request_headers`. |
| `response_headers` | table, {ref}`[host.NAME.response_headers] <config-deployment-host-name-response-headers>` |  | The headers removed from, set on and added to the route's responses, in place of the route's `response_headers`. |
| `target` | table, {ref}`[overlay.NAME.routes.NAME.target] <config-deployment-overlay-name-routes-name-target>` |  | What serves the route instead. |
| `traffic` | table, {ref}`[overlay.NAME.routes.NAME.traffic] <config-deployment-overlay-name-routes-name-traffic>` |  | The traffic policy: a pin sends every request to one release. |

(config-deployment-overlay-name-routes-name-target)=
## `[overlay.NAME.routes.NAME.target]`

What serves a route under an overlay: one of an application, a static directory or an upstream.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `app` | string |  | An application. |
| `static` | string |  | A directory the edge serves. A relative path is taken from the file's directory. |
| `upstream` | string |  | An HTTP upstream. |

(config-deployment-overlay-name-routes-name-traffic)=
## `[overlay.NAME.routes.NAME.traffic]`

An overlay's traffic policy for a route.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `pin` | string |  | Send every request to this release of the route's application. |
| `split` | table of integers |  | Shares by release, in place of the route's split. |

(config-deployment-overlay-name-trigger)=
## `[overlay.NAME.trigger]`

When an overlay is active on its own.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `condition` | string |  | A named condition: the overlay is active while it is firing, and ends once it has resolved. |
| `external` | boolean | `false` | Whether the signed webhook of the `[overlay_webhook]` table may activate and end it. |
| `schedule` | table, {ref}`[overlay.NAME.trigger.schedule] <config-deployment-overlay-name-trigger-schedule>` |  | A window in time. |

(config-deployment-overlay-name-trigger-schedule)=
## `[overlay.NAME.trigger.schedule]`

A window in time: one-off, from `start` until `end` when it has one, or recurring, from each time `cron` names for `duration`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cron` | string |  | When each window starts, as a cron expression such as '0 2 * * *' (see [`cron::Cron`]). |
| `duration` | string |  | How long each recurring window lasts, such as 1h. |
| `end` | string |  | When it ends; it stays active until ended or promoted without it. |
| `start` | string |  | When it starts, as a local date and time such as 2026-11-02T09:00, or with an offset. |
| `timezone` | string | the daemon's system time zone | The time zone local times are in, such as Australia/Sydney; the daemon's own zone without it. |

(config-deployment-overlay-name-warm-up)=
## `[overlay.NAME.warm_up]`

An overlay's warm-up: for `lead` before each window of its schedule, `start_release` runs, so a switch to it lands on warm workers.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `lead` | string | required | How long before the window, such as 30m. |
| `start_release` | string |  | The release to start, as app@release, or as release when the overlay changes routes of one application only. |

(config-deployment-rate-limit-name)=
## `[rate_limit.NAME]`

A `[rate_limit.NAME]` table: a token bucket for each key, which requests of the matching classes draw from.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `action` | string | `"reject"` | `reject` (the default) answers 429, `delay` holds the request up to `max_delay` first, `log` only counts. |
| `burst` | integer | the rate's count | How many requests a full bucket allows at once. |
| `headers` | boolean | `false` | Send the RateLimit-Policy and RateLimit fields with a 429. |
| `ipv4_prefix` | integer | `32` | The leading bits of an IPv4 address that make the key (32). |
| `ipv6_prefix` | integer | `64` | The leading bits of an IPv6 address that make the key (64). |
| `key` | string or array of strings | `"address"` | What a bucket is kept for: `address` (the default), `client_class`, `header:NAME`, `cookie:NAME`, or a list of them. |
| `match` | table, {ref}`[rate_limit.NAME.match] <config-deployment-rate-limit-name-match>` |  | Which requests draw from the buckets; all of them without it. |
| `max_delay` | string | `"1s"` | The longest a request is held under `delay`. |
| `rate` | string | required | How fast a bucket fills, for example 2/s, 100/m or 1000/h. |

(config-deployment-rate-limit-name-match)=
## `[rate_limit.NAME.match]`

The requests a rate limit or route applies to.

The same keys apply at `[route.match]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of strings |  | Client classes. |

(config-deployment-request-filter)=
## `[[request_filter]]`

A `[[request_filter]]` table: a name for some requests, which the access log's lists, the lists of `muructl requests --follow` and other filters choose them by. A request matches when every key given holds, and a key with several entries holds when any of them does, except `all_of` and `none_of`. A filter only says which requests are seen, and changes nothing for them.

The same keys apply at `[[app.NAME.request_filter]]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `all_of` | string or array of strings |  | Request filters that all have to match. |
| `any_of` | string or array of strings |  | Request filters, at least one of which has to match: names, `http-errors:STATUS`, `slow:DURATION` and `path:PATTERN`. |
| `app` | string or array of strings |  | The application the request is for, or a list of them. A key of a filter for the whole node alone. |
| `exact` | boolean | `false` | Whether each of `paths` covers that path alone, and not the paths under it. |
| `group` | string or array of strings |  | The worker group that served the request, or a list of them. |
| `match` | table, {ref}`[request_filter.match] <config-deployment-request-filter-match>` |  | The client classes, hosts and methods of the requests, each list any of its entries. |
| `name` | string | required | The filter's name: lowercase letters, digits and hyphens, up to 63 characters. `errors`, `http-errors`, `websocket-errors` and `slow` are Muru's own filters, and `all`, `none` and `path` are entries of a list, so no filter may have one of these names. |
| `none_of` | string or array of strings |  | Request filters none of which may match. |
| `paths` | array of strings |  | Path patterns, one of which covers the request's path: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/healthz` covers `/healthz` and every path under it. A filter for every application compares the path the client sent; one that names an application, or that an application or a project defines, the path the application sees. |
| `reason` | string or array of strings |  | Muru's reason for a response it made itself, such as `queue_timeout`, or a list of them. |
| `slower_than` | string |  | The least total time, for example 500ms. The record of a WebSocket closing never matches, since its time is how long the socket was open. |
| `status` | integer or string or array of integers or strings |  | The response's status: a number such as 404, a range such as `500-503`, a class such as `4xx`, or a list of these. |
| `virtual_host` | string or array of strings |  | The virtual host that took the request, by its name in the configuration, or a list of them. A key of a filter for the whole node alone. |
| `websocket_close` | string or array of strings |  | How a WebSocket closed, on the record of it closing: `normal`, `going_away`, `idle_timeout`, `drained`, `abnormal`, `too_large`, `protocol_error`, `server_error` or `other`, or a list of them. |

(config-deployment-request-filter-match)=
## `[request_filter.match]`

The requests a worker group takes for its paths: every list given must name the request's class, host or method.

The same keys apply at `[app.NAME.release.ID.groups.NAME.match]` and `[app.NAME.release.ID.requests.match]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of strings |  | Client classes. |
| `host` | array of strings |  | Hosts: a virtual host's name or a name it answers to, or under `muructl run` the name the request carries. |
| `method` | array of strings |  | Methods, compared in upper case. |

(config-deployment-route)=
## `[[route]]`

A route, one of the `[[route]]` entries: a path prefix of a virtual host to an application.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `accept_redirects_from` | array of strings |  | Applications other than the route's own (or a static route's fallback) whose internal redirects may reach the route. A static route with no fallback needs it for any redirect to reach it. |
| `app` | string |  | The application whose serving release takes the requests; empty for a static or upstream route. |
| `auth` | table, {ref}`[route.auth] <config-deployment-route-auth>` |  | An authorization decision the edge asks an application for before it serves the route. |
| `cache` | table, {ref}`[route.cache] <config-deployment-route-cache>` |  | The cache headers files are sent with. |
| `case` | string | `"strict"` | `strict` (the default), which matches names as they are on disk, or `insensitive`. |
| `chunked_body` | string | `"reject"` | What becomes of a request body sent without a length, a chunked one, in place of what the application's rules say: `reject` answers 411, and `stream` passes it to the application as it arrives, with no `CONTENT_LENGTH`. For a route to an application, and not with `upload`. |
| `compression` | table, {ref}`[host.NAME.compression] <config-deployment-host-name-compression>` |  | How the route's responses are compressed, each key replacing the host's, or else the daemon's `[compression]` value. |
| `error_override` | table, {ref}`[host.NAME.error_override] <config-deployment-host-name-error-override>` |  | Replace the application's own error responses with error pages. |
| `error_pages` | table of tables, {ref}`[host.NAME.error_pages.STATUS] <config-deployment-host-name-error-pages-status>` |  | Custom error pages, by status or status:reason. |
| `fallback` | table, {ref}`[route.fallback] <config-deployment-route-fallback>` |  | What takes a request no file answers. |
| `hash` | array of strings | `["sha256"]` | The digests computed while receiving: sha256 (the default), sha384, sha512 or sha1; an empty list for none. |
| `host` | string | required | The virtual host. |
| `index` | array of strings | `["index.html"]` | The files tried, in order, when a directory is requested. |
| `internal` | boolean | `false` | Reachable only through internal redirects: a client's request for the path is answered 404. |
| `limits` | table, {ref}`[host.NAME.limits] <config-deployment-host-name-limits>` |  | The most the route's application may have for a request: caps on what it asks, in place of the application's and the host's `limits` and within the daemon's `[limits]`. A cap lowers what the application asks and never supplies a value. On a route with no application behind it, an upstream's or a static directory's, these are the values themselves, within the host's and the daemon's caps. |
| `match` | table, {ref}`[rate_limit.NAME.match] <config-deployment-rate-limit-name-match>` |  | The client classes the route takes; every request without it. Among routes with the same path, one naming the request's class comes first. |
| `max_file_size` | string |  | The largest uploaded file, for example 512MB; no limit without it. |
| `max_files` | integer | `100` | The most files in one request. |
| `methods` | table, {ref}`[route.methods] <config-deployment-route-methods>` |  | Methods the route refuses. |
| `mode` | string |  | The site mode passed to the application as muru.site_mode, for example read-only. |
| `name` | string |  | A name for the route, unique among routes, by which overlays change it. |
| `path` | string | `"/"` | The path prefix, `/` for everything. The longest prefix wins. It is written as text, such as `/café`, and matched against the request's decoded path. |
| `precheck` | boolean | `false` | Ask the application with the request's headers alone first, and read the body only when it answers 2xx. |
| `rate_limits` | array of strings |  | The `[rate_limit.NAME]` tables applied to the route's requests, after the host's. |
| `redirect_slash` | boolean | `true` | Whether a directory asked for without a trailing slash is redirected to the slash form. |
| `request_encoding` | string | `"reject"` | What becomes of a request body with a `Content-Encoding`, in place of what the application's rules say: `reject` answers 415, `decode` has the edge decode gzip, zstd or br, and `pass` gives the application the body as the client sent it. For a route to an application. |
| `request_headers` | table, {ref}`[host.NAME.request_headers] <config-deployment-host-name-request-headers>` |  | Headers removed from, and set on, the route's requests before anything is asked to serve them, after the host's. |
| `response_headers` | table, {ref}`[host.NAME.response_headers] <config-deployment-host-name-response-headers>` |  | Headers removed from, set on and added to every response to the route's requests, after the host's. |
| `rewrite` | table, {ref}`[route.rewrite] <config-deployment-route-rewrite>` or array of tables, {ref}`[route.rewrite] <config-deployment-route-rewrite>` |  | Rewrite rules, one table or a list of them: requests the route takes whose path, as the client sent it, matches a rule's `from` are served as its `to`, any path of the route's host, or redirected there. |
| `spool_quota` | string | `"10GB"` | What the application's stored uploads may hold at once when a request on the route arrives. |
| `static` | string |  | The directory served by the edge, instead of an application. A relative path is taken from the file's directory. |
| `strip_prefix` | string |  | The leading part of `path` that is where the application lives: `path` itself, or a leading part of it whole segments long, so `/sub` of `/sub/path` and never `/su`. An application's release gets it as SCRIPT_NAME, after a trusted X-Forwarded-Prefix and before a mount's path, and its mounts and worker groups are matched against the rest of the path. An upstream, a managed HTTP release or a detour is sent the rest of the path, with this part appended to X-Forwarded-Prefix. A static route takes it only with a fallback, which it applies to. Without it nothing is stripped. |
| `traffic` | table, {ref}`[route.traffic] <config-deployment-route-traffic>` |  | How requests are shared between the application's releases; without it every request goes to the serving release. |
| `upload` | string |  | `multipart` or `raw` makes the edge receive and store uploads before the application sees the request; off without it. |
| `upstream` | string |  | The HTTP upstream that takes the requests, instead of an application. |

(config-deployment-route-auth)=
## `[route.auth]`

A route's authentication sub-request: the edge sends a bodiless GET to an application path and serves the route only when that answers 2xx.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `app` | string |  | The application that decides; empty when an upstream does. |
| `cache` | table, {ref}`[route.auth.cache] <config-deployment-route-auth-cache>` |  | Remember allowing decisions for a while (off without it). |
| `copy_headers` | array of strings |  | Response headers of an allowing answer added to the request as trusted headers; a client's own copies are always removed. |
| `path` | string | required | The path asked, usually of an internal mount or route. |
| `timeout` | string | `"2s"` | How long the handler has, queueing included, for example 2s. |
| `upstream` | string |  | The HTTP upstream that decides, instead of an application. |

(config-deployment-route-auth-cache)=
## `[route.auth.cache]`

How long and by what an allowing decision is remembered.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `key` | array of strings | required | What a decision is keyed by: `cookie:NAME` and `header:NAME` entries. A request with none of them present is never served from the cache. |
| `ttl` | string | required | How long a decision stands, for example 30s. |

(config-deployment-route-cache)=
## `[route.cache]`

A static route's cache headers.

The same keys apply at `[app.NAME.release.ID.static.cache]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `except` | array of strings |  | Files that get no-cache instead, by pattern on their path within the route. |
| `immutable` | boolean | `false` | Whether files are marked immutable. |
| `max_age` | string |  | How long clients may keep a file, for example 1y or 1h. |

(config-deployment-route-fallback)=
## `[route.fallback]`

A static route's fallback: an application, or a file within the directory.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `app` | string |  | The application that takes requests no file answers. |
| `file` | string |  | The file served for paths with no file of their own. |
| `upstream` | string |  | The HTTP upstream that takes them instead. |

(config-deployment-route-methods)=
## `[route.methods]`

A route's method restrictions.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `answer` | string | `"read_only"` | `read_only` (the default) answers 503 read_only; `method_not_allowed` answers 405 with the methods left in Allow. |
| `deny` | array of strings |  | The methods refused, for example POST, PUT, PATCH and DELETE. |

(config-deployment-route-rewrite)=
## `[route.rewrite]`

A rewrite rule, one of the `[[tool.muru.rewrite]]` entries of a project, of a declared release's `rewrite`, or of a route's `rewrite`: a request whose whole path matches `from` is served as `to`, with its method and body kept, or with `redirect` is answered with a redirect there. A list's rules are tried in the order written and the first that matches is used; the path it gives is not tried against the list again.

The same keys apply at `[[route.rewrite]]` and `[[app.NAME.release.ID.rewrite]]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `from` | string | required | The path the rule is for, whole: `{name}` stands for exactly one segment and a last `{name...}` for the rest of the path, so `/p/{id}` matches `/p/7` and not `/p/7/edit`. A project's rule matches the path the release sees, a route's the path the client sent. |
| `method` | string | `"keep"` | For a redirect: `keep` (the default) has the client repeat its method and body, with 307 or 308; `get` has it ask again with a GET, with 302 or 301. `keep`: The method and the body are sent again to the new place. `get`: The client asks the new place with a GET. |
| `query` | string | `"keep"` | What becomes of the client's query string: `keep` (the default), `drop`, or `merge`, which adds it to the one `to` carries. `keep`: The client's query string goes with the request. `drop`: It is left off, and the one `to` carries, if any, is used. `merge`: It follows the one `to` carries. |
| `redirect` | string |  | Answer a redirect to `to` in place of serving it: `temporary` or `permanent`. `temporary`: Asked again each time: 307, or 302 where the method becomes GET. `permanent`: Remembered by the client: 308, or 301 where the method becomes GET. |
| `to` | string | required | Where the request goes: a path with the captures of `from` in it, or for a redirect an `http://` or `https://` URL as well. A project's path is within the application. |

(config-deployment-route-traffic)=
## `[route.traffic]`

A route's traffic policy: the share of requests each release takes, the key requests are bucketed by, and stickiness.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `classes` | table of strings |  | The release, by id, or `upstream:NAME`, that takes every request of a client class, ahead of stickiness and the split. |
| `hash_key` | string | `"cookie"` | What a request is bucketed by: `cookie` (the default, an anonymous id cookie the edge issues), `header:NAME`, `cookie:NAME`, or `client` (the client address). A missing header or cookie falls back to the client address. |
| `salt` | string | the route's host and path | Mixed into the hash, so two routes split the same users differently. |
| `split` | table of integers |  | Percent of requests to each release, by id; the application's serving release takes the rest. A release at 0 is reached only by preview or by a sticky cookie. |
| `sticky` | boolean | `false` | Whether a client keeps the release it first got, through a cookie. |
| `sticky_grace` | string | `"10m"` | How long sticky clients keep a release that is leaving the route alive, for example 10m. |

(config-deployment-service-name)=
## `[service.NAME]`

A service, one of the `[service.NAME]` tables: a named command the daemon keeps running, which takes no requests from the edge.

The same keys apply at `[app.NAME.release.ID.services.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `autostart` | boolean | `true` | Whether the service starts with the daemon. With `false` it is defined and listed, and runs only between `muructl service start` and a stop. |
| `command` | array of strings |  | The program and its arguments, run without a shell. A bare name is found on `PATH`, and a relative path with a directory in it is taken from `cwd`. Each argument is a template: `${service:index}` is the instance's index and `${service:run_dir}` its own directory under the runtime directory, beside `${place:NAME}` and `${env:NAME}`; `$$` is a `$`. |
| `cwd` | string | a directory of the service's own under the state directory | The directory the command runs in. A relative path is taken from the file's directory. |
| `description` | string |  | One line shown by `muructl service list` and `status`. |
| `env` | table of strings or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-placevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-templatevalue>` or tables, {ref}`[app.NAME.env.NAME] <config-deployment-app-name-env-name-inputvalue>` |  | Environment variables: a value, a secret reference resolved each time an instance starts, a place or a template, which takes `${service:index}` and `${service:run_dir}` as `command` does. |
| `group` | string | the user's primary group | The group the instances run as. |
| `instances` | integer | `1` | How many copies of the command run. |
| `liveness` | table, {ref}`[service.NAME.liveness] <config-deployment-service-name-liveness>` |  | A check that an instance still answers, made for as long as it runs; one that fails it is stopped and started again. |
| `memory` | table, {ref}`[service.NAME.memory] <config-deployment-service-name-memory>` |  | What an instance's process group may hold in memory; one over a limit is stopped and started again. |
| `on_idle` | string | `"run"` | For a project's service, whether it runs on while the application's host is stopped for idleness (`run`) or stops with it and starts when a request wakes it (`stop`). `run`: It runs on. `stop`: It stops with the host and starts when a request wakes it. |
| `readiness` | table, {ref}`[service.NAME.readiness] <config-deployment-service-name-readiness>` |  | How an instance is known to be up. |
| `reload_signal` | string |  | The signal `muructl service signal NAME reload` sends. |
| `required` | boolean | `false` | For a project's service under `muructl serve`: the container is not ready while the service is not running, and muructl exits when it has failed. |
| `restart` | table, {ref}`[service.NAME.restart] <config-deployment-service-name-restart>` |  | What happens when an instance exits. |
| `stop_group` | boolean | `false` | Send the stop signal to the instance's whole process group, not its leader alone. The kill after `stop_timeout` always goes to the group. |
| `stop_signal` | string | `"TERM"` | The signal that asks an instance to stop: TERM, INT, QUIT, HUP, USR1, USR2 or WINCH. |
| `stop_timeout` | string | `"10s"` | How long an instance asked to stop has before it is killed. |
| `switch` | string | `"stop-first"` | For a project's service, what happens when another release takes over: `stop-first` stops the old release's instances before the new release's are started, and `start-first` starts the new and stops the old once the new are ready. `stop-first`: The old release's instances stop before the new release's start. `start-first`: The new release's instances are ready before the old ones stop. |
| `umask` | string | the daemon's | The umask of the instances, in octal. |
| `user` | string | the service user | The user the instances run as, when the daemon runs as root. |

(config-deployment-service-name-liveness)=
## `[service.NAME.liveness]`

The `liveness` table of a service: a check that a running instance still answers. One of `tcp`, `unix`, `http` and `command` says how.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `command` | array of strings |  | Alive while this command, run as the service's user with its environment, exits 0. |
| `failures` | integer | `3` | How many checks in a row fail before the instance is stopped; at least 1. |
| `http` | string |  | Alive while a GET of this `http://` URL answers 2xx or 3xx. |
| `interval` | string | `"10s"` | How often the check is made. |
| `tcp` | string |  | Alive while a TCP connection to this `host:port` is accepted. |
| `timeout` | string | `"2s"` | How long one check may take. |
| `unix` | string |  | Alive while a connection to this Unix socket is accepted. |

(config-deployment-service-name-memory)=
## `[service.NAME.memory]`

The `memory` table of a service: the limits an instance's memory is held to, as a worker's are, measured as the proportional set size of its process group. Over one, the instance is stopped as a stop stops it and the restart policy judges the exit as a failure.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `hard_limit` | string |  | Over this the instance is stopped at once and started again, for example 1200MB; off when absent. |
| `soft_for` | string | `"2m"` | How long an instance may stay over the soft limit. |
| `soft_limit` | string |  | Over this for soft_for, the instance is stopped and started again, for example 800MB; off when absent. |

(config-deployment-service-name-readiness)=
## `[service.NAME.readiness]`

The `readiness` table of a service: how an instance is known to be up. One of `after`, `tcp`, `unix`, `http` and `command` says how; `after = '1s'` when none does.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `after` | string |  | Ready once the process has stayed up this long. |
| `command` | array of strings |  | Ready once this command, run as the service's user with its environment, exits 0. |
| `http` | string |  | Ready once a GET of this `http://` URL answers 2xx or 3xx. |
| `interval` | string | `"500ms"` | How often a form that probes tries. |
| `tcp` | string |  | Ready once a TCP connection to this `host:port` is accepted. |
| `timeout` | string | `"60s"` | How long an instance has to be ready before it is stopped. |
| `unix` | string |  | Ready once a connection to this Unix socket is accepted. |

(config-deployment-service-name-restart)=
## `[service.NAME.restart]`

The `restart` table of a managed HTTP release: what happens when an instance exits.

The same keys apply at `[app.NAME.release.ID.restart]` and `[app.NAME.service.NAME.restart]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `delay` | string | `"1s"` | The wait before the next start after a run that lasted, and after the first quick exit. |
| `give_up_after` | integer |  | Quick exits in a row after which the instance is left failed until it is restarted by hand. Without it the instance is started again every `max_delay`, without end. |
| `max_delay` | string | `"1m"` | The longest wait: the wait doubles with each quick exit in a row up to this. |
| `policy` | string | `"always"` | When an instance that exited is started again: `always`, after any exit; `on-failure`, after a failure, with a clean exit left alone; or `never`. `always`: After any exit. `on-failure`: After a failure; a clean exit is left alone. `never`: Never. |
| `stable_after` | string | `"1m"` | A run this long was not a quick exit, and clears the count of them. |
| `success_exit_codes` | array of integers | `[0]` | The exit statuses that count as a clean exit. Any other status, and death by a signal, is a failure. |

(config-deployment-upstream-name)=
## `[upstream.NAME]`

An HTTP upstream, one of the `[upstream.NAME]` tables: an unmanaged HTTP server that routes, fallbacks, traffic shares and authentication sub-requests can target.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `addresses` | array of strings | required | Where the server listens: `host:port` entries, or `unix:/path` for a Unix socket. Requests take the addresses in turn, and one that fails is set aside for a while. |
| `connect_timeout` | string | `"5s"` | How long a connection may take to open, for example 5s. |
| `health` | table, {ref}`[upstream.NAME.health] <config-deployment-upstream-name-health>` |  | Active health checks and passive ejection. |
| `protocol` | string | `"http1"` | `http1` (the default), `h2c` (HTTP/2 in the clear, by prior knowledge) or `h2` (HTTP/2 over TLS). |
| `sendfile_header` | string |  | A second response header honored as `X-Muru-Sendfile` is, such as `X-Sendfile`. |
| `sendfile_roots` | array of strings |  | Directories a path in a trusted `X-Muru-Sendfile` response header must lie in for the edge to serve the file; with none every hint is refused. A relative path is taken from the file's directory. |
| `tls` | table, {ref}`[upstream.NAME.tls] <config-deployment-upstream-name-tls>` |  | Connect with TLS; `h2` implies it. |
| `trust_muru_headers` | boolean | `false` | Honor X-Muru-Redirect from the upstream, as from an application: its X-Muru-* response headers are otherwise removed. |

(config-deployment-upstream-name-health)=
## `[upstream.NAME.health]`

An upstream's health checks: probes of each address, and the ejection of one whose requests fail.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `eject_after` | integer | `3` | Failed requests in a row before an address is ejected; 0 never ejects. |
| `eject_for` | string | `"30s"` | How long an ejected address is left out before a request tries it again, for example 30s; doubled each time the trial fails, up to ten times as long. |
| `healthy_after` | integer | `2` | Successful probes in a row before it is healthy again. |
| `interval` | string | `"10s"` | How often each address is probed, for example 10s. |
| `path` | string |  | The path probed with a GET, healthy on 2xx or 3xx; without it a connection that opens is healthy. |
| `timeout` | string | `"2s"` | How long a probe may take, for example 2s. |
| `unhealthy_after` | integer | `3` | Failed probes in a row before an address is unhealthy. |

(config-deployment-upstream-name-tls)=
## `[upstream.NAME.tls]`

How an upstream's TLS connections are made.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `ca` | string |  | A PEM file of the certificates trusted; the public roots without it. A relative path is taken from the file's directory. |
| `server_name` | string | the address's host | The name the certificate must carry, sent as SNI; the address's host without it. |
| `verify` | boolean | `true` | Check the certificate. |
