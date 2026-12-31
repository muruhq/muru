<!-- Generated from crates/muru-config by tests/reference.rs; do not edit. -->

# The serve file

The settings `muructl serve` reads from a file of their own. `muru.serve.toml` in the project directory holds the settings of the image, is committed with the project and is read with nothing naming it. The file `muructl serve --config FILE` or `MURU_SERVE_CONFIG` names holds the settings of whoever operates one deployment, and is read over it. Both have this format. Each is read over the project's own settings: a key it sets takes precedence over the project's, and a key it leaves out is the project's. A `MURU_SERVE_*` variable takes precedence over the files, and an option over the variable. Its `[serve]` table holds the keys of `[tool.muru.serve]`. Its `[places]` and `[vars]` set the project's named places and values by name, and its `[[static]]` entries each take the place of the project's entry with the same path prefix, or are added to them. Its `[[instrumentation]]` entries come before the project's, and its `tracing`, `lazy_imports` and `import_report` take the place of the project's. In the `[serve]` table `timeout` and `memory` are merged with the project's by name, `pass_env` and `access_log_exclude` add to the project's lists, and `trusted_proxy` and `services` take the place of the project's. A relative path in the file is taken from the project. Any other key is refused.

The JSON Schema of the same keys, for an editor that checks TOML against one, is `https://docs.muruhq.dev/en/latest/schema/serve.schema.json`.

[Configuration](../../how-it-works/configuration.md) says which settings are the node's and which are one application's, and how this file is laid with the others.

(config-serve)=
## Top level

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of tables, {ref}`[[client_class]] <config-serve-client-class>` |  | Client classes in this deployment. Those of muru.serve.toml are tried before the project's `[[tool.muru.client_class]]`, and those of the file `--config` names before both. A class takes the place of a class of the same name below it. A list file is taken from the directory of the file that names it and read again when it changes. |
| `import_report` | boolean |  | The import report in this deployment, in place of the project's `import_report`. |
| `instrumentation` | array of tables, {ref}`[[instrumentation]] <config-serve-instrumentation>` |  | Instrumentation modules for this deployment, before the project's own. |
| `lazy_imports` | boolean |  | Deferring imports with unwrapt in this deployment, in place of the project's `lazy_imports`. |
| `places` | table of strings or tables, {ref}`[places.NAME] <config-serve-places-name>` |  | Where the project's named places are in this deployment, by name, over `[tool.muru.serve.places]`: an absolute path, a path relative to the project or a place reference, or a table with `path`, `create` and `mode`. |
| `request_filter` | array of tables, {ref}`[[request_filter]] <config-serve-request-filter>` |  | Request filters in this deployment: names for some requests, which `access_log` and `access_log_exclude` and the lists of `muructl requests --follow` choose them by. One in the file `--config` names takes the place of one of its name in muru.serve.toml. |
| `secrets` | table of tables, {ref}`[secrets.NAME] <config-serve-secrets-name>` |  | Where the secrets the project names come from in this deployment, by the secret's name: `{ env = "VARIABLE" }` for another variable's value, or `{ file = "PATH" }` for a file's contents. A secret with no entry is the container's variable of its own name. |
| `serve` | table, {ref}`[serve] <config-serve-serve>` |  | How `muructl serve` runs the application in this deployment, over `[tool.muru.serve]`. |
| `static` | array of tables, {ref}`[[static]] <config-serve-static>` |  | Directories of files the edge serves in this deployment, each in place of the project's entry with the same path prefix, or added to them. A `dir` may be an absolute path. |
| `tracing` | boolean or table, {ref}`[tracing] <config-serve-tracing>` |  | Tracing with wrapture in this deployment, in place of the project's `tracing`. |
| `vars` | table of strings |  | The values of the project's named values in this deployment, by name, over `[tool.muru.serve.vars]`: text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` another named value and `$$` a `$`. |

(config-serve-client-class)=
## `[[client_class]]`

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

(config-serve-instrumentation)=
## `[[instrumentation]]`

One instrumentation module of a release: a tool such as an import timer or an APM agent, imported before the application and set up apart from it, with settings that only it is given.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `module` | string | required | The module, as a dotted Python module name. |
| `settings` | table |  | The settings its `configure` function is given, as a table of any values. |

(config-serve-places-name)=
## `[places.NAME]`

The table form of a place's binding.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `create` | string |  | Whether the directory is made when it is missing, in place of what the declaration says. `no`: Nothing is made, and a missing directory stops the start. `dir`: The directory alone is made; its parent must exist. `parents`: The directory and every missing directory above it are made. |
| `mode` | integer |  | The permissions of each directory that is made, as an octal number such as 0o750, in place of what the declaration says. |
| `path` | string | required | The directory: an absolute path, a relative path, or a place reference such as `media:reports`. |

(config-serve-request-filter)=
## `[[request_filter]]`

A `[[request_filter]]` table: a name for some requests, which the access log's lists, the lists of `muructl requests --follow` and other filters choose them by. A request matches when every key given holds, and a key with several entries holds when any of them does, except `all_of` and `none_of`. A filter only says which requests are seen, and changes nothing for them.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `all_of` | string or array of strings |  | Request filters that all have to match. |
| `any_of` | string or array of strings |  | Request filters, at least one of which has to match: names, `http-errors:STATUS`, `slow:DURATION` and `path:PATTERN`. |
| `app` | string or array of strings |  | The application the request is for, or a list of them. A key of a filter for the whole node alone. |
| `exact` | boolean | `false` | Whether each of `paths` covers that path alone, and not the paths under it. |
| `group` | string or array of strings |  | The worker group that served the request, or a list of them. |
| `match` | table, {ref}`[request_filter.match] <config-serve-request-filter-match>` |  | The client classes, hosts and methods of the requests, each list any of its entries. |
| `name` | string | required | The filter's name: lowercase letters, digits and hyphens, up to 63 characters. `errors`, `http-errors`, `websocket-errors` and `slow` are Muru's own filters, and `all`, `none` and `path` are entries of a list, so no filter may have one of these names. |
| `none_of` | string or array of strings |  | Request filters none of which may match. |
| `paths` | array of strings |  | Path patterns, one of which covers the request's path: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/healthz` covers `/healthz` and every path under it. A filter for every application compares the path the client sent; one that names an application, or that an application or a project defines, the path the application sees. |
| `reason` | string or array of strings |  | Muru's reason for a response it made itself, such as `queue_timeout`, or a list of them. |
| `slower_than` | string |  | The least total time, for example 500ms. The record of a WebSocket closing never matches, since its time is how long the socket was open. |
| `status` | integer or string or array of integers or strings |  | The response's status: a number such as 404, a range such as `500-503`, a class such as `4xx`, or a list of these. |
| `virtual_host` | string or array of strings |  | The virtual host that took the request, by its name in the configuration, or a list of them. A key of a filter for the whole node alone. |
| `websocket_close` | string or array of strings |  | How a WebSocket closed, on the record of it closing: `normal`, `going_away`, `idle_timeout`, `drained`, `abnormal`, `too_large`, `protocol_error`, `server_error` or `other`, or a list of them. |

(config-serve-request-filter-match)=
## `[request_filter.match]`

The requests a worker group takes for its paths: every list given must name the request's class, host or method.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of strings |  | Client classes. |
| `host` | array of strings |  | Hosts: a virtual host's name or a name it answers to, or under `muructl run` the name the request carries. |
| `method` | array of strings |  | Methods, compared in upper case. |

(config-serve-secrets-name)=
## `[secrets.NAME]`

Where a secret's value comes from under `muructl run` and `muructl serve`, an entry of `[secrets]` in muru.local.toml, muru.serve.toml or the serve file: another variable's value, or a file's contents.

The same keys apply at `[serve.tunnel.token]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `env` | string |  | The environment variable whose value is the secret's. |
| `file` | string |  | The file whose contents are the secret's. A relative path is taken from the directory of the file that names it. |

(config-serve-serve)=
## `[serve]`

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
| `limits` | table, {ref}`[serve.limits] <config-serve-serve-limits>` |  | The most the application may have for a request: caps on what it asks in its own table and its requests rules. A table of the serve file alone. |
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
| `preload` | string | `"auto"` | Whether the application is imported before the workers are forked: `auto`, `true` or `false`. |
| `processes` | integer or string | `"auto"` | Worker processes, or `auto` for the container's CPU limit, else the CPU count. |
| `request_cpu` | boolean | `true` | Whether the CPU time of each request on an application thread is measured. |
| `services` | array of strings | `all`: those that start automatically | Which of the project's services run in the container: `all`, `none`, or their names. |
| `shutdown_budget` | string | `"8s"` | How long the whole stop may take, the delay included. |
| `shutdown_delay` | string | `"0s"` | How long the listener keeps accepting after SIGTERM, readiness failing, with every connection closing after its response. |
| `spool_quota` | string | `"1GB"` | The most request bodies spooled to disk at once. |
| `static_dir` | string | `"staticfiles"` | The directory of built static files, given as `MURU_STATIC_DIR` and named `static:` in static entries, a relative one taken from the project. |
| `switch_interval` | string | Python's own, 5ms | How long a thread computing in Python keeps the GIL once another waits for it, for example 2ms, as `sys.setswitchinterval` takes it. A value the application's own code sets holds over it, and it does nothing in a worker without a GIL. |
| `sync_threads` | integer | `8` | Threads for synchronous code called from an ASGI application. |
| `threads` | integer | `4` | Threads per WSGI worker. |
| `timeout` | array of strings |  | The workers' and the connections' timeouts as NAME=DURATION, as `--timeout` takes them. The four timeouts of a request (`queue`, `deadline`, `body_idle` and `response_idle`) are not set here: the application asks for them in its own table, and the operator caps them in `[serve.limits]`. |
| `timestamps` | boolean | `false` | Whether every line carries the full UTC time. |
| `trusted_proxy` | array of strings | loopback peers, for their forwarding headers alone | The proxies whose forwarding headers are applied: addresses, CIDR ranges, or loopback, private and unix. A proxy named here also gets a proxy's share of connections and keep-alive timeout. |
| `tunnel` | table, {ref}`[serve.tunnel] <config-serve-serve-tunnel>` |  | A named Cloudflare Tunnel whose agent runs beside the application. A table of the serve file alone. |
| `uploads_dir` | string | `"uploads"` | The uploads part, never served, a relative one taken from the data directory. |

(config-serve-serve-limits)=
## `[serve.limits]`

The operator's caps on the limits an application may ask for a request: a `limits` table of a virtual host, an application or a route, `[serve.limits]` in the serve file and `[run.limits]` in muru.local.toml. A cap is the most an application may have: it lowers what the application asks, or the built-in default where it asks nothing, and never raises or supplies a value.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | the wider cap, else 5m | The longest a client may pause while sending a body. |
| `max_body_size` | string | the wider cap, else 100MB | The largest request body, for example 100MB. |
| `queue_timeout` | string | the wider cap, else 30s | The longest a request may wait for a worker. |
| `request_deadline` | string | the wider cap, else 10m | The longest a request may take to produce its response head. |
| `response_idle_timeout` | string | the wider cap, else 5m | The longest a worker may pause mid-response. |
| `websocket_max_message_size` | string | the wider cap, else 64MB | The largest WebSocket message a client may send, for example 64MB. |

(config-serve-serve-tunnel)=
## `[serve.tunnel]`

The `[serve.tunnel]` table of the serve file and muru.serve.toml: a named Cloudflare Tunnel whose agent `muructl serve` runs beside the application, each replica its own on the same token.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `args` | array of strings |  | Further arguments for the agent, passed after Muru's own, such as `["--protocol", "http2"]`. Each is a flag or the value of the flag before it, and a flag Muru sets itself or keeps unset is refused. |
| `command` | string | `"cloudflared"` | The agent's program: a name found on `PATH`, or a path, a relative one taken from the working directory. |
| `provider` | string | `"cloudflared"` | The agent that makes the tunnel. |
| `required` | boolean | `true` | Whether the container needs the tunnel: `/readyz` then waits for it, and an agent that keeps exiting ends the process so the container is replaced. With `false` the tunnel runs beside the listen address without holding readiness. |
| `token` | table, {ref}`[secrets.NAME] <config-serve-secrets-name>` | required | The tunnel's token: `{ env = "NAME" }`, the variable the platform gives it in, or `{ file = "PATH" }`, the file it is mounted as. The agent is given it in its environment, never on its command line. |

(config-serve-static)=
## `[[static]]`

A directory of an application's own files, an entry of the `[[tool.muru.static]]` or `[[app.NAME.release.ID.static]]` array: a path prefix the edge serves from a directory under the release's source, with the application taking what no file answers. Served by `muructl run` and the daemon alike, from the release the request was routed to.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cache` | table, {ref}`[static.cache] <config-serve-static-cache>` |  | The cache headers files are sent with. |
| `case` | string | `"strict"` | `strict` (the default), which matches names as they are on disk, or `insensitive`. |
| `dir` | string | required | The directory: `source:` for the release's source directory, `static:` for the release's built static files or `media:` for the application's media part, each with an optional directory inside it after the colon; or a path, absolute, or relative to the source directory as `source:` is. |
| `fallback` | string |  | The file served for paths with no file of their own, for a single-page application under the prefix. |
| `index` | array of strings | `["index.html"]` | The files tried, in order, when a directory is requested. |
| `path` | string | required | The path prefix, such as `/static/`; the longest wins, on segment boundaries, and `/` is not allowed, since every path would then be looked up as a file first. |
| `redirect_slash` | boolean | `true` | Whether a directory asked for without a trailing slash is redirected to the slash form. |

(config-serve-static-cache)=
## `[static.cache]`

A static route's cache headers.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `except` | array of strings |  | Files that get no-cache instead, by pattern on their path within the route. |
| `immutable` | boolean | `false` | Whether files are marked immutable. |
| `max_age` | string |  | How long clients may keep a file, for example 1y or 1h. |

(config-serve-tracing)=
## `[tracing]`

Tracing turned on with its settings, in place of `tracing = true`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `config` | string | found by wrapture | The wrapture configuration: a `wrapture.toml`, or a `pyproject.toml` with a `[tool.wrapture]` table, relative to the project's directory. |
