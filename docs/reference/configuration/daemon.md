<!-- Generated from crates/muru-config by tests/reference.rs; do not edit. -->

# The daemon's configuration

The keys of the daemon's own configuration file, `muru.toml` in its configuration directory, which say how the daemon runs: its listeners, limits, the proxy, compression, secret stores, logs, shutdown, metrics, events, the dashboard and the overlay webhook. It is read when the daemon starts and on `muructl daemon reload`. What the daemon serves is not in this file: an application, a host, a route, an upstream, a service or an overlay here is refused, with a message that says to give it to `muructl apply`. Client classes, rate limits and conditions defined here are the node's: every applied file may use them, and none may define one of the same name. The client classes' list files are taken from this file's directory, and every other path is absolute.

The JSON Schema of the same keys, for an editor that checks TOML against one, is `https://docs.muruhq.dev/en/latest/schema/daemon.schema.json`.

[Configuration](../../how-it-works/configuration.md) says which settings are the node's and which are one application's, and how this file is laid with the others.

(config-daemon)=
## Top level

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of tables, {ref}`[[client_class]] <config-daemon-client-class>` |  | Client classification rules, in order, from the daemon's own file or an applied one. |
| `compression` | table, {ref}`[compression] <config-daemon-compression>` |  | How responses are compressed. |
| `condition` | table of tables, {ref}`[condition.NAME] <config-daemon-condition-name>` |  | Named conditions over Muru's own signals, from the daemon's own file or an applied one. |
| `daemon` | table, {ref}`[daemon] <config-daemon-daemon>` |  | How the daemon itself runs. |
| `dashboard` | table, {ref}`[dashboard] <config-daemon-dashboard>` |  | The dashboard. |
| `error_override` | table, {ref}`[error_override] <config-daemon-error-override>` |  | Replace the application's own error responses with error pages. |
| `error_pages` | table of tables, {ref}`[error_pages.STATUS] <config-daemon-error-pages-status>` |  | Custom error pages, by status or status:reason. |
| `events` | table, {ref}`[events] <config-daemon-events>` |  | How long events are kept, and the event sinks. |
| `limits` | table, {ref}`[limits] <config-daemon-limits>` |  | Limits in force everywhere. |
| `listener` | array of tables, {ref}`[[listener]] <config-daemon-listener>` |  | Listeners. |
| `logging` | table, {ref}`[logging] <config-daemon-logging>` |  | Python logging defaults for every release, under each application's and release's own, from the daemon's own file. Read when a host starts. |
| `logs` | table, {ref}`[logs] <config-daemon-logs>` |  | Log rotation and the access log. |
| `metrics` | table, {ref}`[metrics] <config-daemon-metrics>` |  | The metrics listener. |
| `overlay_webhook` | table, {ref}`[overlay_webhook] <config-daemon-overlay-webhook>` |  | The overlays' external trigger. |
| `places` | table of strings or tables, {ref}`[places.NAME] <config-daemon-places-name>` |  | Named places every application on the node may use, by name, from the daemon's own file: an absolute path, a path relative to the file's directory or a reference to another of the table's places, or a table with `path`, `create` and `mode`. An application's own `[app.NAME.places]` replaces one of the same name. |
| `proxy` | table, {ref}`[proxy] <config-daemon-proxy>` |  | Trusted proxies and the headers taken from them. |
| `rate_limit` | table of tables, {ref}`[rate_limit.NAME] <config-daemon-rate-limit-name>` |  | Rate limits by name, from the daemon's own file or an applied one. |
| `request_filter` | array of tables, {ref}`[[request_filter]] <config-daemon-request-filter>` |  | Request filters: names for some requests, which `access_log`, `access_log_exclude` and the lists of `muructl requests --follow` choose them by, from the daemon's own file or an applied one. A filter here is for every application, and takes the place of one of its name that an application or its project defines. |
| `secrets` | table, {ref}`[secrets] <config-daemon-secrets>` |  | Secret stores. |
| `shutdown` | table, {ref}`[shutdown] <config-daemon-shutdown>` |  | What SIGTERM means to the daemon, and how a shutdown runs. |
| `tools` | table, {ref}`[tools] <config-daemon-tools>` |  | uv and interpreter installs. |
| `vars` | table of strings |  | Named values every application on the node may use, by name, from the daemon's own file: text in which `${var:NAME}` is another value of the table, `${place:NAME}` the absolute path of a place of the `[places]` table, `${app:NAME}` the application that uses the value, by `name`, `release`, `revision` or `deployment`, and `$$` a `$`. An application's own `[app.NAME.vars]` replaces one of the same name. |

(config-daemon-client-class)=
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

(config-daemon-compression)=
## `[compression]`

The `[compression]` table: how the edge compresses responses. Every key is optional. A virtual host and a route take the same table, where a key left out is the level beneath's.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Whether responses are compressed at all. |
| `encodings` | array of strings | `["br", "zstd", "gzip"]` | The encodings offered in preference order: br, zstd and gzip. An empty list is refused; `enabled = false` turns compression off. |
| `level` | string | `"default"` | How hard to compress: fast, default or best. |
| `min_size` | string | `"1KB"` | The smallest body worth compressing, for example 1KB; at least 1 byte. |
| `types` | array of strings | `["text/*", "application/json", "application/javascript", "application/xml", "image/svg+xml"]` | The content types compressed: exact types or a family as text/*. An empty list is refused. |

(config-daemon-condition-name)=
## `[condition.NAME]`

A named condition over Muru's own signals: when it fires and when it resolves, evaluated by the daemon every second. Nothing acts on a condition but what names it.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `clear_for` | string | `"0s"` | How long the condition must be clear at every evaluation before it resolves. |
| `clear_when` | string |  | The expression that resolves it; without one, it resolves when `when` has not held for `clear_for`. |
| `for` | string | `"0s"` | How long `when` must hold at every evaluation before the condition fires, such as `1m`. |
| `min_requests` | integer | `100` | The requests a share, error rate or latency needs in its window to be a figure; fewer leave the term unknown. |
| `when` | string | required | The expression that fires the condition, such as `error_rate{app='shop'} > 0.2`. |

(config-daemon-daemon)=
## `[daemon]`

The `[daemon]` table of the daemon's file: how the daemon itself runs.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `budget` | table, {ref}`[daemon.budget] <config-daemon-daemon-budget>` |  | The node's budget across every application. |
| `debug_exec` | boolean | `false` | Allow `muructl debug exec`, which runs code in a worker; off unless set. |
| `detours` | boolean | `false` | Let `muructl detour run` put a development run behind this daemon's edge as a release of an application; off unless set, read when the daemon starts, and refused by a system daemon. |
| `disk_warning` | string | `"10%"` | The room a file system that the daemon writes to must have left, as a share of its size such as `10%`, which holds for its inodes too, or as a size such as `1GB`. The daemon checks once a minute: a file system that goes under it raises the event `disk.low`, and one that rises a tenth above it again raises `disk.recovered`. `muructl status` marks a file system under it as low, and `muructl doctor` warns of one. `0%` turns the warning off. |
| `keep_command_runs` | integer | `20` | How many runs of each of an application's commands are kept, with their output, once they have ended; at least 1. |
| `keep_releases` | integer | every release is kept | How many of an application's releases are kept beside the one that serves and the one a rollback restores, for every application that sets no `keep_releases` of its own. After a release takes all of an application's traffic the daemon removes the older ones, as `muructl release prune --keep` does, with their logs. Unset, nothing is removed. |
| `local_names` | boolean | `true` | Whether a user daemon answers `APP.localhost` and `*.APP.localhost` for every application that serves, on each listener bound to a loopback address, as a host of that name with a route at `/` to the application would. A name a declared host claims goes to that host. The system daemon answers no such names. Read when the daemon starts. |
| `max_source_size` | string | `"1GB"` | The largest source archive the daemon stores, and the most one may unpack to, as a size such as `500MB` or `2GB`. A source larger than this is refused as it arrives. |
| `pass_env` | array of strings |  | Variables of the daemon's own environment passed to a release's host, workers, commands and managed servers, beside `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `LC_*`, `TZ` and `TMPDIR`. Each is a name, or a name with a `*` suffix such as `AWS_*`. A release's own variables override them. |
| `prune_cache` | boolean | `false` | Whether the daemon removes from its cache the runtime libraries of other versions of Muru and the downloaded Pythons that no release uses, as `muructl cache prune daemon` does. It does so when it starts as another version of Muru than the daemon that last ran on its state directory, and after releases are removed. What a release uses is never removed. A prune that removes something raises the event `cache.pruned`, and one that fails `cache.prune_failed`. |
| `services` | string | `"all"` | Which services this node runs: `all`, those of applied files and those its applications' projects declare; `node`, only those of applied files; or `none`. What is not run is refused when it is applied or deployed. `all`: The node's own and those its applications' projects declare. `node`: Only the node's own, from `[service.NAME]` in applied files. `none`: None. |
| `user` | string | `"muru"` | The service user: whom a daemon that runs as root starts the edge, and the applications that name no user of their own, as. Never root. |
| `uv_cache` | table, {ref}`[daemon.uv_cache] <config-daemon-daemon-uv-cache>` |  | How the uv caches the daemon builds environments with are kept within bounds. |

(config-daemon-daemon-budget)=
## `[daemon.budget]`

The `[daemon.budget]` table: what the releases on the node may hold between them. A limit left out is off, except that memory and cpu default to the daemon's own cgroup's limits when it has them (issue 384).

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cpu` | number |  | CPU cores the workers use, as measured. Omitted, it is the quota of the daemon's cgroup's cpu.max, read at each decision, and off without one. |
| `memory` | string |  | Memory for the hosts, the workers, managed server instances and services, as a size such as 12GB. Omitted, it is the daemon's cgroup's memory.max less a headroom of 10% (at least 128MB), read at each decision, and off without one. |
| `workers` | integer |  | Worker processes and managed server instances; off when omitted. |

(config-daemon-daemon-uv-cache)=
## `[daemon.uv_cache]`

The `[daemon.uv_cache]` table of the daemon's file: how the uv caches the daemon builds environments with, one for each user releases run as, are kept within bounds. A cache is never cleaned while a build uses it. A clean that gave space back raises the event `cache.pruned`, and one that fails `cache.prune_failed`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `max_age` | string | no limit | Clean a whole cache when it was last cleaned whole longer ago than this, as a duration such as `30d`. A cache never cleaned counts from when the daemon first has the setting. The daemon checks when it starts and once an hour. Refused with `per-build`. |
| `max_size` | string | no limit | Clean a whole cache when the files only it holds, those no environment shares through a hard link, come to more than this, as a size such as `1GB`. The daemon checks after each build and after releases are removed. Refused with `per-build`. |
| `mode` | string | `"keep"` | What happens to a cache between builds. `keep`: it persists, and only `max_size` and `max_age` clean it. `prune`: after releases are removed, each package that a removed release was built with, at a version no release still kept on the cache was built with, is cleaned from it with `uv cache clean`, and then `uv cache prune` is run. `per-build`: each build has a cache of its own, removed when the build ends, so every build downloads everything. `keep`: The cache persists. `prune`: Packages no kept release was built with are cleaned after releases are removed. `per-build`: Each build has a cache of its own. |

(config-daemon-dashboard)=
## `[dashboard]`

The `[dashboard]` table: where the daemon serves its dashboard and JSON gateway, which show and never change.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `listen` | string |  | The loopback address the dashboard is served on, such as 127.0.0.1:8090; not served when omitted. |

(config-daemon-error-override)=
## `[error_override]`

Replacing an application's own error responses with error pages, the `error_override` table.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `statuses` | array of integers |  | The statuses whose responses are replaced. |
| `when` | string | `"all"` | When a listed response is replaced: `all` (the default), `empty_body`, `not_json` or `html_only`. |

(config-daemon-error-pages-status)=
## `[error_pages.STATUS]`

A custom error page: one entry of an `error_pages` table, keyed by status (`404`) or status and reason (`"503:maintenance"`). Exactly one of `file`, `template` and `path` is given.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `content_type` | string | `"text/html; charset=utf-8"` | The content type of a template. |
| `file` | string |  | A file sent as the body, with the content type its name implies. A relative path is taken from the source directory for a release's own page (in `[tool.muru]`, `muru.toml` or the release's table), and from the file's directory for any other page in a file `muructl apply` reads, the daemon's own file included. |
| `path` | string |  | An application path the edge asks for the page, as an internal sub-request that sees `muru.original_status` and `muru.error_reason`. |
| `template` | string |  | A MiniJinja template the edge renders for each error, such as `<h1>{{ status }} {{ title }}</h1>`. Its values are `status`, `title`, `reason`, `description`, `request_id`, `retry_after`, `host`, `path`, `method`, `scheme`, `query`, `url`, `app` and `release`. It is checked when the configuration is applied. |

(config-daemon-events)=
## `[events]`

The `[events]` table: how long the daemon keeps its events, and the sinks they are pushed to.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `keep` | string | `"7d"` | How long events are kept, as a duration such as `7d` or `36h`. The daemon removes older ones once a minute, oldest first. The newest event is always kept, and events a webhook sink has yet to deliver are kept past this, up to `max_count`. |
| `max_count` | integer | `100000` | The most events kept, at least 1. Past it the oldest are removed as each new one is recorded, whatever their age and whether or not a sink has delivered them. |
| `sink` | array of tables, {ref}`[[events.sink]] <config-daemon-events-sink>` |  | The sinks, each an `[[events.sink]]` entry. |

(config-daemon-events-sink)=
## `[[events.sink]]`

An `[[events.sink]]` entry: a webhook that receives events as signed CloudEvents requests.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `kind` | string | `"webhook"` | The kind of sink; only webhook for now. |
| `level` | string |  | The least serious level delivered: events of it and of the more serious levels are, and every event without it. `info`: Something happened as it should. `notice`: Something an operator may want to know of. `warning`: Something may need attention. `error`: Something failed. |
| `name` | string | required | The sink's name. |
| `secret` | string |  | The key deliveries are signed with. |
| `secret_file` | string |  | A file holding the key, instead of `secret`. A relative path is taken from the file's directory. |
| `types` | array of strings |  | Event types delivered, as patterns such as `release.*`; every type when empty. |
| `url` | string | required | Where deliveries go, an http:// or https:// URL. |

(config-daemon-limits)=
## `[limits]`

The `[limits]` table: sizes and durations as the configuration writes them. Its `max_body_size`, `queue_timeout`, `request_deadline`, `body_idle_timeout` and `response_idle_timeout` are the node's caps on what an application may ask for a request: nothing served goes above them, and an application that asks nothing has the built-in default (10MB, 5s, 60s, 60s and 60s), lowered to the cap.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `body_idle_timeout` | string | `"5m"` | The longest an application may ask for a client to pause while sending a body. |
| `header_read_timeout` | string | `"30s"` | Time allowed for a complete request head. |
| `http2` | table, {ref}`[limits.http2] <config-daemon-limits-http2>` |  | HTTP/2 settings. |
| `keep_alive_timeout` | string | `"20s"` | Idle time before a keep-alive connection is closed. |
| `keep_alive_timeout_proxy` | string | `"75s"` | The same for connections from trusted proxies. |
| `max_body_size` | string | `"100MB"` | The largest request body an application may ask for, for example 100MB. |
| `max_connections` | integer | `65536` | Open connections per listener. |
| `max_connections_per_client` | integer | `256` | Open connections per client address; 0 disables it. |
| `max_header_bytes` | string | `"64KB"` | Largest request head, for example 64KB. |
| `max_headers` | integer | `100` | Most headers in a request. |
| `max_queued_requests` | integer | `2500` | Requests that may wait for a worker at once, every application's together: one more is answered 503. 0 for no limit. |
| `max_requests_per_connection` | integer | `0` | Requests served on one connection before it is closed; 0 for no limit. |
| `queue_timeout` | string | `"30s"` | The longest an application may ask for a request to wait for a worker. |
| `request_deadline` | string | `"10m"` | The longest an application may ask for a request to take to produce its response head. |
| `response_idle_timeout` | string | `"5m"` | The longest an application may ask for a worker to pause mid-response. |
| `spool_quota` | string |  | What stored uploads may hold at once across every application; no limit without it. |
| `websocket_max_message_size` | string | `"64MB"` | The largest WebSocket message an application may ask for, for example 64MB. |

(config-daemon-limits-http2)=
## `[limits.http2]`

The `[limits.http2]` table.

The same keys apply at `[listener.limits.http2]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `max_concurrent_streams` | integer | `128` | Concurrent streams per connection. |

(config-daemon-listener)=
## `[[listener]]`

A listener, one of the `[[listener]]` entries, in the daemon's own file.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `address` | string |  | The address, as IP:PORT, or a Unix socket as `unix:/absolute/path` or `unix:NAME`. A bare name, 1 to 29 characters of a to z, 0 to 9, `.`, `_` and `-` not starting with a dot, is a socket in the directory `l` of the daemon's runtime directory. A Unix socket's peers are `unix` in `trusted` and `h2c`. Every listener has an address or a `tunnel`, and not both. |
| `group` | string | the owner's group | The group of a Unix socket, as a name or a number: the group a front proxy's user is in, to let it connect. A daemon that is not root can set a group it belongs to. |
| `h2c` | array of strings | every client | On a listener without TLS, the clients that may speak HTTP/2 in cleartext (h2c), as addresses, ranges, loopback, private or, for the peers of a Unix socket, unix; every client when omitted, none when empty. The others are served HTTP/1.1. |
| `limits` | table, {ref}`[listener.limits] <config-daemon-listener-limits>` |  | The listener's own limits on its connections and on reading a request's head, each replacing the `[limits]` value for the connections it accepts. |
| `mode` | string | `"0660"` | The mode of a Unix socket, in octal. |
| `owner` | string | the service user, or the daemon's own user when it is not root | The user that owns a Unix socket, as a name or a number. Setting another user's needs a daemon running as root. |
| `proxy` | table, {ref}`[proxy] <config-daemon-proxy>` |  | The listener's own trusted proxies and header types, in place of the whole `[proxy]` table for the connections it accepts. An empty table trusts nothing. |
| `tls` | boolean or string or table, {ref}`[listener.tls] <config-daemon-listener-tls>` | `false` | Whether TLS is terminated on it, with the certificates of the virtual hosts it serves, chosen by SNI. In place of `true`, a certificate of the listener's own, as `"certs:NAME"`, an entry of the daemon's certificate store, or a `{ certificate, key }` table of PEM files: TLS is on, and that certificate is served to a connection no host with a certificate of its own claims. |
| `tunnel` | table, {ref}`[listener.tunnel] <config-daemon-listener-tunnel>` |  | In place of an address, a named Cloudflare Tunnel: the daemon runs the tunnel's agent and makes a Unix socket for its requests, which the agent's user alone connects to. Of the other keys a tunnel listener takes `limits` alone: what it trusts of its agent is fixed. |

(config-daemon-listener-limits)=
## `[listener.limits]`

A listener's `limits` table: the keys of `[limits]` that bound a connection and the reading of a request's head, each replacing the node's for the connections the listener accepts.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `header_read_timeout` | string | `header_read_timeout` in `[limits]` | Time allowed for a complete request head. |
| `http2` | table, {ref}`[limits.http2] <config-daemon-limits-http2>` |  | HTTP/2 settings. |
| `keep_alive_timeout` | string | `keep_alive_timeout` in `[limits]` | Idle time before a keep-alive connection is closed. |
| `keep_alive_timeout_proxy` | string | `keep_alive_timeout_proxy` in `[limits]` | The same for connections from trusted proxies. |
| `max_connections` | integer | `max_connections` in `[limits]` | Open connections on the listener. |
| `max_connections_per_client` | integer | `max_connections_per_client` in `[limits]` | Open connections per client address; 0 disables it. |
| `max_header_bytes` | string | `max_header_bytes` in `[limits]` | Largest request head, for example 64KB. |
| `max_headers` | integer | `max_headers` in `[limits]` | Most headers in a request. |
| `max_requests_per_connection` | integer | `max_requests_per_connection` in `[limits]` | Requests served on one connection before it is closed; 0 for no limit. |

(config-daemon-listener-tls)=
## `[listener.tls]`

A certificate chain and private key, as PEM files.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `certificate` | string | required | The certificate chain, leaf first. A relative path is taken from the file's directory. |
| `key` | string | required | The private key. A relative path is taken from the file's directory. |

(config-daemon-listener-tunnel)=
## `[listener.tunnel]`

The `tunnel` table of a `[[listener]]` in the daemon's file: a named Cloudflare Tunnel, whose agent the daemon runs and whose requests arrive on a Unix socket the daemon makes for it, in place of an address.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `args` | array of strings |  | Further arguments for the agent, passed after Muru's own, such as `["--protocol", "http2"]`. Each is a flag or the value of the flag before it. A flag Muru sets itself or keeps unset is refused: where the tunnel sends requests, its configuration file, its identity, its metrics address, its grace period and its updates are Muru's. |
| `command` | string | `"cloudflared"` | The agent's program: a name found on `PATH`, or an absolute path. |
| `name` | string | `"cloudflared"` | The tunnel listener's name, 1 to 24 lowercase letters, digits and hyphens starting with a letter, unique among the tunnel listeners. It names the listener in the access log, metrics, events and status, and its socket, `NAME.sock` in the directory `t` of the daemon's runtime directory. |
| `provider` | string | `"cloudflared"` | The agent that makes the tunnel. |
| `token` | table, {ref}`[listener.tunnel.token] <config-daemon-listener-tunnel-token>` | required | The tunnel's token, as a store declared in `[secrets.store]` and a key in it. The agent is given it in its environment, never on its command line. |

(config-daemon-listener-tunnel-token)=
## `[listener.tunnel.token]`

Which secret: a store declared in the daemon's file, and a key in it.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `key` | string | required | The key within the store. |
| `store` | string | required | The store's name. |

(config-daemon-logging)=
## `[logging]`

The `[logging]` table: how Python logging is set up in the workers.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `python` | table, {ref}`[logging.python] <config-daemon-logging-python>` |  | Python logging defaults. |

(config-daemon-logging-python)=
## `[logging.python]`

The `[logging.python]` table: what loggers without handlers of their own do, set before the application is imported.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `capture_warnings` | boolean | `false` | Whether warnings.warn goes through the py.warnings logger. |
| `format` | string | `standard`; `json` under `muructl serve --log-format json` | The format of the platform handler: standard, json, or a logging format string. |
| `level` | string | `"WARNING"` | The root logger's level. `DEBUG`: Everything. `INFO`: Informational messages and above. `WARNING`: Python's default: warnings and above. `ERROR`: Errors and above. `CRITICAL`: Only critical messages. |
| `loggers` | table of strings |  | Levels for named loggers. |
| `warnings` | array of strings |  | Warnings filters in the syntax of Python's -W option, `action:message:category:module:lineno`, applied in order with `warnings.filterwarnings` before the application is imported, so a later one takes precedence. |

(config-daemon-logs)=
## `[logs]`

The `[logs]` table of the daemon's file: how the daemon rotates the log files it and its processes write, which records the access log writes, and whether its standard streams carry the time.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `access_log` | string or array of strings | `"all"` | Which requests the access log writes: those that match one of these request filters at least, as one name or a list. `errors` is 4xx and 5xx responses but 404 and 499 (the client left before the response) and WebSockets that closed badly, `http-errors` every 4xx and 5xx response, `http-errors:5xx` those of one kind, `http-errors:404` those with one status, `slow` a request of a second or more, `slow:500ms` one of at least that time and `path:/api` a path and what is under it; `all` (the default) and `none` stand alone. Requests not written are still counted in the metrics and shown on the dashboard. |
| `access_log_exclude` | array of strings |  | The requests the access log leaves out: those that match one of these request filters, for example `path:/healthz`. |
| `access_log_format` | string | `"json"` | How the access log's records are written: `json` (the default), one object a line, or `combined`, the combined log format of Apache and nginx. |
| `access_log_query` | string | `"keep"` | What the access log's records keep of each request's query string, in the target and the internal redirects, in either format: `keep` (the default) writes it as it came, `mask` writes the values of secret parameters, such as `token` or `password`, as `***`, and `drop` writes the path alone. |
| `compress` | string | `"zstd"` | How archives are compressed: `zstd` (the default), `gzip` or `off`. |
| `every` | string | `"daily"` | Rotate by the clock: `off`, `hourly`, `daily` (the default) or `weekly`, at the period's start in UTC. |
| `keep` | integer | 14, or no limit when `max_age` is set | The most archives kept per log, the newest. An archive beyond them is removed, as is one older than `max_age`, whichever removes it first. 14 when neither `keep` nor `max_age` is set; with `max_age` alone, there is no limit by count. |
| `max_age` | string | archives are kept whatever their age | Remove an archive last written longer ago than this, as a duration such as `7d` or `36h`. The daemon checks after each rotation, when it starts and once an hour. |
| `on_overflow` | string | `"drop_oldest"` | What happens when a worker's output queue is full: `drop_oldest` (the default) drops its oldest lines to make room, and writes a line saying how many where they were; `block` makes that worker wait on its own output until there is room. |
| `output_queue` | string | `"1MB"` | How much of a worker's output, or the host's, may wait to be written, for example 1MB, at least 64KB. |
| `reopen_on_rename` | boolean | `true` | Notice that something has renamed a log file away, such as logrotate, and have its writer open it again by name, checking every few seconds, so no `postrotate` command is needed. |
| `rotate` | string | `"built-in"` | `built-in` (the default) or `external`, for logrotate. With `external` the daemon rotates and removes nothing, and `size`, `every`, `keep`, `max_age` and `compress` are refused. |
| `size` | string |  | Rotate a file that reaches this size, for example 100MB. |
| `timestamps` | boolean | `false` | Put the full UTC time in front of every line the daemon writes to standard output and standard error, as `--timestamps` does, for a supervisor that stamps nothing. Files always carry the time. |

(config-daemon-metrics)=
## `[metrics]`

The `[metrics]` table: where the daemon serves the Prometheus exposition, and what it measures for it.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `listen` | string |  | The address `/metrics` is served on, an internal one such as 127.0.0.1:9464; not served when omitted. |
| `request_cpu` | boolean | `true` | Whether the CPU time of each request on an application thread is measured, for the metrics, the access log and the records of requests. |

(config-daemon-overlay-webhook)=
## `[overlay_webhook]`

The `[overlay_webhook]` table: where the daemon takes signed requests from monitoring and alerting systems to activate and end the overlays that declare the external trigger.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `listen` | string | required | The address served, such as 0.0.0.0:9466. |
| `secret` | string |  | The key requests are signed with. |
| `secret_file` | string |  | A file holding the key, in place of `secret`. A relative path is taken from the file's directory. |

(config-daemon-places-name)=
## `[places.NAME]`

The table form of a place's binding.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `create` | string |  | Whether the directory is made when it is missing, in place of what the declaration says. `no`: Nothing is made, and a missing directory stops the start. `dir`: The directory alone is made; its parent must exist. `parents`: The directory and every missing directory above it are made. |
| `mode` | integer |  | The permissions of each directory that is made, as an octal number such as 0o750, in place of what the declaration says. |
| `path` | string | required | The directory: an absolute path, a relative path, or a place reference such as `media:reports`. |

(config-daemon-proxy)=
## `[proxy]`

The `[proxy]` table: which peers are trusted to speak for the client, and through which headers.

The same keys apply at `[listener.proxy]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `forwarded_headers` | string | `"keep"` | What becomes of the forwarding headers once applied. `keep`: The configured headers stay for the application, other forwarding headers are removed. `consume`: Every forwarding header is removed; the application sees only the resolved values. |
| `headers` | array of strings | `["forwarded", "x-forwarded-for", "x-forwarded-proto", "x-forwarded-host"]` | The header types applied from trusted peers: forwarded, x-forwarded-for, x-forwarded-proto, x-forwarded-host, x-forwarded-port, x-forwarded-prefix, x-real-ip, cf-connecting-ip and true-client-ip. The first four when omitted. |
| `recursive` | boolean | `true` | Walk a chain of addresses from the right past trusted proxies to the first untrusted one, rather than take the rightmost. |
| `trusted` | array of strings |  | Addresses, CIDR ranges, or the words loopback, private and unix: unix is the peers of Unix socket listeners, which loopback does not cover. Nothing is trusted when empty. |

(config-daemon-rate-limit-name)=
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
| `match` | table, {ref}`[rate_limit.NAME.match] <config-daemon-rate-limit-name-match>` |  | Which requests draw from the buckets; all of them without it. |
| `max_delay` | string | `"1s"` | The longest a request is held under `delay`. |
| `rate` | string | required | How fast a bucket fills, for example 2/s, 100/m or 1000/h. |

(config-daemon-rate-limit-name-match)=
## `[rate_limit.NAME.match]`

The requests a rate limit or route applies to.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of strings |  | Client classes. |

(config-daemon-request-filter)=
## `[[request_filter]]`

A `[[request_filter]]` table: a name for some requests, which the access log's lists, the lists of `muructl requests --follow` and other filters choose them by. A request matches when every key given holds, and a key with several entries holds when any of them does, except `all_of` and `none_of`. A filter only says which requests are seen, and changes nothing for them.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `all_of` | string or array of strings |  | Request filters that all have to match. |
| `any_of` | string or array of strings |  | Request filters, at least one of which has to match: names, `http-errors:STATUS`, `slow:DURATION` and `path:PATTERN`. |
| `app` | string or array of strings |  | The application the request is for, or a list of them. A key of a filter for the whole node alone. |
| `exact` | boolean | `false` | Whether each of `paths` covers that path alone, and not the paths under it. |
| `group` | string or array of strings |  | The worker group that served the request, or a list of them. |
| `match` | table, {ref}`[request_filter.match] <config-daemon-request-filter-match>` |  | The client classes, hosts and methods of the requests, each list any of its entries. |
| `name` | string | required | The filter's name: lowercase letters, digits and hyphens, up to 63 characters. `errors`, `http-errors`, `websocket-errors` and `slow` are Muru's own filters, and `all`, `none` and `path` are entries of a list, so no filter may have one of these names. |
| `none_of` | string or array of strings |  | Request filters none of which may match. |
| `paths` | array of strings |  | Path patterns, one of which covers the request's path: each a prefix on segment boundaries, in which `*` stands for exactly one segment, so `/healthz` covers `/healthz` and every path under it. A filter for every application compares the path the client sent; one that names an application, or that an application or a project defines, the path the application sees. |
| `reason` | string or array of strings |  | Muru's reason for a response it made itself, such as `queue_timeout`, or a list of them. |
| `slower_than` | string |  | The least total time, for example 500ms. The record of a WebSocket closing never matches, since its time is how long the socket was open. |
| `status` | integer or string or array of integers or strings |  | The response's status: a number such as 404, a range such as `500-503`, a class such as `4xx`, or a list of these. |
| `virtual_host` | string or array of strings |  | The virtual host that took the request, by its name in the configuration, or a list of them. A key of a filter for the whole node alone. |
| `websocket_close` | string or array of strings |  | How a WebSocket closed, on the record of it closing: `normal`, `going_away`, `idle_timeout`, `drained`, `abnormal`, `too_large`, `protocol_error`, `server_error` or `other`, or a list of them. |

(config-daemon-request-filter-match)=
## `[request_filter.match]`

The requests a worker group takes for its paths: every list given must name the request's class, host or method.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `client_class` | array of strings |  | Client classes. |
| `host` | array of strings |  | Hosts: a virtual host's name or a name it answers to, or under `muructl run` the name the request carries. |
| `method` | array of strings |  | Methods, compared in upper case. |

(config-daemon-secrets)=
## `[secrets]`

The `[secrets]` table of the daemon's file.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `default` | table, {ref}`[secrets.default] <config-daemon-secrets-default>` |  | Where a secret an application names is found when neither its table nor a flag binds it: a store and a key template. Without it, every secret an application names needs a binding. |
| `store` | table of tables, {ref}`[secrets.store.NAME] <config-daemon-secrets-store-name>` |  | Stores by name. |

(config-daemon-secrets-default)=
## `[secrets.default]`

The `[secrets.default]` table of the daemon's file: where a secret an application names is found when nothing binds it.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `key` | string | required | The key in the store, a template in which `${app:name}` is the application's name, `${secret:name}` the secret's and `$$` a `$`: `${app:name}/${secret:name}` is `shop/db_password`. It must hold `${secret:name}`. |
| `store` | string | required | The store, one of `[secrets.store.NAME]`. |

(config-daemon-secrets-store-name)=
## `[secrets.store.NAME]`

One `[secrets.store.NAME]` table.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `command` | array of strings |  | For an exec store, the command and arguments, with `${store:key}` where the key goes; `$$` is a `$`, and any other `$` is refused. |
| `kind` | string | `""` | `file`, `env` or `exec`. |
| `path` | string | `secrets/NAME` in the state directory | For a file store, the directory; the daemon's secrets directory under the store's name otherwise. A relative path is taken from the file's directory. |
| `timeout` | string | `"5s"` | For an exec store, how long the command may take. |

(config-daemon-shutdown)=
## `[shutdown]`

The `[shutdown]` table of the daemon's file: what SIGTERM and SIGINT mean to the daemon, and how a shutdown runs.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `budget` | string | `"8s"` | How long the whole shutdown may take, the delay, the drain, the workers and the edge together; what has not finished by then is killed. |
| `delay` | string | `"0s"` | How long the edge keeps accepting after the signal, closing each connection after its response so clients reconnect elsewhere, for example 5s. |
| `on_sigterm` | string | `shutdown` as a container's main process, else `detach` | `shutdown`, which drains and stops every release and the edge before the daemon exits, or `detach`, which leaves them serving for the next daemon; shutdown when the daemon is a container's main process, detach otherwise. |

(config-daemon-tools)=
## `[tools]`

The `[tools]` table of the daemon's file: uv, and how interpreters are installed.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `offline` | boolean | `false` | No network at all: nothing is downloaded, so a build installs only what the daemon's uv cache already holds. |
| `python_downloads` | string | `"automatic"` | Whether a Python the node lacks is downloaded for a release that requests it. `automatic`: Download a Python a release requests and the node lacks. `never`: Never download; a request the node cannot satisfy fails the release. |
| `python_install_dir` | string | `python` in the state directory | Where managed interpreters go; a shared read-only directory for several daemons. A relative path is taken from the file's directory. |
| `uv` | string |  | The uv to run, in place of the lookup order (`MURU_UV`, a uv beside muructl, uv on PATH). A relative path with a directory in it is taken from the file's directory; a name alone is looked up on PATH. |
| `uv_config` | string |  | A `uv.toml` passed to builds as their configuration file, for mirrors and TLS settings; the project's own `[tool.uv]` still applies. A relative path is taken from the file's directory. |
| `uv_version` | string |  | The uv versions accepted, as a specifier such as `>=0.9`; the daemon reports what an older one cannot do. |
| `wheel_dir` | string | `MURU_WHEEL_DIR`, when set | A local directory of wheels for the runtime library. A relative path is taken from the file's directory. |
