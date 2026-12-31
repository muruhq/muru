# Appendix C. Configuration reference

```{admonition} Design specification
:class: note

This page is part of the Muru design specification and describes intended
design, for contributors. The user documentation is authoritative for released
behavior. See the [specification index](index.md) for status and how the
specification is maintained.
```

This is the initial key list. The generated reference (section 18.3) becomes authoritative once muru-config exists. Sizes accept units (KB, MB, GB, or KiB, MiB, GiB, all powers of 1024 as mod_wsgi counts them, so 10MB is 10485760 bytes) and durations accept ms, s, m, h.

## C.1 File structure

| Table | Where | Holds |
| --- | --- | --- |
| `[daemon]` | daemon file | paths (state, run, logs), admin socket and TCP access, roles, budgets, offline mode, debug_exec (section 11.7), detours (section 9.13) |
| `[tools]` | daemon file | uv path and version constraints, its configuration file, interpreter downloads and install directory, offline mode and the wheel directory (section 8.4) |
| `[[edge.pool]]`, `[[listener]]` | daemon file | listeners, protocols, processes, threads |
| `[proxy]` | daemon or listener | trusted proxies and header types |
| `[metrics]` | daemon file | the internal address `/metrics` is served on (`listen`), none by default, and whether the CPU time of requests is measured (`request_cpu`), true by default |
| `[dashboard]` | daemon file | the loopback address the dashboard and JSON gateway are served on (`listen`), none by default |
| `[overlay_webhook]` | daemon file | the address of the overlays' signed webhook (`listen`) and its key (`secret` or `secret_file`), none by default |
| `[limits]` | global, host, application, route | the caps on a request's limits and timeouts, and the node's connection limits |
| `[logging.python]` | daemon file, application, release | Python logging defaults |
| `[logs]` | daemon file | log rotation for the node, the access log, the log relays' queues |
| `[shutdown]` | daemon file | what SIGTERM means (`on_sigterm`), the delay the edge keeps accepting for and the budget the whole shutdown fits (section 13.3) |
| `[events]`, `[[events.sink]]` | daemon file | how long events are kept, and the event sinks |
| `[host.NAME]` | application files | virtual hosts |
| `[[route]]` | application files | routes |
| `[upstream.NAME]` | application files | HTTP upstreams |
| `[app.NAME]` | application files | application defaults, reload, schedules |
| `[app.NAME.release.ID]` | application files | release definition |
| `[app.NAME.release.ID.mounts.NAME]` | application files | mounts |
| `[[app.NAME.release.ID.static]]` | application files, or `[[tool.muru.static]]` | the release's own directories of files (section 4.9) |
| `[app.NAME.release.ID.groups.NAME]` | application files | worker groups |
| `kind`, `description` | `instance.toml` in a named instance's directory, `CONFIG/instances/NAME/` | what the definition is (`daemon`) and a description of its own; the daemon's settings are its `muru.toml` beside it (section 13.8) |
| `[tool.muru]` | the application's pyproject.toml or muru.toml | application-shipped defaults |
| `[tool.muru.run]`, `[run]` | the application's pyproject.toml or muru.toml, and muru.local.toml | how `muructl run` serves the project (section 13.1): a key for each flag of the command that describes the serving, ignored by the daemon |
| `[tool.muru.commands.NAME]`, `[app.NAME.release.ID.commands.NAME]` | the application's pyproject.toml or muru.toml, or a release's table, which replaces the source's | commands the application declares (section 9.12) |
| `[tool.muru.build]`, `[build]` | the application's pyproject.toml or muru.toml, a release's table, and muru.local.toml (`when` only) | when and how the release's environment is built (section 8.2) |
| `[overlay.NAME]` | application files | overlays and triggers |
| `[[client_class]]` | daemon or application files; the serve file, muru.serve.toml and muru.local.toml | classification rules |
| `[[tool.muru.client_class]]`, `[[app.NAME.client_class]]` | the project; application files and muru.deploy.toml | one application's own classification rules (section 4.14) |
| `[[request_filter]]` | daemon or application files; the serve file, muru.serve.toml and muru.local.toml | request filters, which the access log's lists and the stream of requests name (section 11.2) |
| `[[tool.muru.request_filter]]`, `[[app.NAME.request_filter]]` | the project; application files and muru.deploy.toml | one application's own request filters (section 11.2) |
| `[rate_limit.NAME]` | daemon or application files | rate limits |

## C.2 Key settings

| Key | Scope | Default | Section |
| --- | --- | --- | --- |
| entrypoint, interface (auto, wsgi, asgi or grpc), factory, factory_phase | release, mount | interface detected, factory_phase worker | 6.8, 6.13 |
| reflection | release | false (gRPC server reflection for the registered services) | 6.13 |
| handoff | release, mount | none (`asgi` on a WSGI application, `wsgi` on an ASGI one: the interface its requests may be handed to) | 6.14 |
| source or image, python (a path, or a request in uv's syntax), runtime_source | release | none, none, image | 8.1 to 8.5 |
| build.when, build.extras, build.groups, build.source_builds, build.compile_bytecode | release, `[tool.muru.build]`, and `when` in muru.local.toml | auto, none, none, false, true | 8.2 |
| tools.uv, tools.uv_version, tools.uv_config, tools.python_downloads, tools.python_install_dir, tools.offline, tools.wheel_dir | daemon | the lookup order, the tested range, none, automatic, STATE/python, false, none | 8.4 |
| preload | release | auto (preload with the import check, falling back to per-worker imports) | 6.1, 6.2 |
| processes, threads, sync_threads | release, group, mount | 2, 8 for WSGI, 1 loop for ASGI | 6.4 |
| threads on a mount: a number for a pool of its own, or `{ reserved, max }` to borrow the shared pool's threads beyond the reserved ones | mount (WSGI, and a number on gRPC and on ASGI with handoff = 'wsgi') | the worker's shared pool | 6.7, 6.13, 6.14 |
| hooks | release | none | 6.3 |
| instrumentation (an ordered list of entries, each with module and settings) | release, `[[tool.muru.instrumentation]]`, and `[[instrumentation]]` in muru.toml and muru.local.toml, whose entries come first | none | 6.15 |
| kind, profile, command, cwd, bind, instances, readiness (path, timeout), stop_signal | release | workers, none, none, source, unix, 1, none and 60s, the profile's | 9.9 |
| paths, mounts, optional | group | none, all mounts, false | 7.1 |
| match.client_class | group, route | none (every class) | 4.14 |
| match.host, match.method | group | none (every host, every method) | 7.1 |
| path, internal, cgi_local_redirect, accel_redirect, concurrency, max_connections | mount (cgi_local_redirect and accel_redirect also on the release, for the default mount and as the mounts' default) | none (required except for a gRPC mount, which takes none), false, false, false, 1000, 1000 | 6.7, 4.10, 6.13 |
| path, dir (a path, `static:` or `media:`, each with an optional directory after the colon), index, fallback, cache, redirect_slash, case | static entry (`[[tool.muru.static]]` or `[[app.NAME.release.ID.static]]`) | none (path and dir required), index.html, none, none, true, strict | 4.9, 13.8 |
| scaling.mode, min_workers, max_workers, min_spare, max_spare, advisory | group | static, 1, required by spare and target, 1, max(3, 25% of max_workers), false | 7.2, 7.4 |
| scaling targets (slot_utilization in target mode; wait_p95 in spare and target mode) | group | 0.7, off | 7.2, 7.4 |
| scaling windows and budgets (scale_out_window, scale_in_window, hold_after_growth, reap_interval, idle_reap_after, min_lifetime, max_step_up, churn_budget) | group | 5s, 10m, 5m, 60s, 10m, max(15m, 30 x ready time), 4, 6 per hour | 7.4 |
| h2c (the clients that may speak HTTP/2 in cleartext) | listener | every client | 6.13 |
| grpc_web_origins (CORS for gRPC-Web) | release | none | 6.13 |
| budget.workers, budget.memory, budget.cpu | `[daemon]` | off | 7.4 |
| max_source_size (the largest source archive the daemon stores, and the largest tree one unpacks to) | `[daemon]` | 1GB | 8.9 |
| prune_cache (the daemon prunes stale runtime libraries and unused Pythons from its state directory at a start as another version of Muru and after releases are removed) | `[daemon]` | false | 13.8 |
| uv_cache.mode, uv_cache.max_size, uv_cache.max_age (how each uv cache the daemon builds with is bounded: `keep`, `prune` by what kept releases' locks name after releases are removed, or `per-build`; a whole clean over `max_size` of files only the cache holds, or when the last whole clean is older than `max_age`; the limits are refused with `per-build`) | `[daemon.uv_cache]` | keep, no limit, no limit | 8.2 |
| disk_warning (the room a file system the daemon writes to must have left, a share such as 10% or a size such as 1GB, under which `disk.low` is raised) | `[daemon]` | 10% | 11.11 |
| on_sigterm, delay, budget | `[shutdown]` | shutdown when the daemon is a container's main process and detach otherwise, 0s, 8s | 13.3 |
| min_workers = 0 (scale to zero), host_idle_timeout | group; host_idle_timeout in the release's own scaling table | none, off | 7.4 |
| priority (the order in which the node's budget admits scale-ups, highest first) | application | 0 | 7.4 |
| serving (the release that serves the application's traffic; the others an apply adds are held) | application | the last release in id order an apply adds, else the one that serves | 10.4 |
| loop (`asyncio` or `uvloop`) | application, release, group, `[serve]` | asyncio | 6.6 |
| switch_interval | application, release, group, `[serve]` | Python's own, 5ms | 6.4 |
| max_requests, max_lifetime | release, group | off, off | 7.7 |
| max_surge, max_unavailable (how many workers a group may run over and under its count while workers are swapped) | release, group | 1, 0 | 7.8 |
| memory.measure, soft_limit, soft_for, reclaim_first, hard_limit, check_interval, malloc_arena_max, allocator | group | uss, off, 2m, true, off, 5s, unset, system | 7.7 |
| memory.soft_limit, soft_for, hard_limit | managed server release, service | off, 2m, off | 7.7, 9.9, 9.17 |
| timeouts (soft_timeout, hard_timeout, hard_drain_grace, shutdown_timeout, websocket_drain_grace, exit_grace, loop_stall_timeout, gil_stall_timeout, start_timeout, idle_timeout) | release, group, except shutdown_timeout, websocket_drain_grace and exit_grace, which are the release's | off, off, 10s, 5s, 0s, 2s, 10s, 30s, 120s, 60s | 7.6 |
| timeouts (queue_timeout, request_deadline, body_idle_timeout, response_idle_timeout) | asked by a release and a requests rule; a group asks queue_timeout alone | 5s, 60s, 60s, 60s | 4.6 |
| response.flush, coalesce_min_bytes, coalesce_max_delay, first_block | release, route | coalesce, 16KiB, 10ms, immediate | 5.4 |
| max_body_size | asked by a release and a requests rule | 10MB | 4.6 |
| websocket_max_message_size | asked by a release and a requests rule | 1MB | 4.18 |
| limits (max_body_size, queue_timeout, request_deadline, body_idle_timeout, response_idle_timeout, websocket_max_message_size): caps on what is asked, and the values of a route with no application | `[limits]`, host, application (`[app.NAME.limits]`), route, `[serve.limits]` in the serve file, `[run.limits]` in muru.local.toml; `--max-body-size`, `--websocket-max-message-size`, `--timeout` | 100MB, 30s, 10m, 5m, 5m, 64MB | 4.6 |
| requests (paths, exact, match, and the keys a rule sets: max_body_size, timeouts, upload and its keys, compression, response_headers) | release, `[[tool.muru.requests]]` | none | 4.6 |
| rewrite (from, to, query, redirect, method) | release, `[[tool.muru.rewrite]]`; route | none | 4.23 |
| buffer_body, buffer_response | route and wider | off, on | 4.6 |
| chunked_body | requests rule, route to an application | reject | 4.6 |
| request_encoding | requests rule, route to an application | reject | 4.6 |
| max_header_bytes, max_headers, header_read_timeout | `[limits]`, a listener's `limits` | 64KiB, 100, 30s | 4.6 |
| upload, max_file_size, max_files, hash, precheck, spool_quota | route, and all but spool_quota a requests rule (spool_quota also in the daemon's [limits], for every application together, and `--spool-quota` of serve and run, 1GB) | off, unlimited, 100 (at most 500), [sha256], false, 10GB per application (none for the node) | 4.11 |
| static (directory or release_path), index, fallback, listing, case (strict by default), cache, follow_symlinks, stat_cache | route | none | 4.9 |
| sendfile_roots (paths, or `media:` with an optional directory), sendfile_header | release, mount, upstream | the media part, none | 4.9 |
| rate_limits | host, route | none | 4.15 |
| name | route | none | 9.10 |
| methods (deny, answer), mode | route | none, read_only, none | 4.15 |
| error_pages, error_override | global, host, application (release), route | built-in, off | 4.12 |
| maintenance (exempt_paths, exempt_addresses, bypass_cookie, retry_after) | release, host | none, none, none, 60s | 4.12 |
| accept_redirects_from, internal | route, mount | none, false | 4.10 |
| names, listeners, tls, canonical, https_redirect, use_canonical_name, canonical_redirect | host | none, all, none, none, false, false, false; the two redirects also take "temporary" (307, as true) or "permanent" (308) | 4.3 |
| access_log, access_log_exclude (lists of request filters) | `[logs]`, host, application, run table, serve table | all, none left out | 11.2 |
| access_log_format | `[logs]`, host | json | 11.2 |
| access_log_file | host | none (`access.log`) | 11.2 |
| traffic: split, sticky, hash_key, salt, sticky_grace, classes | route | 100% to newest ready release, off, cookie, per route, 10m, none | 9.4, 4.14 |
| retention of superseded releases | application | 30m | 9.1 |
| reload.mode, paths, include, exclude, respect_gitignore, debounce, poll | application | off, source, `**/*.py`, none, true, 300ms, false | 9.8 |
| schedules (name, start and end or cron and duration, timezone, group, min_workers, max_workers, warm_up, scale_in, freeze_deploys) | application, group | none | 7.5 |
| wsgi_multiprocess, wsgi_multithread | release | auto | 6.5 |
| logging.python level, format, request_id, capture_warnings, loggers, warnings | global (the daemon's `[logging.python]`, read when a host starts), application, release, merged key by key with `loggers` by name and `warnings` added, the more specific layer's last | WARNING (Python default), standard, false, false, none, none | 11.4 |
| rotate, size, every, keep, max_age, compress, reopen_on_rename (rotation of every log the node writes; an archive is named `NAME.YYYYMMDD-HHMMSS`, UTC, with `.zst` or `.gz`, and goes when beyond the newest `keep` or older than `max_age`; with rotate external the other five rotation keys are refused) | `[logs]` | rotate built-in (or external), size unset, every daily, keep 14 archives a log (no limit when max_age alone is set), max_age unset, compress zstd; reopen_on_rename true (checked every 5 s and at start, under the daemon) | 11.3 |
| keep, max_count (events older than `keep` are removed once a minute, and the oldest beyond `max_count` as each event is recorded; the newest is always kept, and what a sink has yet to deliver is kept past `keep`) | `[events]` | 7d, 100000 | 11.5 |
| on_overflow, output_queue (every release's log relay, a managed server instance's too) | `[logs]` | drop_oldest, 1MB | 11.3 |
| readiness, liveness (path, timeout, expect, required, interval, failures), checks | mount, release | none (built-in signals only) | 9.11 |
| compression (enabled, encodings, min_size, types, level) | global, host, requests rule, route | enabled, br zstd gzip, 1KB, text and JSON types, default | 4.17 |
| max_connections, max_connections_per_client, keep_alive_timeout, keep_alive_timeout_proxy, max_requests_per_connection, `http2.*` | `[limits]`, a listener's `limits` | see 4.18 | 4.18 |
| max_queued_requests (how many requests may wait for a worker at once; 0 for no limit) | `[limits]`, `[serve]`, `--max-queued-requests` (the whole edge); `[app.NAME.limits]` (the application); release, group (each worker group) | 2500, 500 for `[serve]`; none; none, the release's | 4.18 |
| high_water, min_idle_timeout, overload_reserve, `websocket.*` | listener, mount | see 4.18 | 4.18 |
| auth (app or upstream, path, timeout, copy_headers, cache) | route | none | 4.16 |
| upstream (route target), fallback.upstream, traffic.split upstream:NAME | route | none | 4.13 |
| addresses, protocol, tls (ca, server_name, verify), health (path, interval, timeout, unhealthy_after, healthy_after, eject_after, eject_for), trust_muru_headers, connect_timeout | upstream | required, http1, none, none (ejection after 3 failures for 30s), false, 5s | 4.13 |
| request_headers (remove, set), response_headers (remove, set, add) | host, route, overlay route; response_headers also a requests rule | none | 4.7 |
| user, group, umask, limits | application | daemon's user, none | 10.9 |
| data_dir, media_dir, uploads_dir | application | STATE/data/APP, media, uploads (relative ones in data_dir) | 13.8 |
| data_dir | `[tool.muru.run]`, muru.local.toml `[run]` | runs/NAME-HASH/data in the user state location | 13.8 |
| tunnel: { access: link or open; open_paths; command; args; provider }, the quick tunnel `--tunnel` starts, which the table never starts | `[tool.muru.run.tunnel]`, muru.local.toml `[run.tunnel]` | access link, command cloudflared, provider cloudflared, no open paths | 13.17 |
| data_dir, media_dir, uploads_dir, static_dir | `[tool.muru.serve]` (and `--data-dir` and the rest, `MURU_SERVE_DATA_DIR` and the rest) | none, media, uploads, staticfiles | 13.9 |
| places.NAME: a default (a place reference or a relative path in the source), or { default, create, mode }, or {} for none | `[tool.muru.places]` | none; create no, mode as the umask leaves it | 4.9 |
| places.NAME: a path or a place reference, or { path, create, mode }; a relative path is the project's with no `..`, and an absolute one is taken by muru.local.toml, the serve file, `--place` and `MURU_SERVE_PLACE_NAME` but not by the run and serve tables; the daemon's files take any path, a relative one from the file's directory | `[tool.muru.run.places]`, muru.local.toml `[places]`, `--place`; `[tool.muru.serve.places]`, the serve file's `[places]`, `MURU_SERVE_PLACE_NAME`, `--place`; `[app.NAME.places]`; the daemon's `[places]` | the declaration's default | 13.8 |
| env values with place = 'NAME' or 'NAME:SUBDIR' | wherever an env table is | none | 8.7 |
| env values with template = 'TEXT', where `${place:NAME}`, `${env:NAME}` and `${var:NAME}` are replaced and `$$` is a `$` | wherever an env table is | none | 8.7.1 |
| vars.NAME: a value, a template of `${place:NAME}`, `${var:NAME}` and `$$`, or { default }, or {} for none | `[tool.muru.vars]` | none | 8.7.3 |
| vars.NAME: a value, read as a declared one is | `[tool.muru.run.vars]`, muru.local.toml `[vars]`, `--var`; `[tool.muru.serve.vars]`, the serve file's `[vars]`, `MURU_SERVE_VAR_NAME`, `--var`; `[app.NAME.vars]`; the daemon's `[vars]` | the declared value | 13.8 |
| clean_env; pass_env: names and `PREFIX*` patterns | `[tool.muru.run]`, muru.local.toml `[run]`, `--clean-env`, `--no-clean-env`, `--pass-env`; `[tool.muru.serve]`, the serve file's `[serve]`, `MURU_SERVE_CLEAN_ENV`, `MURU_SERVE_PASS_ENV`, `--clean-env`, `--pass-env` | false; none | 8.7.4 |
| `[secrets.store.NAME]` (kind, path, command, timeout), env values with secret = { store, key } and optional as = 'file' | daemon, release | file store in the secrets directory | 10.8 |
| env values with secret = "NAME" and optional as = 'file' | project, its commands and services | none | 10.8 |
| `[secrets]` NAME = { env } or { file }; `--secret NAME=env:VARIABLE\|file:PATH`; `MURU_SERVE_SECRET_NAME` | muru.local.toml, muru.serve.toml, serve file; run and serve flags; serve's environment | the variable of the same name, or NAME_FILE | 10.8 |
| `[app.NAME.secrets]` NAME = { store, key }; `[secrets.default]` (store, key, a template of `${app:name}` and `${secret:name}`) | applied files and muru.deploy.toml; daemon file | no default | 10.8 |
| bytecode | release | redirect | 8.2 |
| commands.NAME: description, run (argv, each argument a template that takes `${input:NAME}`) or call (module:function), env (with `{ input = "NAME" }` as a value form), timeout, stop_timeout, exclusive; inputs.NAME: description, required, default, pattern, secret | release, `[tool.muru.commands]` | none; no timeout, stop_timeout 10s, not exclusive; inputs optional and not secret | 9.12 |

## C.3 Error statuses and reasons

| Status | Reasons |
| --- | --- |
| 400, 414, 431 | malformed, upload_malformed, uri_too_long, headers_too_large |
| 404 | no_route, internal_only, sendfile_missing, no_application |
| 408, 411, 413, 421, 426 | client_timeout, length_required, body_too_large, upload_too_large, too_many_files, misdirected, no_host, upgrade_not_allowed |
| 429 | rate_limited |
| 499 | client_gone (the client left before the response; logged and counted, never sent) |
| 500 | app_error, redirect_loop, sendfile_refused |
| 502 | worker_crashed, worker_stalled, worker_unavailable, upstream_failed |
| 503 | queue_full, queue_too_slow, queue_timeout, no_workers, cold_start_timeout, release_failed, draining, maintenance, read_only, auth_unavailable, edge_overloaded, mount_not_loaded, upstream_starting, upstream_down |
| 504 | deadline, soft_timeout, hard_timeout |
| 507 | upload_spool_full |
| 403, 405 | blocked (client class or rule), method_not_allowed |
| any | error_override (an application response the override replaced, with its own status) |
| 401, 403, 3xx | auth_denied (an authentication handler's own refusal or redirect, with its status) |

## C.4 Event types

| Category | Types (prefix dev.muru.) |
| --- | --- |
| Configuration | config.applied, config.apply_failed, route.changed, traffic_policy.changed, maintenance.changed |
| Releases | release.created, release.building, release.built, release.build_failed, release.loaded, release.state_changed, release.removed, release.retention, release.retention_failed, cache.pruned, cache.prune_failed, source.stored, source.removed, rollout.started, rollout.step, rollout.capacity, rollout.gate_failed, rollout.completed, rollout.rolled_back, deploy.freeze_overridden, release.idle, release.woken |
| Processes | host.started, host.exited, worker.started, worker.ready, worker.exited, worker.oom_killed, worker.recycled, worker.timeout_killed, worker.loop_stalled, worker.gil_stalled, worker.restarted, worker.swap_waiting, restart.started, restart.finished, host.events_dropped, server.started, server.ready, server.exited, server.failed, server.crash_looping, server.gave_up, server.unresponsive, server.memory_stopped, service.started, service.ready, service.exited, service.failed, service.not_ready, service.unresponsive, service.memory_stopped, service.crash_looping, service.gave_up, service.daemonized, service.stopped, service.killed, service.restart_stopped, service.adopted, service.changed, service.user_is_root, service.user_not_applied |
| Capacity | scaling.decision, scaling.denied_by_budget, churn_budget.exhausted, schedule.activated, schedule.expired, schedule.end_refused, schedule.over_budget |
| Platform | daemon.started, daemon.upgraded, daemon.restarted, edge.replaced, snapshot.applied, snapshot.rejected, certificate.renewed, certificate.issued, certificate.expiring, logs.reopened, logs.rotated, logs.truncated, logs.pruned, clock.unsynchronized, clock.synchronized, disk.low, disk.recovered, events.sink.failing, events.sink.recovered, events.sink.lost, events.past_retention (sent to a watcher, never stored) |
| Warnings | preload.unsafe_import, preload.fell_back, release.import_failed, memory.leak_suspected, upload_spool.full, upstream.unhealthy, upstream.unusable, output.dropping, output.held, output.failing, output.caught_up, output.relay_restarting |
| Overlays | overlay.activated, overlay.ended, overlay.skipped, overlay.would_activate, overlay.warming, overlay.promoted, overlay.end_refused |
| Clients | ratelimit.enforcing, client_class.list_reloaded, client_class.undefined, client_class.resolved, request_filter.undefined, request_filter.resolved |
| Dashboard | dashboard.login_issued |
| A tunnel | tunnel.started, tunnel.exited, tunnel.failed, tunnel.crash_looping, tunnel.gave_up, tunnel.stopped, tunnel.killed, tunnel.up, tunnel.down (section 13.17), and for a named tunnel tunnel.adopted as well, with tunnel.restarted and tunnel.restart_failed for a restart of a daemon's agent by hand, a daemon's under the subject `tunnel NAME` (section 13.18) |
| Commands | command.started, command.finished, command.failed |
| Detours | detour.opened, detour.traffic, detour.closed |
| Debugging | request.soft_timeout, request.past_deadline, debug.profile, debug.trace, debug.memory, debug.exec, debug.bundle, debug.breakpoint, debug.breakpoint_expired, debug.attached, debug.detached |
