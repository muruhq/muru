<!-- Generated from crates/muru-config by tests/reference.rs; do not edit. -->

# muru.local.toml

A developer's own settings for `muructl run`, in `muru.local.toml` beside the project, which is not committed. Its `[run]` table holds the keys of `[tool.muru.run]` and takes precedence over them; lists add to the project's. Its `[[instrumentation]]` entries come before the project's, and its `tracing`, `lazy_imports` and `import_report` take the place of the project's. Its `instance` names the instance the other muructl commands run in the checkout reach. Its `[[static]]` entries each take the place of the project's entry with the same path prefix, or are added to them.

The JSON Schema of the same keys, for an editor that checks TOML against one, is `https://docs.muruhq.dev/en/latest/schema/local.schema.json`.

[Configuration](../../how-it-works/configuration.md) says which settings are the node's and which are one application's, and how this file is laid with the others.

(config-local)=
## Top level

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `build` | table, {ref}`[build] <config-local-build>` |  | When `muructl run` builds the environment. |
| `client_class` | array of tables, {ref}`[[client_class]] <config-local-client-class>` |  | Client classes for this machine's runs: rules tried, before the project's `[[tool.muru.client_class]]`, for each request. A class here takes the place of the project's class of the same name. A list file is taken from this file's directory and read again when it changes. |
| `import_report` | boolean |  | The import report for this machine's runs, in place of the project's `import_report`. |
| `instance` | string |  | The named instance the muructl commands run in this checkout reach, such as `muructl deploy` and `muructl status`, unless `--instance`, `--socket`, `MURU_INSTANCE` or `MURU_SOCKET` names another; a development run of the checkout still answers the commands it can. A key of this file alone, never of the project's. |
| `instrumentation` | array of tables, {ref}`[[instrumentation]] <config-local-instrumentation>` |  | Instrumentation modules for this machine's runs, before the project's own. |
| `lazy_imports` | boolean |  | Deferring imports with unwrapt for this machine's runs, in place of the project's `lazy_imports`. |
| `places` | table of strings or tables, {ref}`[places.NAME] <config-local-places-name>` |  | Where the project's named places are on this machine, by name, over `[tool.muru.run.places]`: an absolute path, a path relative to this file's directory or a place reference, or a table with `path`, `create` and `mode`. |
| `request_filter` | array of tables, {ref}`[[request_filter]] <config-local-request-filter>` |  | Request filters for this machine's runs: names for some requests, which `access_log` and `access_log_exclude` and the lists of `muructl requests --follow` choose them by. One here takes the place of the project's filter of the same name. |
| `run` | table, {ref}`[run] <config-local-run>` |  | How `muructl run` serves the project, over `[tool.muru.run]`. |
| `secrets` | table of tables, {ref}`[secrets.NAME] <config-local-secrets-name>` |  | Where the secrets the project names come from on this machine, by the secret's name: `{ env = "VARIABLE" }` for another variable's value, or `{ file = "PATH" }` for a file's contents. A secret with no entry is the variable of its own name in the environment the run gives the application. |
| `static` | array of tables, {ref}`[[static]] <config-local-static>` |  | Directories of files this machine's runs serve, each in place of the project's entry with the same path prefix, or added to them. A `dir` may be an absolute path. |
| `tracing` | boolean or table, {ref}`[tracing] <config-local-tracing>` |  | Tracing with wrapture for this machine's runs, in place of the project's `tracing`. |
| `vars` | table of strings |  | The values of the project's named values on this machine, by name, over `[tool.muru.run.vars]`: text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` another named value and `$$` a `$`. |

(config-local-build)=
## `[build]`

The `[build]` table of muru.local.toml.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `when` | string |  | When the environment is built before the application starts. `auto`: Build a missing environment; leave an existing one alone at start, and under `muructl run` build when the lock changes. `always`: Build before every start too. `never`: Build nothing. |

(config-local-client-class)=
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

(config-local-instrumentation)=
## `[[instrumentation]]`

One instrumentation module of a release: a tool such as an import timer or an APM agent, imported before the application and set up apart from it, with settings that only it is given.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `module` | string | required | The module, as a dotted Python module name. |
| `settings` | table |  | The settings its `configure` function is given, as a table of any values. |

(config-local-places-name)=
## `[places.NAME]`

The table form of a place's binding.

The same keys apply at `[run.places.NAME]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `create` | string |  | Whether the directory is made when it is missing, in place of what the declaration says. `no`: Nothing is made, and a missing directory stops the start. `dir`: The directory alone is made; its parent must exist. `parents`: The directory and every missing directory above it are made. |
| `mode` | integer |  | The permissions of each directory that is made, as an octal number such as 0o750, in place of what the declaration says. |
| `path` | string | required | The directory: an absolute path, a relative path, or a place reference such as `media:reports`. |

(config-local-request-filter)=
## `[[request_filter]]`

A `[[request_filter]]` table: a name for some requests, which the access log's lists, the lists of `muructl requests --follow` and other filters choose them by. A request matches when every key given holds, and a key with several entries holds when any of them does, except `all_of` and `none_of`. A filter only says which requests are seen, and changes nothing for them.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `all_of` | string or array of strings |  | Request filters that all have to match. |
| `any_of` | string or array of strings |  | Request filters, at least one of which has to match: names, `http-errors:STATUS`, `slow:DURATION` and `path:PATTERN`. |
| `app` | string or array of strings |  | The application the request is for, or a list of them. A key of a filter for the whole node alone. |
| `exact` | boolean | `false` | Whether each of `paths` covers that path alone, and not the paths under it. |
| `group` | string or array of strings |  | The worker group that served the request, or a list of them. |
| `match` | table, {ref}`[request_filter.match] <config-local-request-filter-match>` |  | The client classes, hosts and methods of the requests, each list any of its entries. |
| `name` | string | required | The filter's name: lowercase letters, digits and hyphens, up to 63 characters. `errors`, `http-errors`, `websocket-errors` and `slow` are Muru's own filters, and `all`, `none` and `path` are entries of a list, so no filter may have one of these names. |
| `none_of` | string or array of strings |  | Request filters none of which may match. |
| `paths` | array of strings |  | Path patterns, one of which covers the request's path: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/healthz` covers `/healthz` and every path under it. A filter for every application compares the path the client sent; one that names an application, or that an application or a project defines, the path the application sees. |
| `reason` | string or array of strings |  | Muru's reason for a response it made itself, such as `queue_timeout`, or a list of them. |
| `slower_than` | string |  | The least total time, for example 500ms. The record of a WebSocket closing never matches, since its time is how long the socket was open. |
| `status` | integer or string or array of integers or strings |  | The response's status: a number such as 404, a range such as `500-503`, a class such as `4xx`, or a list of these. |
| `virtual_host` | string or array of strings |  | The virtual host that took the request, by its name in the configuration, or a list of them. A key of a filter for the whole node alone. |
| `websocket_close` | string or array of strings |  | How a WebSocket closed, on the record of it closing: `normal`, `going_away`, `idle_timeout`, `drained`, `abnormal`, `too_large`, `protocol_error`, `server_error` or `other`, or a list of them. |

(config-local-request-filter-match)=
## `[request_filter.match]`

The requests a worker group takes for its paths: every list given must name the request's class, host or method.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of strings |  | Client classes. |
| `host` | array of strings |  | Hosts: a virtual host's name or a name it answers to, or under `muructl run` the name the request carries. |
| `method` | array of strings |  | Methods, compared in upper case. |

(config-local-run)=
## `[run]`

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
| `limits` | table, {ref}`[run.limits] <config-local-run-limits>` |  | The most the application may have for a request on this machine: caps on what it asks in its own table and its requests rules, which `--max-body-size` and `--timeout` set for one run. A table of muru.local.toml alone. |
| `pass_env` | array of strings |  | Variables of the environment `muructl run` was started with that a clean environment lets through. Each is a name, or a name with a `*` suffix such as `AWS_*`. Applied only with `clean_env`. |
| `places` | table of strings or tables, {ref}`[places.NAME] <config-local-places-name>` |  | Where the project's named places are for every checkout's run, by name: a relative path in the project or a place reference, never an absolute path, or a table with `path`, `create` and `mode`. A key of the project's own run table; in muru.local.toml the table is `[places]`. |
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
| `tracing` | boolean or table, {ref}`[tracing] <config-local-tracing>` |  | Tracing with wrapture for `muructl run`, as a boolean or a table with `config`, in place of the project's `tracing`. The daemon and `muructl serve` take the project's. |
| `tunnel` | table, {ref}`[run.tunnel] <config-local-run-tunnel>` |  | The quick tunnel `muructl run --tunnel` starts: who may use its public address and how its agent is run. The table configures the tunnel and never starts one, which only the flag does. |
| `vars` | table of strings |  | The values of the project's named values for every checkout's run, by name, each in place of the one `[tool.muru.vars]` declares: text in which `${place:NAME}` is a place's absolute path, `${var:NAME}` another named value, `${app:NAME}` the application, by `name`, `release`, `revision` or `deployment`, and `$$` a `$`. A key of the project's own run table; in muru.local.toml the table is `[vars]`. |

(config-local-run-limits)=
## `[run.limits]`

The operator's caps on the limits an application may ask for a request: a `limits` table of a virtual host, an application or a route, `[serve.limits]` in the serve file and `[run.limits]` in muru.local.toml. A cap is the most an application may have: it lowers what the application asks, or the built-in default where it asks nothing, and never raises or supplies a value.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | the wider cap, else 5m | The longest a client may pause while sending a body. |
| `max_body_size` | string | the wider cap, else 100MB | The largest request body, for example 100MB. |
| `queue_timeout` | string | the wider cap, else 30s | The longest a request may wait for a worker. |
| `request_deadline` | string | the wider cap, else 10m | The longest a request may take to produce its response head. |
| `response_idle_timeout` | string | the wider cap, else 5m | The longest a worker may pause mid-response, and a client may take nothing of one. |
| `websocket_max_message_size` | string | the wider cap, else 64MB | The largest WebSocket message a client may send, for example 64MB. |

(config-local-run-tunnel)=
## `[run.tunnel]`

The `[tool.muru.run.tunnel]` table of a pyproject.toml, or `[run.tunnel]` in a muru.toml and in muru.local.toml: the quick tunnel of `muructl run --tunnel`. It does nothing without the flag.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `access` | string | `"link"` | Who may use the tunnel's address: `link`, those who entered by an entry link, or `open`, anyone. `link`: Whoever entered by an entry link, and anyone for `open_paths`. `open`: Anyone who has the address. |
| `args` | array of strings |  | Further arguments for the agent, passed after Muru's own, such as `["--protocol", "http2"]`. Each is a flag or the value of the flag before it. A flag Muru sets itself or keeps unset is refused: where the tunnel sends requests, its configuration file, its identity, its metrics address, its grace period and its updates are Muru's. |
| `command` | string | `"cloudflared"` | The agent's program: a name found on `PATH`, or a path, a relative one taken from the project. |
| `open_paths` | array of strings |  | Path prefixes anyone may request through the tunnel without an entry link, such as a webhook's. Each covers its own path and those under it: `/webhooks` covers `/webhooks` and `/webhooks/stripe`, not `/webhooksx`. |
| `provider` | string | `"cloudflared"` | The agent that makes the tunnel. |

(config-local-secrets-name)=
## `[secrets.NAME]`

Where a secret's value comes from under `muructl run` and `muructl serve`, an entry of `[secrets]` in muru.local.toml, muru.serve.toml or the serve file: another variable's value, or a file's contents.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `env` | string |  | The environment variable whose value is the secret's. |
| `file` | string |  | The file whose contents are the secret's. A relative path is taken from the directory of the file that names it. |

(config-local-static)=
## `[[static]]`

A directory of an application's own files, an entry of the `[[tool.muru.static]]` or `[[app.NAME.release.ID.static]]` array: a path prefix the edge serves from a directory under the release's source, with the application taking what no file answers. Served by `muructl run` and the daemon alike, from the release the request was routed to.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cache` | table, {ref}`[static.cache] <config-local-static-cache>` |  | The cache headers files are sent with. |
| `case` | string | `"strict"` | `strict` (the default), which matches names as they are on disk, or `insensitive`. |
| `dir` | string | required | The directory: `source:` for the release's source directory, `static:` for the release's built static files or `media:` for the application's media part, each with an optional directory inside it after the colon; or a path, absolute, or relative to the source directory as `source:` is. |
| `fallback` | string |  | The file served for paths with no file of their own, for a single-page application under the prefix. |
| `index` | array of strings | `["index.html"]` | The files tried, in order, when a directory is requested. |
| `path` | string | required | The path prefix, such as `/static/`; the longest wins, on segment boundaries, and `/` is not allowed, since every path would then be looked up as a file first. |
| `redirect_slash` | boolean | `true` | Whether a directory asked for without a trailing slash is redirected to the slash form. |

(config-local-static-cache)=
## `[static.cache]`

A static route's cache headers.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `except` | array of strings |  | Files that get no-cache instead, by pattern on their path within the route. |
| `immutable` | boolean | `false` | Whether files are marked immutable. |
| `max_age` | string |  | How long clients may keep a file, for example 1y or 1h. |

(config-local-tracing)=
## `[tracing]`

Tracing turned on with its settings, in place of `tracing = true`.

The same keys apply at `[run.tracing]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `config` | string | found by wrapture | The wrapture configuration: a `wrapture.toml`, or a `pyproject.toml` with a `[tool.wrapture]` table, relative to the project's directory. |
