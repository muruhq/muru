<!-- Generated from crates/muru-config by tests/reference.rs; do not edit. -->

# The project's [tool.muru] table

The keys an application ships with: the `[tool.muru]` table of its `pyproject.toml`, or the same keys at the top level of a `muru.toml` beside it. A project with both uses its `muru.toml`: the `[tool.muru]` table is then not read, and the two are never merged. Every key is optional. A command line flag, or a release declared to the daemon, takes precedence over the key.

The JSON Schema of the same keys, for an editor that checks TOML against one, is `https://docs.muruhq.dev/en/latest/schema/project.schema.json`.

[Configuration](../../how-it-works/configuration.md) says which settings are the node's and which are one application's, and how this file is laid with the others.

(config-project-tool-muru)=
## `[tool.muru]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `accel_redirect` | boolean | `false` | Treat an `X-Accel-Redirect` response header as an internal redirect, for the default mount and any mount that does not say otherwise. |
| `app` | string | `[project] name`, else the entrypoint's module | The application the project is, for the commands that take the project's application when none is named. |
| `build` | table, {ref}`[tool.muru.build] <config-project-tool-muru-build>` |  | When and how the environment is built. |
| `bytecode` | string | `"redirect"` | Where compiled bytecode goes under the daemon. `redirect`: A writable directory of the release's own under the state directory, so nothing lands in the source tree (the default). `source`: `__pycache__` beside the source, as Python does by default; what a release with precompiled bytecode uses. `off`: No bytecode is written. |
| `cgi_local_redirect` | boolean | `false` | Treat a 200 response with a `Location` starting with `/` and no body as an internal redirect, the CGI convention. |
| `client_class` | array of tables, {ref}`[[tool.muru.client_class]] <config-project-tool-muru-client-class>` |  | The application's own client classes: rules that name the class of a request to this application that the operator's rules left `default`, for its worker groups and its requests rules to match. A class of the same name in this mode's file for the application, or in the operator's, takes this one's place. A list file is taken from the project. |
| `commands` | table of tables, {ref}`[tool.muru.commands.NAME] <config-project-tool-muru-commands-name>` |  | Commands the application declares, by name: run with the release on request, with inputs. |
| `concurrency` | integer | `1000` | Requests an ASGI worker's event loop takes at once. |
| `entrypoint` | string |  | The application as module:callable. |
| `env` | table of strings or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-placevalue>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-templatevalue>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-inputvalue>` |  | Environment variables for the workers: a value, a secret reference resolved when the release starts, a place, whose absolute path the variable is given, or a template built from places and other variables. |
| `error_override` | table, {ref}`[tool.muru.error_override] <config-project-tool-muru-error-override>` |  | Replace the application's own error responses with error pages. |
| `error_pages` | table of tables, {ref}`[tool.muru.error_pages.STATUS] <config-project-tool-muru-error-pages-status>` |  | Custom error pages, by status or status:reason. |
| `factory` | boolean | `false` | Whether the entrypoint is a factory returning the application. |
| `factory_phase` | string | `"worker"` | When a factory is called. `worker`: In each worker, after the post_fork hook. `host`: Once in the host, during preload. |
| `groups` | table of tables, {ref}`[tool.muru.groups.NAME] <config-project-tool-muru-groups-name>` |  | Worker groups by name. |
| `grpc_web_origins` | array of strings |  | The origins whose pages may call the gRPC methods through gRPC-Web, or `*`. |
| `handoff` | string |  | The interface the entrypoint's requests may be handed to. `asgi`: Continue the request as an ASGI application on the event loop. `wsgi`: Continue the request as a WSGI callable on the thread pool. |
| `hooks` | string |  | The module providing the lifecycle hooks. |
| `import_report` | boolean | `false` | Record the host's imports with unwrapt's profile recorder as it loads the application, for `muructl debug imports`, with or without `lazy_imports`. The project's environment needs the unwrapt package. |
| `instrumentation` | array of tables, {ref}`[[tool.muru.instrumentation]] <config-project-tool-muru-instrumentation>` |  | The instrumentation modules, in order, each with its settings, imported before anything of the application. |
| `interface` | string | `"auto"` | The interface the entrypoint speaks. `auto`: Detect from the callable: a coroutine function or an object with an `async def __call__` is ASGI, anything else WSGI. `wsgi`: PEP 3333. `asgi`: ASGI 3. `grpc`: gRPC services: the entrypoint is a registration function given a server to add grpcio servicers to. |
| `lazy_imports` | boolean | `false` | Defer imports with unwrapt: each module's `__lazy_modules__` from Python 3.11 to 3.14, and the `[tool.unwrapt.lazy_modules]` table on every version. The project's environment needs the unwrapt package. |
| `logging` | table, {ref}`[tool.muru.logging] <config-project-tool-muru-logging>` |  | How Python logging is set up in the workers. |
| `loop` | string | `"asyncio"` | The event loop a worker runs its ASGI and gRPC applications on. It does nothing in a worker that serves only WSGI. `asyncio`: Python's own. `uvloop`: uvloop's, which the project's environment must have installed, or the release fails. |
| `maintenance` | table, {ref}`[tool.muru.maintenance] <config-project-tool-muru-maintenance>` |  | What maintenance mode lets through. |
| `max_body_size` | string | `"10MB"` | The largest body of a request the release serves, for example 50MB, which the edge enforces. |
| `max_lifetime` | string |  | How long a worker lives before it is replaced. |
| `max_queued_requests` | integer | `0` | How many requests may wait for a worker at once, in each worker group, which the edge enforces: one more is answered 503. 0 for no limit but the application's and the edge's. |
| `max_requests` | integer |  | Requests a worker serves before it is replaced. |
| `max_surge` | integer | `1` | How many workers a group may run over its count while workers are swapped: recycled, or restarted on request. A replacement is started before the old worker stops while the group is within it; with 0 the old worker stops first. |
| `max_unavailable` | integer | `0` | How many workers a group may run under its count while workers are swapped. Both this and `max_surge` 0 is refused. |
| `memory` | table, {ref}`[tool.muru.memory] <config-project-tool-muru-memory>` |  | The memory policy for the workers. |
| `mounts` | table of tables, {ref}`[tool.muru.mounts.NAME] <config-project-tool-muru-mounts-name>` |  | Mounts by name. |
| `pack` | table, {ref}`[tool.muru.pack] <config-project-tool-muru-pack>` |  | What `muructl source pack` puts in the archive of the project's source, which the daemon, `muructl run` and `muructl serve` ignore. |
| `places` | table of strings or tables, {ref}`[tool.muru.places.NAME] <config-project-tool-muru-places-name>` |  | The directories the application needs besides its source and its data directory, by name: a default as a place reference such as `media:reports` or a relative path in the source, a table with `default`, `create` and `mode`, or `{}` for a place every way of running must bind. `NAME:SUBDIR` names one in `sendfile_roots`, a static entry's `dir` and an `env` value, and the application is given `MURU_PLACE_NAME`. |
| `preload` | string | `"auto"` | Whether the application is imported once, in the host, before the workers are forked from it. `auto`: Preload when the import check passes, otherwise import per worker. `true`: Preload, and fail the release when the import check does not pass. `false`: Import in every worker. |
| `preload_modules` | array of strings |  | Modules the host imports after the entrypoint and the mounts, and before the `on_load` and `pre_fork` hooks, so a module the application only imports on first use is loaded once before the fork rather than in every worker. With per-worker imports each worker imports them as part of its load. A module that cannot be imported fails the load. |
| `processes` | integer | `1`; under `muructl serve`, the container's CPU limit, else the CPU count | The default group's worker processes. |
| `python` | string | found at start | The interpreter: a path, or a request in uv's syntax such as "3.13", "3.14t" or ">=3.12". |
| `reflection` | boolean | `false` | Serve gRPC server reflection for the registered services. |
| `request_filter` | array of tables, {ref}`[[tool.muru.request_filter]] <config-project-tool-muru-request-filter>` |  | The project's own request filters: names for some of the application's requests, which `access_log` and `access_log_exclude` in the run and serve tables name, and the lists of `muructl requests APP --follow`. A filter of the same name that whoever runs the application defines takes this one's place. |
| `requests` | array of tables, {ref}`[[tool.muru.requests]] <config-project-tool-muru-requests>` |  | Rules for some of the release's requests: what they may do, their body size, timeouts, uploads, compression and response headers. The release's own keys are for every request no rule covers. |
| `rewrite` | array of tables, {ref}`[[tool.muru.rewrite]] <config-project-tool-muru-rewrite>` |  | Rewrite rules: paths of the application served as other paths of it, or redirected, tried in the order written against the path the release sees. |
| `run` | table, {ref}`[tool.muru.run] <config-project-tool-muru-run>` |  | How `muructl run` serves the project, which the daemon ignores. |
| `scaling` | table, {ref}`[tool.muru.scaling] <config-project-tool-muru-scaling>` |  | How the default group is scaled; static when absent. |
| `sendfile_header` | string |  | A second response header honored as `X-Muru-Sendfile` is, such as `X-Sendfile` for the frameworks that send that one. |
| `sendfile_roots` | array of strings |  | Directories a path in an `X-Muru-Sendfile` response header must lie in for the file to be served, for the default mount and any mount that does not say otherwise; with none every hint is refused. `source:SUBDIR`, or a relative path, is taken from the project's directory, the release's source, and `media:SUBDIR` from the media part. |
| `serve` | table, {ref}`[tool.muru.serve] <config-project-tool-muru-serve>` |  | How `muructl serve` runs the project in a container, which the daemon and `muructl run` ignore. |
| `services` | table of tables, {ref}`[tool.muru.services.NAME] <config-project-tool-muru-services-name>` |  | Services the application declares, by name: commands kept running beside the release while it serves. |
| `static` | array of tables, {ref}`[[tool.muru.static]] <config-project-tool-muru-static>` |  | The application's own static directories, served by the edge from the release's source, which is the project directory under `muructl run`. |
| `switch_interval` | string | Python's own, 5ms | How long a thread computing in Python keeps the GIL once another waits for it, for example 2ms, as `sys.setswitchinterval` takes it. A value the application's own code sets holds over it, and it does nothing in a worker without a GIL. |
| `sync_threads` | integer | `8` | Threads for synchronous code called from an ASGI application. |
| `threads` | integer | `4` | Application threads per worker. |
| `timeouts` | table, {ref}`[tool.muru.timeouts] <config-project-tool-muru-timeouts>` |  | The timeouts the host enforces on its workers, and those of a request the release serves, which the edge enforces. |
| `tracing` | boolean or table, {ref}`[tool.muru.tracing] <config-project-tool-muru-tracing>` | `false` | Trace the application with wrapture: `true` to use the configuration wrapture finds itself, or a table naming the file. The project's environment needs the wrapture package. |
| `tracing_middleware` | boolean | `false` | Wrap the entrypoint's application in wrapture's request middleware when tracing is on, so each request records as one tree. For an application no framework instrumentation records requests for. |
| `vars` | table of strings or tables, {ref}`[tool.muru.vars.NAME] <config-project-tool-muru-vars-name>` |  | Values declared once by name, which a template refers to as `${var:NAME}`: in a `template` value of an `env` table and in every argument of a command's `run`, a service's `command` and a managed server's `command`. A value is text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` another named value, `${app:NAME}` the application, by `name`, `release`, `revision` or `deployment`, and `$$` a `$`, a table with `default`, or `{}` for a value every way of running must set. A named value is given to no process as a variable, and holds no secret. |
| `websocket_max_message_size` | string | `"1MB"` | The largest WebSocket message a client may send to the release, for example 16MB, which the edge enforces, closing the socket with 1009 for more. |

(config-project-tool-muru-build)=
## `[tool.muru.build]`

The `[tool.muru.build]` table: when and how the release's environment is built from the lock. `when` is read by `muructl run` and the daemon alike; the rest describes the deployment flavor, which development ignores.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `compile_bytecode` | boolean | `true` | Compile bytecode at build time. |
| `extras` | array of strings |  | Extras the deployment environment includes. |
| `groups` | array of strings |  | Dependency groups beyond the defaults; dev is never included. |
| `source_builds` | boolean | `false` | Allow sdists to be built on the node. |
| `when` | string | `auto`; `never` under `muructl run --public` | When an environment is built: `auto` builds a missing one and leaves an existing one alone, `always` builds on every start and on a lock change, `never` builds nothing. `muructl serve` never builds one. `auto`: Build a missing environment; leave an existing one alone at start, and under `muructl run` build when the lock changes. `always`: Build before every start too. `never`: Build nothing. |

(config-project-tool-muru-client-class)=
## `[[tool.muru.client_class]]`

A `[[client_class]]` rule. A request gets the class when every input the rule names matches, each input matching when any of its entries does; rules are tried in order and a request that matches none is class `default`.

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

(config-project-tool-muru-commands-name)=
## `[tool.muru.commands.NAME]`

A command an application declares, the `[tool.muru.commands.NAME]` or `[app.NAME.release.ID.commands.NAME]` table: a program to run, or a Python callable to call, with the release.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `before_fork` | boolean | `false` | A gate: the release's start runs the command once the host has preloaded and before it forks workers, and fails if it fails. |
| `before_promote` | boolean | `false` | A gate: a rollout's or blue/green promotion runs the command just before it moves all traffic to the release, and stops if it fails. |
| `call` | string |  | A callable as module:function, called with the inputs as keyword arguments, instead of `run`. |
| `description` | string |  | What the command does, for `muructl command list`. |
| `env` | table of strings or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-placevalue>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-templatevalue>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-inputvalue>` |  | Environment variables for this command alone, over the release's. A value is text, a secret reference, a place or a template, as in any `env` table, or `{ input = "NAME" }`, an input's value; a template takes `${input:NAME}` too. |
| `every_start` | boolean | `false` | Run a `before_fork` gate at every start of the release's host, not only until it has passed once. |
| `exclusive` | boolean | `false` | Run one at a time for the application: a run asked for while one is under way is refused. |
| `inputs` | table of tables, {ref}`[tool.muru.commands.NAME.inputs.NAME] <config-project-tool-muru-commands-name-inputs-name>` |  | The values the command takes, by name. |
| `run` | array of strings |  | The program and its arguments, run without a shell; `python` is the release's interpreter. Each argument is a template: `${input:NAME}` is an input's value, beside `${place:NAME}` and `${env:NAME}`; `$$` is a `$`. |
| `schedule` | table, {ref}`[tool.muru.commands.NAME.schedule] <config-project-tool-muru-commands-name-schedule>` |  | When the daemon runs the command by itself, with the application's current release: by a cron expression, when the daemon starts from nothing, or both. A command with a schedule needs a `timeout`. |
| `stop_timeout` | string | `"10s"` | How long a run that is stopped, at its `timeout`, by a signal or by what runs it shutting down, has after SIGTERM before it is killed. |
| `timeout` | string |  | How long it may run before it is stopped, for example 10m; no limit when absent. |

(config-project-tool-muru-commands-name-inputs-name)=
## `[tool.muru.commands.NAME.inputs.NAME]`

An input a command takes.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `default` | string |  | The value when none is given. |
| `description` | string |  | What the value is, for `muructl command list` and prompts. |
| `pattern` | string |  | A regular expression the whole value must match. |
| `required` | boolean | `false` | The command refuses to run without it. |
| `secret` | boolean | `false` | The value is never shown, logged or put in an event, and may only be used in `env`. |

(config-project-tool-muru-commands-name-schedule)=
## `[tool.muru.commands.NAME.schedule]`

When the daemon runs a command by itself.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `at_boot` | boolean | `false` | Run the command when the daemon starts from nothing: its first start, after a reboot or after a shutdown, but not when it takes over what a daemon left running. |
| `cron` | string |  | A cron expression, five fields or @daily and the like, as an overlay schedule's, read in `timezone`. |
| `inputs` | table of strings |  | Input values a scheduled run is given, by name; the others take their defaults. |
| `secret_inputs` | table of strings |  | Inputs taken from one of the daemon's secret stores, by name, each as STORE/KEY. |
| `timezone` | string | the system's | The IANA time zone `cron` is read in. |

(config-project-tool-muru-env-name)=
## `[tool.muru.env.NAME]`

A secret reference in an `[env]` table.

The same keys apply at `[tool.muru.commands.NAME.env.NAME]` and `[tool.muru.services.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `as` | string | `"env"` | How the value is delivered: `env` as the variable, or `file` as a file only the release's user can read, whose path is in `NAME_FILE`. |
| `secret` | string or table, {ref}`[tool.muru.env.NAME.secret] <config-project-tool-muru-env-name-secret>` | required | Which secret. In a project's settings, the name the project gives it, such as `db_password`: lowercase letters, digits and underscores. Each way of running the application binds the name to where the value comes from. In an operator's file, a name or a table with the `store` and the `key`. |

(config-project-tool-muru-env-name-secret)=
## `[tool.muru.env.NAME.secret]`

Which secret: a store declared in the daemon's file, and a key in it.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `key` | string | required | The key within the store. |
| `store` | string | required | The store's name. |

(config-project-tool-muru-env-name-placevalue)=
## `[tool.muru.env.NAME]`

A place in an `[env]` table: the variable is given the absolute path of the place's directory, or of a directory in it.

The same keys apply at `[tool.muru.commands.NAME.env.NAME]` and `[tool.muru.services.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `place` | string | required | The place, as `NAME` or `NAME:SUBDIR`: one the project declares or a binding defines, or `data`, `media`, `uploads`, `static` or `source`. |

(config-project-tool-muru-env-name-templatevalue)=
## `[tool.muru.env.NAME]`

A template in an `[env]` table: the variable is given the text with its references replaced, each time a process starts. A value written as a string is never a template.

The same keys apply at `[tool.muru.commands.NAME.env.NAME]` and `[tool.muru.services.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `template` | string | required | The text, in which `${place:NAME}` is a place's absolute path, `${env:NAME}` is the value of another variable the process starts with, `${var:NAME}` is a value `[tool.muru.vars]` declares, `${app:NAME}` is the application the process belongs to (`${app:name}`, `${app:release}`, `${app:revision}`, the commit the release came from, empty when none is known, and `${app:deployment}`) and `$$` is a `$`. Any other `$` is refused. A reference to the variable's own name is the value it has without this entry; one to a variable that is not set, or to a secret, is refused. A command's table takes `${input:NAME}` too, and a service's `${service:index}` and `${service:run_dir}`. |

(config-project-tool-muru-env-name-inputvalue)=
## `[tool.muru.env.NAME]`

An input in the `env` table of a command: the variable is given the value the run has for the input, which may be a secret one.

The same keys apply at `[tool.muru.commands.NAME.env.NAME]` and `[tool.muru.services.NAME.env.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `input` | string | required | The input's name, one the command declares. |

(config-project-tool-muru-error-override)=
## `[tool.muru.error_override]`

Replacing an application's own error responses with error pages, the `error_override` table.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `statuses` | array of integers |  | The statuses whose responses are replaced. |
| `when` | string | `"all"` | When a listed response is replaced: `all` (the default), `empty_body`, `not_json` or `html_only`. |

(config-project-tool-muru-error-pages-status)=
## `[tool.muru.error_pages.STATUS]`

A custom error page: one entry of an `error_pages` table, keyed by status (`404`) or status and reason (`"503:maintenance"`). Exactly one of `file`, `template` and `path` is given.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `content_type` | string | `"text/html; charset=utf-8"` | The content type of a template. |
| `file` | string |  | A file sent as the body, with the content type its name implies. A relative path is taken from the source directory for a release's own page (in `[tool.muru]`, `muru.toml` or the release's table), and from the file's directory for any other page in a file `muructl apply` reads, the daemon's own file included. |
| `path` | string |  | An application path the edge asks for the page, as an internal sub-request that sees `muru.original_status` and `muru.error_reason`. |
| `template` | string |  | A MiniJinja template the edge renders for each error, such as `<h1>{{ status }} {{ title }}</h1>`. Its values are `status`, `title`, `reason`, `description`, `request_id`, `retry_after`, `host`, `path`, `method`, `scheme`, `query`, `url`, `app` and `release`. It is checked when the configuration is applied. |

(config-project-tool-muru-groups-name)=
## `[tool.muru.groups.NAME]`

A worker group, the `[app.NAME.release.ID.groups.NAME]` or `[tool.muru.groups.NAME]` table: the paths it serves and its own sizes. Paths not claimed by a group go to the default group, which is the release's own settings. What a group's requests may do, their body size and deadlines, is set by a `[[tool.muru.requests]]` rule with the same `paths` and `match`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `concurrency` | integer | the release's | Requests an ASGI worker's event loop takes at once. |
| `loop` | string | the release's | The event loop a worker runs its ASGI and gRPC applications on. It does nothing in a worker that serves only WSGI. `asyncio`: Python's own. `uvloop`: uvloop's, which the project's environment must have installed, or the release fails. |
| `match` | table, {ref}`[tool.muru.groups.NAME.match] <config-project-tool-muru-groups-name-match>` |  | What the group asks of a request beside its path: the client classes, hosts and methods it takes, each list any of its entries; a group asking more comes before one asking less, and a group with lists and no `paths` takes every path. |
| `max_lifetime` | string | the release's | How long a worker of the group lives before it is replaced, for example 1h, with jitter. |
| `max_queued_requests` | integer | the release's | How many requests may wait for one of the group's workers at once, which the edge enforces: one more is answered 503. 0 for no limit but the application's and the edge's. |
| `max_requests` | integer | the release's | Requests a worker of the group serves before it is replaced, with jitter. |
| `max_surge` | integer | the release's | How many workers the group may run over its count while workers are swapped. |
| `max_unavailable` | integer | the release's | How many workers the group may run under its count while workers are swapped. |
| `memory` | table, {ref}`[tool.muru.memory] <config-project-tool-muru-memory>` |  | The group's own memory policy, each key the release's when absent. |
| `mounts` | array of strings |  | The named mounts the group's workers serve, beside the default mount, which every worker serves; every mount when absent. The group's paths must lie within them. |
| `optional` | boolean | `false` | Whether the release is ready without the group's workers: its requests wait until one listens. |
| `paths` | array of strings |  | Path patterns: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/reports` covers `/reports` and every path under it. Across all groups the path with more segments wins, and between two of a length the one with a literal segment where the other first has `*`. |
| `processes` | integer | the release's, or `scaling.min_workers` when higher | The group's worker processes. |
| `scaling` | table, {ref}`[tool.muru.scaling] <config-project-tool-muru-scaling>` |  | How the group is scaled; static when absent. |
| `switch_interval` | string | the release's | How long a thread computing in Python keeps the GIL once another waits for it, for example 2ms, as `sys.setswitchinterval` takes it. A value the application's own code sets holds over it, and it does nothing in a worker without a GIL. |
| `sync_threads` | integer | the release's | Threads for synchronous code called from an ASGI application. |
| `threads` | integer | the release's | Application threads per worker. |
| `timeouts` | table, {ref}`[tool.muru.timeouts] <config-project-tool-muru-timeouts>` |  | The group's own timeouts, each the release's when absent: those about a worker, `soft_timeout`, `hard_timeout`, `hard_drain_grace`, `start_timeout` and the stall timeouts, and `queue_timeout`, how long a request waits for one of the group's workers. No other key of the table is a group's. |

(config-project-tool-muru-groups-name-match)=
## `[tool.muru.groups.NAME.match]`

The requests a worker group takes for its paths: every list given must name the request's class, host or method.

The same keys apply at `[tool.muru.request_filter.match]` and `[tool.muru.requests.match]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of strings |  | Client classes. |
| `host` | array of strings |  | Hosts: a virtual host's name or a name it answers to, or under `muructl run` the name the request carries. |
| `method` | array of strings |  | Methods, compared in upper case. |

(config-project-tool-muru-instrumentation)=
## `[[tool.muru.instrumentation]]`

One instrumentation module of a release: a tool such as an import timer or an APM agent, imported before the application and set up apart from it, with settings that only it is given.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `module` | string | required | The module, as a dotted Python module name. |
| `settings` | table |  | The settings its `configure` function is given, as a table of any values. |

(config-project-tool-muru-logging)=
## `[tool.muru.logging]`

The `[logging]` table: how Python logging is set up in the workers.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `python` | table, {ref}`[tool.muru.logging.python] <config-project-tool-muru-logging-python>` |  | Python logging defaults. |

(config-project-tool-muru-logging-python)=
## `[tool.muru.logging.python]`

The `[logging.python]` table: what loggers without handlers of their own do, set before the application is imported.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `capture_warnings` | boolean | `false` | Whether warnings.warn goes through the py.warnings logger. |
| `format` | string | `standard`; `json` under `muructl serve --log-format json` | The format of the platform handler: standard, json, or a logging format string. |
| `level` | string | `"WARNING"` | The root logger's level. `DEBUG`: Everything. `INFO`: Informational messages and above. `WARNING`: Python's default: warnings and above. `ERROR`: Errors and above. `CRITICAL`: Only critical messages. |
| `loggers` | table of strings |  | Levels for named loggers. |
| `warnings` | array of strings |  | Warnings filters in the syntax of Python's -W option, `action:message:category:module:lineno`, applied in order with `warnings.filterwarnings` before the application is imported, so a later one takes precedence. |

(config-project-tool-muru-maintenance)=
## `[tool.muru.maintenance]`

What maintenance mode lets through, the `maintenance` table of a release.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `bypass_cookie` | string |  | A `name=value` cookie that lets a client through. |
| `exempt_addresses` | array of strings |  | Client addresses, or ranges in CIDR form, served as usual, or the words loopback, private and unix: unix is the clients that are the peers of Unix socket listeners, which no address covers. |
| `exempt_paths` | array of strings |  | Path prefixes served as usual while the application is in maintenance. |
| `retry_after` | string | `"60s"` | The `Retry-After` the maintenance page carries, for example 5m. |

(config-project-tool-muru-memory)=
## `[tool.muru.memory]`

The `[memory]` table of a release or a `[tool.muru]` table: the limits a worker's memory is held to. A managed HTTP release (`kind = 'http'`) takes `soft_limit`, `soft_for` and `hard_limit` alone, which hold each instance's process group to them.

The same keys apply at `[tool.muru.groups.NAME.memory]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `check_interval` | string | `"5s"` | How often memory is measured. |
| `hard_limit` | string | off; under `muructl serve` with a memory limit, a share of it | Over this the worker leaves routing at once and is replaced, for example 1200MB. |
| `measure` | string | `"uss"` | What is measured: uss (the default), pss or rss. `uss`: Unique set size: pages no other process shares, the default, since preloaded pages are shared copy-on-write. `pss`: Proportional set size: shared pages counted in proportion. `rss`: Resident set size: every resident page. |
| `reclaim_first` | boolean | `true` | Whether to collect garbage and trim the heap before recycling over the soft limit. |
| `soft_for` | string | `"2m"` | How long the worker may stay over the soft limit. |
| `soft_limit` | string |  | Over this for soft_for, the worker reclaims and then recycles, for example 800MB; off when absent. |

(config-project-tool-muru-mounts-name)=
## `[tool.muru.mounts.NAME]`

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
| `threads` | integer or table, {ref}`[tool.muru.mounts.NAME.threads] <config-project-tool-muru-mounts-name-threads>` |  | Threads of the mount's own, for a WSGI or gRPC mount; it shares the worker's pool when absent. |
| `tracing_middleware` | boolean | `false` | Wrap the mount's application in wrapture's request middleware when tracing is on, so each request records as one tree. For an application no framework instrumentation records requests for. |

(config-project-tool-muru-mounts-name-threads)=
## `[tool.muru.mounts.NAME.threads]`

The table form of a mount's threads.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `max` | integer | required | The most requests the mount runs at once, on its reserved threads and borrowed ones together. |
| `reserved` | integer | required | Threads only the mount uses. |

(config-project-tool-muru-pack)=
## `[tool.muru.pack]`

The `[tool.muru.pack]` table of a pyproject.toml, or `[pack]` in a muru.toml: what a project adds to and takes from the files `muructl source pack` puts in the archive of its source.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `exclude` | array of strings |  | Files to leave out, as globs against paths relative to the project, such as `tests/**` or `*.md`; a pattern that matches a directory leaves out everything in it. Applied after `include`. |
| `include` | array of strings |  | Files to pack although `.gitignore` leaves them out, as globs against paths relative to the project, such as `staticfiles/**`; a pattern that matches a directory takes everything in it. What is never packed stays out: `.git`, virtual environments, bytecode caches and `muru.local.toml`. |

(config-project-tool-muru-places-name)=
## `[tool.muru.places.NAME]`

The table form of a place's declaration.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `create` | string | `"no"` | Whether the directory is made when it is missing. `no`: Nothing is made, and a missing directory stops the start. `dir`: The directory alone is made; its parent must exist. `parents`: The directory and every missing directory above it are made. |
| `default` | string |  | The default: a place reference such as `media:reports`, or a relative path in the source. With none, the place must be bound. |
| `mode` | integer | what the umask leaves | The permissions of each directory that is made, as an octal number such as 0o750. |

(config-project-tool-muru-request-filter)=
## `[[tool.muru.request_filter]]`

A `[[request_filter]]` table: a name for some requests, which the access log's lists, the lists of `muructl requests --follow` and other filters choose them by. A request matches when every key given holds, and a key with several entries holds when any of them does, except `all_of` and `none_of`. A filter only says which requests are seen, and changes nothing for them.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `all_of` | string or array of strings |  | Request filters that all have to match. |
| `any_of` | string or array of strings |  | Request filters, at least one of which has to match: names, `http-errors:STATUS`, `slow:DURATION` and `path:PATTERN`. |
| `app` | string or array of strings |  | The application the request is for, or a list of them. A key of a filter for the whole node alone. |
| `exact` | boolean | `false` | Whether each of `paths` covers that path alone, and not the paths under it. |
| `group` | string or array of strings |  | The worker group that served the request, or a list of them. |
| `match` | table, {ref}`[tool.muru.groups.NAME.match] <config-project-tool-muru-groups-name-match>` |  | The client classes, hosts and methods of the requests, each list any of its entries. |
| `name` | string | required | The filter's name: lowercase letters, digits and hyphens, up to 63 characters. `errors`, `http-errors`, `websocket-errors` and `slow` are Muru's own filters, and `all`, `none` and `path` are entries of a list, so no filter may have one of these names. |
| `none_of` | string or array of strings |  | Request filters none of which may match. |
| `paths` | array of strings |  | Path patterns, one of which covers the request's path: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/healthz` covers `/healthz` and every path under it. A filter for every application compares the path the client sent; one that names an application, or that an application or a project defines, the path the application sees. |
| `reason` | string or array of strings |  | Muru's reason for a response it made itself, such as `queue_timeout`, or a list of them. |
| `slower_than` | string |  | The least total time, for example 500ms. The record of a WebSocket closing never matches, since its time is how long the socket was open. |
| `status` | integer or string or array of integers or strings |  | The response's status: a number such as 404, a range such as `500-503`, a class such as `4xx`, or a list of these. |
| `virtual_host` | string or array of strings |  | The virtual host that took the request, by its name in the configuration, or a list of them. A key of a filter for the whole node alone. |
| `websocket_close` | string or array of strings |  | How a WebSocket closed, on the record of it closing: `normal`, `going_away`, `idle_timeout`, `drained`, `abnormal`, `too_large`, `protocol_error`, `server_error` or `other`, or a list of them. |

(config-project-tool-muru-requests)=
## `[[tool.muru.requests]]`

A rule for some of a release's requests, one of the `[[tool.muru.requests]]` or `[[app.NAME.release.ID.requests]]` entries: which requests it is for, selected as a worker group selects its own, and what those requests may do. A request takes each key from the rule that ranks first among those that match it and set the key, then from the release's own table. A rule asking with more `match` lists ranks before one asking with fewer; among rules asking as much, the path with more segments does, and between two of a length the one with a literal segment where the other first has `*`. A rule without `paths` ranks as `/`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `chunked_body` | string | `"reject"` | What becomes of a request body sent without a length, a chunked one: `reject` answers 411, and `stream` passes it to the application as it arrives, with no `CONTENT_LENGTH`, to be read to its end. Not with `upload`, which receives such a body itself. |
| `compression` | table, {ref}`[tool.muru.requests.compression] <config-project-tool-muru-requests-compression>` |  | How the responses are compressed, each key over the same key of the level beneath. It applies to the release's own static files as well. |
| `exact` | boolean | `false` | Whether each of `paths` covers that path alone, and not the paths under it. |
| `hash` | array of strings | `["sha256"]` | The digests computed while a file arrives: `sha256`, `sha384`, `sha512` or `sha1`. Needs `upload`. |
| `match` | table, {ref}`[tool.muru.groups.NAME.match] <config-project-tool-muru-groups-name-match>` |  | What the rule asks of a request beside its path: the client classes, hosts and methods it takes, each list any of its entries. |
| `max_body_size` | string | the release's | The largest body of a request the rule covers, for example 100MB. |
| `max_file_size` | string |  | The largest file of an upload, for example 10MB, where that is less than the body may be; a file is bounded by `max_body_size` when absent. Needs `upload`. |
| `max_files` | integer | `100` | The most files of one request. Needs `upload`. |
| `paths` | array of strings |  | Path patterns, matched against the path the release sees: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/reports` covers `/reports` and every path under it and `/sites/*/deploys` covers `/sites/a/deploys`. Every path when absent, and then `match` is needed. |
| `precheck` | boolean | `false` | Ask the application with the request's headers alone before the body is read. Needs `upload`. |
| `request_encoding` | string | `"reject"` | What becomes of a request body with a `Content-Encoding`: `reject` answers 415; `decode` has the edge decode gzip, zstd or br, with `max_body_size` bounding the decoded body, which the application reads to its end with no `CONTENT_LENGTH`, or which an `upload` stores; `pass` gives the application the body and the header as the client sent them. |
| `response_headers` | table, {ref}`[tool.muru.requests.response_headers] <config-project-tool-muru-requests-response-headers>` |  | Headers removed from, set on and added to the responses. It applies to the release's own static files as well. |
| `timeouts` | table, {ref}`[tool.muru.requests.timeouts] <config-project-tool-muru-requests-timeouts>` |  | The timeouts of a request the rule covers. |
| `upload` | string |  | Have the edge receive the upload before the application is asked: `multipart` for a form's files, or `raw` for a body that is one file. |
| `websocket_max_message_size` | string | the release's | The largest WebSocket message a client may send on a socket the rule covers, for example 16MB. |

(config-project-tool-muru-requests-compression)=
## `[tool.muru.requests.compression]`

The `[compression]` table: how the edge compresses responses. Every key is optional. A virtual host and a route take the same table, where a key left out is the level beneath's.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Whether responses are compressed at all. |
| `encodings` | array of strings | `["br", "zstd", "gzip"]` | The encodings offered in preference order: br, zstd and gzip. An empty list is refused; `enabled = false` turns compression off. |
| `level` | string | `"default"` | How hard to compress: fast, default or best. |
| `min_size` | string | `"1KB"` | The smallest body worth compressing, for example 1KB; at least 1 byte. |
| `types` | array of strings | `["text/*", "application/json", "application/javascript", "application/xml", "image/svg+xml"]` | The content types compressed: exact types or a family as text/*. An empty list is refused. |

(config-project-tool-muru-requests-response-headers)=
## `[tool.muru.requests.response_headers]`

What a virtual host or a route does to the headers of a response: the `response_headers` table. The names are removed first, then the headers set, then those added.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `add` | table of strings or arrays of strings |  | Headers added to the response beside any it has, by name: a value, or a list of values for a header sent more than once. |
| `remove` | array of strings |  | Headers removed from the response, by name. |
| `set` | table of strings |  | Headers set on the response, by name, each replacing any the response has. |

(config-project-tool-muru-requests-timeouts)=
## `[tool.muru.requests.timeouts]`

The timeouts of one request that an application asks for, in the `timeouts` table of a requests rule. Each is lowered to the operator's cap.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | the release's, else 60s | Time a client may pause while sending a body. |
| `queue_timeout` | string | the release's, else 5s | Time a request may wait for a worker. |
| `request_deadline` | string | the release's, else 60s | Time a request may take to produce its response head. |
| `response_idle_timeout` | string | the release's, else 60s | Time a worker may pause mid-response, and a client may take nothing of one. |

(config-project-tool-muru-rewrite)=
## `[[tool.muru.rewrite]]`

A rewrite rule, one of the `[[tool.muru.rewrite]]` entries of a project, of a declared release's `rewrite`, or of a route's `rewrite`: a request whose whole path matches `from` is served as `to`, with its method and body kept, or with `redirect` is answered with a redirect there. A list's rules are tried in the order written and the first that matches is used; the path it gives is not tried against the list again.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `from` | string | required | The path the rule is for, whole: `{name}` stands for exactly one segment and a last `{name...}` for the rest of the path, so `/p/{id}` matches `/p/7` and not `/p/7/edit`. A project's rule matches the path the release sees, a route's the path the client sent. |
| `method` | string | `"keep"` | For a redirect: `keep` (the default) has the client repeat its method and body, with 307 or 308; `get` has it ask again with a GET, with 302 or 301. `keep`: The method and the body are sent again to the new place. `get`: The client asks the new place with a GET. |
| `query` | string | `"keep"` | What becomes of the client's query string: `keep` (the default), `drop`, or `merge`, which adds it to the one `to` carries. `keep`: The client's query string goes with the request. `drop`: It is left off, and the one `to` carries, if any, is used. `merge`: It follows the one `to` carries. |
| `redirect` | string |  | Answer a redirect to `to` in place of serving it: `temporary` or `permanent`. `temporary`: Asked again each time: 307, or 302 where the method becomes GET. `permanent`: Remembered by the client: 308, or 301 where the method becomes GET. |
| `to` | string | required | Where the request goes: a path with the captures of `from` in it, or for a redirect an `http://` or `https://` URL as well. A project's path is within the application. |

(config-project-tool-muru-run)=
## `[tool.muru.run]`

The `[tool.muru.run]` table of a pyproject.toml, or `[run]` in a muru.toml and in muru.local.toml: how `muructl run` serves this project, with a key for each flag of the command that describes the serving rather than the application. The daemon ignores it. Lists add across the layers, as a list flag adds to a key.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `access_log` | string or array of strings | `"all"` | Which requests the access log writes: those that match one of these request filters, such as `errors`, `slow` or `path:/api`, or `all` (the default) or `none`. |
| `access_log_exclude` | array of strings |  | The requests left out of the access log, by request filter. |
| `access_log_file` | string |  | A file the access log's JSON lines go to in place of the terminal, relative to the project. |
| `access_log_query` | string | `"keep"` | What the access log keeps of each request's query string: `keep` (the default), `mask` (secret parameters' values as `***`) or `drop` (the path alone). |
| `clean_env` | boolean | `false` | Start the application's host, workers, commands and services from a clean environment: `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `LC_*`, `TZ` and `TMPDIR`, what `pass_env` names, the project's `env` and what Muru sets, in place of everything `muructl run` was started with. |
| `compression` | boolean | `true` | Whether responses are compressed; `false` is `--no-compression`. Not used by a detour, whose responses the daemon's edge compresses. |
| `dashboard` | string | `127.0.0.1:8081`; off under `--public` | The dashboard's address, or `off`. |
| `data_dir` | string | runs/NAME-HASH/data in the user state directory, never in the project | The application's data directory, shared by every run of the project, a relative one taken from the project; its media and uploads parts are made in it. |
| `env_file` | string |  | A `.env` file whose variables the run starts with, relative to the project. Its values override `[tool.muru.env]`. None is read unless this names one. |
| `hosts` | array of strings |  | Names the development certificate covers besides localhost. Not used by a detour, which takes the daemon's host names. |
| `https` | boolean | `false` | Serve HTTPS beside HTTP. Not used by a detour. |
| `https_only` | boolean | `false` | Serve HTTPS alone, HTTP redirecting to it. Not used by a detour. |
| `https_port` | integer or string | `8443`, or `auto` when `port` is | The HTTPS port, or `auto`. Not used by a detour. |
| `import_report` | boolean |  | Whether `muructl run` records the import report of each load, in place of the project's `import_report`. The daemon and `muructl serve` take the project's. |
| `pass_env` | array of strings |  | Variables of the environment `muructl run` was started with that a clean environment lets through. Each is a name, or a name with a `*` suffix such as `AWS_*`. Applied only with `clean_env`. |
| `places` | table of strings or tables, {ref}`[tool.muru.run.places.NAME] <config-project-tool-muru-run-places-name>` |  | Where the project's named places are for every checkout's run, by name: a relative path in the project or a place reference, never an absolute path, or a table with `path`, `create` and `mode`. A key of the project's own run table; in muru.local.toml the table is `[places]`. |
| `port` | integer or string | `8080` | The HTTP port, or `auto`. Not used by a detour. |
| `reload` | boolean | `true` | Reload on changes. |
| `reload_dirs` | array of strings |  | Directories watched, relative to the project; the project when empty. |
| `reload_exclude` | array of strings |  | Patterns that never trigger a reload. |
| `reload_include` | array of strings |  | Patterns watched besides `**/*.py`. |
| `request_cpu` | boolean | `true` | Whether the CPU time of each request on an application thread is measured; `false` is `--no-request-cpu`. Not used by a detour, whose requests the daemon's edge asks for. |
| `services` | boolean | `true` | Start the project's services that start automatically beside the application. |
| `timestamps` | boolean | `false` | Whether every line on the terminal carries the full UTC time. |
| `tls_cert` | string |  | A certificate chain to serve, relative to the project, with `tls_key`; or `"certs:NAME"`, an entry of the certificate store in the user state directory, alone. Not used by a detour. |
| `tls_key` | string |  | Its private key, relative to the project. Not used by a detour. |
| `toolbar` | boolean | `false` | Whether the edge inserts the development toolbar into the run's HTML pages. |
| `tracing` | boolean or table, {ref}`[tool.muru.tracing] <config-project-tool-muru-tracing>` |  | Tracing with wrapture for `muructl run`, as a boolean or a table with `config`, in place of the project's `tracing`. The daemon and `muructl serve` take the project's. |
| `tunnel` | table, {ref}`[tool.muru.run.tunnel] <config-project-tool-muru-run-tunnel>` |  | The quick tunnel `muructl run --tunnel` starts: who may use its public address and how its agent is run. The table configures the tunnel and never starts one, which only the flag does. |
| `vars` | table of strings |  | The values of the project's named values for every checkout's run, by name, each in place of the one `[tool.muru.vars]` declares: text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` another named value, `${app:NAME}` the application, by `name`, `release`, `revision` or `deployment`, and `$$` a `$`. A key of the project's own run table; in muru.local.toml the table is `[vars]`. |

(config-project-tool-muru-run-places-name)=
## `[tool.muru.run.places.NAME]`

The table form of a place's binding.

The same keys apply at `[tool.muru.serve.places.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `create` | string |  | Whether the directory is made when it is missing, in place of what the declaration says. `no`: Nothing is made, and a missing directory stops the start. `dir`: The directory alone is made; its parent must exist. `parents`: The directory and every missing directory above it are made. |
| `mode` | integer |  | The permissions of each directory that is made, as an octal number such as 0o750, in place of what the declaration says. |
| `path` | string | required | The directory: an absolute path, a relative path, or a place reference such as `media:reports`. |

(config-project-tool-muru-run-tunnel)=
## `[tool.muru.run.tunnel]`

The `[tool.muru.run.tunnel]` table of a pyproject.toml, or `[run.tunnel]` in a muru.toml and in muru.local.toml: the quick tunnel of `muructl run --tunnel`. It does nothing without the flag.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `access` | string | `"link"` | Who may use the tunnel's address: `link`, those who entered by an entry link, or `open`, anyone. `link`: Whoever entered by an entry link, and anyone for `open_paths`. `open`: Anyone who has the address. |
| `args` | array of strings |  | Further arguments for the agent, passed after Muru's own, such as `["--protocol", "http2"]`. Each is a flag or the value of the flag before it. A flag Muru sets itself or keeps unset is refused: where the tunnel sends requests, its configuration file, its identity, its metrics address, its grace period and its updates are Muru's. |
| `command` | string | `"cloudflared"` | The agent's program: a name found on `PATH`, or a path, a relative one taken from the project. |
| `open_paths` | array of strings |  | Path prefixes anyone may request through the tunnel without an entry link, such as a webhook's. Each covers its own path and those under it: `/webhooks` covers `/webhooks` and `/webhooks/stripe`, not `/webhooksx`. |
| `provider` | string | `"cloudflared"` | The agent that makes the tunnel. |

(config-project-tool-muru-scaling)=
## `[tool.muru.scaling]`

The `scaling` table of a release, a worker group or a `[tool.muru]` table: the mode, the bounds, and the windows and budgets that keep the autoscaler from churning. The release's own table is the default group's.

The same keys apply at `[tool.muru.groups.NAME.scaling]`.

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

(config-project-tool-muru-serve)=
## `[tool.muru.serve]`

The `[tool.muru.serve]` table (`[serve]` in muru.toml, and in the file `muructl serve --config` names, which is laid over it): how `muructl serve` runs the application in a container. A key is a flag of the command in snake case, taking the flag's value; a list key takes the values the flag would be repeated with.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `access_log` | string or array of strings | `"all"` | Which requests the access log writes: those that match one of these request filters, such as `errors`, `slow` or `path:/api`, or `all` (the default) or `none`. |
| `access_log_exclude` | array of strings |  | The requests left out of the access log, by request filter. |
| `access_log_query` | string | `"keep"` | What the access log keeps of each request's query string: `keep`, `mask` or `drop`. |
| `admin_listen` | string | `"0.0.0.0:9090"` | Where the probes and metrics are served, IP:PORT or `off`. |
| `admin_status` | boolean | `false` | Whether `/status` is served on the admin port. |
| `clean_env` | boolean | `false` | Start the application's host, workers, commands and services from a clean environment: `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `LC_*`, `TZ` and `TMPDIR`, what `pass_env` names, the project's `env` and what Muru sets, in place of everything the container has. |
| `compression` | boolean | `true` | Whether responses are compressed. |
| `concurrency` | integer | `1000` | Requests an ASGI worker's event loop takes at once. |
| `data_dir` | string | none | The application's data directory, normally a mounted volume, which must exist and be writable; its media and uploads parts are made in it. With none, the application is given no data directory. |
| `entrypoint` | string |  | The application as module:callable. |
| `factory` | boolean | `false` | Whether the entrypoint is a factory. |
| `hooks` | string |  | The module providing the lifecycle hooks. |
| `interface` | string | `"auto"` | The interface the entrypoint speaks. |
| `listen` | string | `"0.0.0.0:8080"` | Where the application is served: IP:PORT, or `unix:/PATH`, a Unix socket at an absolute path, for a proxy in the same pod that mounts the socket's directory too. |
| `listen_group` | string | the group of the socket's directory | The group of the Unix socket `listen` names, as a name or a number. |
| `listen_mode` | string | `"0660"` | The mode of the Unix socket `listen` names, in octal. |
| `log_format` | string | `"text"` | The lines on standard output: `text` (the default), or `json` for a log collector. |
| `loop` | string | `"asyncio"` | The event loop a worker runs its ASGI and gRPC applications on. It does nothing in a worker that serves only WSGI. `asyncio`: Python's own. `uvloop`: uvloop's, which the project's environment must have installed, or the release fails. |
| `max_connections` | integer | `65536` | Connections open at once. |
| `max_connections_per_client` | integer | `256` | Connections one client may have open. |
| `max_lifetime` | string |  | How long a worker lives before it is replaced. |
| `max_queued_requests` | integer | `500` | Requests that may wait for a worker at once; one more is answered 503. 0 for no limit. |
| `max_requests` | integer |  | Requests a worker serves before it is replaced. |
| `max_requests_per_connection` | integer | `0` | Requests one connection may carry. |
| `max_surge` | integer | `1` | How many workers a group may run over its count while workers are swapped. |
| `max_unavailable` | integer | `0` | How many workers a group may run under its count while workers are swapped. |
| `media_dir` | string | `"media"` | The media part, the one part ever served, a relative one taken from the data directory. |
| `memory` | array of strings |  | The memory policy as KEY=VALUE. |
| `min_ready` | integer | `1` | The workers ready in every worker group for `/readyz` to pass. |
| `pass_env` | array of strings |  | Variables of the container's environment that a clean environment lets through. Each is a name, or a name with a `*` suffix such as `AWS_*`. Applied only with `clean_env`. |
| `places` | table of strings or tables, {ref}`[tool.muru.run.places.NAME] <config-project-tool-muru-run-places-name>` |  | Where the project's named places are in the container, by name: an absolute path, a path relative to the project or a place reference, or a table with `path`, `create` and `mode`. |
| `preload` | string | `"auto"` | Whether the application is imported before the workers are forked: `auto`, `true` or `false`. |
| `processes` | integer | `1` | Worker processes in the default group. |
| `request_cpu` | boolean | `true` | Whether the CPU time of each request on an application thread is measured. |
| `services` | array of strings | `all`: those that start automatically | Which of the project's services run in the container: `all`, `none`, or their names. |
| `shutdown_budget` | string | `"8s"` | How long the whole stop may take, the delay included. |
| `shutdown_delay` | string | `"0s"` | How long the listener keeps accepting after SIGTERM, readiness failing, with every connection closing after its response. |
| `spool_quota` | string | `"1GB"` | The most request bodies spooled to disk at once. |
| `static` | array of tables, {ref}`[[tool.muru.static]] <config-project-tool-muru-static>` |  | Directories of files the edge serves under `muructl serve`, as entries with the keys of `[[tool.muru.static]]`, each in place of the project's entry with the same path prefix, or added to them. A key of the project's own serve table; in the file `muructl serve --config` names the entries are `[[static]]`. |
| `static_dir` | string | `"staticfiles"` | The directory of built static files, given as `MURU_STATIC_DIR` and named `static:` in static entries, a relative one taken from the project. |
| `switch_interval` | string | Python's own, 5ms | How long a thread computing in Python keeps the GIL once another waits for it, for example 2ms, as `sys.setswitchinterval` takes it. A value the application's own code sets holds over it, and it does nothing in a worker without a GIL. |
| `sync_threads` | integer | `8` | Threads for synchronous code called from an ASGI application. |
| `threads` | integer | `4` | Threads per WSGI worker. |
| `timeout` | array of strings |  | The workers' and the connections' timeouts as NAME=DURATION, as `--timeout` takes them. The four timeouts of a request (`queue`, `deadline`, `body_idle` and `response_idle`) are not set here: the application asks for them in its own table, and the operator caps them in `[serve.limits]`. |
| `timestamps` | boolean | `false` | Whether every line carries the full UTC time. |
| `trusted_proxy` | array of strings | loopback peers, for their forwarding headers alone | The proxies whose forwarding headers are applied: addresses, CIDR ranges, or loopback, private and unix. A proxy named here also gets a proxy's share of connections and keep-alive timeout. |
| `tunnel` | table, {ref}`[tool.muru.serve.tunnel] <config-project-tool-muru-serve-tunnel>` |  | A named Cloudflare Tunnel whose agent runs beside the application. A table of the serve file alone. |
| `uploads_dir` | string | `"uploads"` | The uploads part, never served, a relative one taken from the data directory. |
| `vars` | table of strings |  | The values of the project's named values in the container, by name, each in place of the one `[tool.muru.vars]` declares: text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` another named value, `${app:NAME}` the application, by `name`, `release`, `revision` or `deployment`, and `$$` a `$`. |

(config-project-tool-muru-serve-tunnel)=
## `[tool.muru.serve.tunnel]`

The `[serve.tunnel]` table of the serve file and muru.serve.toml: a named Cloudflare Tunnel whose agent `muructl serve` runs beside the application, each replica its own on the same token.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `args` | array of strings |  | Further arguments for the agent, passed after Muru's own, such as `["--protocol", "http2"]`. Each is a flag or the value of the flag before it, and a flag Muru sets itself or keeps unset is refused. |
| `command` | string | `"cloudflared"` | The agent's program: a name found on `PATH`, or a path, a relative one taken from the working directory. |
| `provider` | string | `"cloudflared"` | The agent that makes the tunnel. |
| `required` | boolean | `true` | Whether the container needs the tunnel: `/readyz` then waits for it, and an agent that keeps exiting ends the process so the container is replaced. With `false` the tunnel runs beside the listen address without holding readiness. |
| `token` | table, {ref}`[tool.muru.serve.tunnel.token] <config-project-tool-muru-serve-tunnel-token>` | required | The tunnel's token: `{ env = "NAME" }`, the variable the platform gives it in, or `{ file = "PATH" }`, the file it is mounted as. The agent is given it in its environment, never on its command line. |

(config-project-tool-muru-serve-tunnel-token)=
## `[tool.muru.serve.tunnel.token]`

Where a secret's value comes from under `muructl run` and `muructl serve`, an entry of `[secrets]` in muru.local.toml, muru.serve.toml or the serve file: another variable's value, or a file's contents.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `env` | string |  | The environment variable whose value is the secret's. |
| `file` | string |  | The file whose contents are the secret's. A relative path is taken from the directory of the file that names it. |

(config-project-tool-muru-services-name)=
## `[tool.muru.services.NAME]`

A service, one of the `[service.NAME]` tables: a named command the daemon keeps running, which takes no requests from the edge.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `autostart` | boolean | `true` | Whether the service starts with the daemon. With `false` it is defined and listed, and runs only between `muructl service start` and a stop. |
| `command` | array of strings |  | The program and its arguments, run without a shell. A bare name is found on `PATH`, and a relative path with a directory in it is taken from `cwd`. Each argument is a template: `${service:index}` is the instance's index and `${service:run_dir}` its own directory under the runtime directory, beside `${place:NAME}` and `${env:NAME}`; `$$` is a `$`. |
| `cwd` | string | a directory of the service's own under the state directory | The directory the command runs in. A relative path is taken from the file's directory. |
| `description` | string |  | One line shown by `muructl service list` and `status`. |
| `env` | table of strings or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-placevalue>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-templatevalue>` or tables, {ref}`[tool.muru.env.NAME] <config-project-tool-muru-env-name-inputvalue>` |  | Environment variables: a value, a secret reference resolved each time an instance starts, a place or a template, which takes `${service:index}` and `${service:run_dir}` as `command` does. |
| `group` | string | the user's primary group | The group the instances run as. |
| `instances` | integer | `1` | How many copies of the command run. |
| `liveness` | table, {ref}`[tool.muru.services.NAME.liveness] <config-project-tool-muru-services-name-liveness>` |  | A check that an instance still answers, made for as long as it runs; one that fails it is stopped and started again. |
| `memory` | table, {ref}`[tool.muru.services.NAME.memory] <config-project-tool-muru-services-name-memory>` |  | What an instance's process group may hold in memory; one over a limit is stopped and started again. |
| `on_idle` | string | `"run"` | For a project's service, whether it runs on while the application's host is stopped for idleness (`run`) or stops with it and starts when a request wakes it (`stop`). `run`: It runs on. `stop`: It stops with the host and starts when a request wakes it. |
| `readiness` | table, {ref}`[tool.muru.services.NAME.readiness] <config-project-tool-muru-services-name-readiness>` |  | How an instance is known to be up. |
| `reload_signal` | string |  | The signal `muructl service signal NAME reload` sends. |
| `required` | boolean | `false` | For a project's service under `muructl serve`: the container is not ready while the service is not running, and muructl exits when it has failed. |
| `restart` | table, {ref}`[tool.muru.services.NAME.restart] <config-project-tool-muru-services-name-restart>` |  | What happens when an instance exits. |
| `stop_group` | boolean | `false` | Send the stop signal to the instance's whole process group, not its leader alone. The kill after `stop_timeout` always goes to the group. |
| `stop_signal` | string | `"TERM"` | The signal that asks an instance to stop: TERM, INT, QUIT, HUP, USR1, USR2 or WINCH. |
| `stop_timeout` | string | `"10s"` | How long an instance asked to stop has before it is killed. |
| `switch` | string | `"stop-first"` | For a project's service, what happens when another release takes over: `stop-first` stops the old release's instances before the new release's are started, and `start-first` starts the new and stops the old once the new are ready. `stop-first`: The old release's instances stop before the new release's start. `start-first`: The new release's instances are ready before the old ones stop. |
| `umask` | string | the daemon's | The umask of the instances, in octal. |
| `user` | string | the service user | The user the instances run as, when the daemon runs as root. |

(config-project-tool-muru-services-name-liveness)=
## `[tool.muru.services.NAME.liveness]`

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

(config-project-tool-muru-services-name-memory)=
## `[tool.muru.services.NAME.memory]`

The `memory` table of a service: the limits an instance's memory is held to, as a worker's are, measured as the proportional set size of its process group. Over one, the instance is stopped as a stop stops it and the restart policy judges the exit as a failure.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `hard_limit` | string |  | Over this the instance is stopped at once and started again, for example 1200MB; off when absent. |
| `soft_for` | string | `"2m"` | How long an instance may stay over the soft limit. |
| `soft_limit` | string |  | Over this for soft_for, the instance is stopped and started again, for example 800MB; off when absent. |

(config-project-tool-muru-services-name-readiness)=
## `[tool.muru.services.NAME.readiness]`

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

(config-project-tool-muru-services-name-restart)=
## `[tool.muru.services.NAME.restart]`

The `restart` table of a managed HTTP release: what happens when an instance exits.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `delay` | string | `"1s"` | The wait before the next start after a run that lasted, and after the first quick exit. |
| `give_up_after` | integer |  | Quick exits in a row after which the instance is left failed until it is restarted by hand. Without it the instance is started again every `max_delay`, without end. |
| `max_delay` | string | `"1m"` | The longest wait: the wait doubles with each quick exit in a row up to this. |
| `policy` | string | `"always"` | When an instance that exited is started again: `always`, after any exit; `on-failure`, after a failure, with a clean exit left alone; or `never`. `always`: After any exit. `on-failure`: After a failure; a clean exit is left alone. `never`: Never. |
| `stable_after` | string | `"1m"` | A run this long was not a quick exit, and clears the count of them. |
| `success_exit_codes` | array of integers | `[0]` | The exit statuses that count as a clean exit. Any other status, and death by a signal, is a failure. |

(config-project-tool-muru-static)=
## `[[tool.muru.static]]`

A directory of an application's own files, an entry of the `[[tool.muru.static]]` or `[[app.NAME.release.ID.static]]` array: a path prefix the edge serves from a directory under the release's source, with the application taking what no file answers. Served by `muructl run` and the daemon alike, from the release the request was routed to.

The same keys apply at `[[tool.muru.serve.static]]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cache` | table, {ref}`[tool.muru.static.cache] <config-project-tool-muru-static-cache>` |  | The cache headers files are sent with. |
| `case` | string | `"strict"` | `strict` (the default), which matches names as they are on disk, or `insensitive`. |
| `dir` | string | required | The directory: `source:` for the release's source directory, `static:` for the release's built static files or `media:` for the application's media part, each with an optional directory inside it after the colon; or a path, absolute, or relative to the source directory as `source:` is. |
| `fallback` | string |  | The file served for paths with no file of their own, for a single-page application under the prefix. |
| `index` | array of strings | `["index.html"]` | The files tried, in order, when a directory is requested. |
| `path` | string | required | The path prefix, such as `/static/`; the longest wins, on segment boundaries, and `/` is not allowed, since every path would then be looked up as a file first. |
| `redirect_slash` | boolean | `true` | Whether a directory asked for without a trailing slash is redirected to the slash form. |

(config-project-tool-muru-static-cache)=
## `[tool.muru.static.cache]`

A static route's cache headers.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `except` | array of strings |  | Files that get no-cache instead, by pattern on their path within the route. |
| `immutable` | boolean | `false` | Whether files are marked immutable. |
| `max_age` | string |  | How long clients may keep a file, for example 1y or 1h. |

(config-project-tool-muru-timeouts)=
## `[tool.muru.timeouts]`

The `[timeouts]` table of a release or a `[tool.muru]` table: the timeouts the host enforces on its workers, and the four the edge enforces on a request the release serves, which are otherwise the virtual host's or the daemon's `[limits]`.

The same keys apply at `[tool.muru.groups.NAME.timeouts]`.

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

(config-project-tool-muru-tracing)=
## `[tool.muru.tracing]`

Tracing turned on with its settings, in place of `tracing = true`.

The same keys apply at `[tool.muru.run.tracing]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `config` | string | found by wrapture | The wrapture configuration: a `wrapture.toml`, or a `pyproject.toml` with a `[tool.wrapture]` table, relative to the project's directory. |

(config-project-tool-muru-vars-name)=
## `[tool.muru.vars.NAME]`

The table form of a var's declaration.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `default` | string |  | The value: text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` is another var, `${app:NAME}` is the application, by `name`, `release`, `revision` or `deployment`, and `$$` is a `$`. With none, the var must be set where the project runs. |
