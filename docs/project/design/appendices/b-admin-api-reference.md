# Appendix B. Admin API reference

```{admonition} Design specification
:class: note

This page is part of the Muru design specification and describes intended
design, for contributors. The user documentation is authoritative for released
behavior. See the [specification index](index.md) for status and how the
specification is maintained.
```

gRPC service muru.admin.v1 on the admin socket, optionally over TCP with mTLS, plus a JSON gateway with the same operations. The worker protocol (muru.worker.v1) is internal and not part of this API.

**Conventions:** resource names such as apps/shop/releases/r42; resource_version for optimistic concurrency; a Watch for every List; idempotency keys, audit records and events for every mutation; gRPC status codes, and RFC 9457 problem+json on the gateway; roles read, deploy and admin; long-running work (release start, rollout, drain, backup) returns an operation that can be polled or watched.

**Resources** (Get, List, Watch, Create, Update and Delete unless noted)

| Resource | Gateway path | Notes |
| --- | --- | --- |
| Application | /v1/apps/{app} | defaults, reload, memory and timeout settings |
| Release | /v1/apps/{app}/releases/{release} | create starts it, immutable except scale and limits; ListReleases measures disk use when asked |
| WorkerGroup | /v1/apps/{app}/releases/{release}/groups/{group} | Get, List, Watch, Update of sizes and scaling |
| Worker | /v1/apps/{app}/releases/{release}/groups/{group}/workers/{worker} | read only |
| Schedule | /v1/apps/{app}/schedules/{schedule} | scheduled capacity |
| Rollout | /v1/apps/{app}/rollouts/{rollout} | create starts a rollout |
| Host | /v1/hosts/{host} | virtual hosts |
| Route | /v1/routes/{route} | matching, target, limits, error pages, uploads, redirects |
| TrafficPolicy | /v1/routes/{route}/traffic | Get and Update only |
| Upstream | /v1/upstreams/{upstream} | HTTP upstreams |
| EdgePool | /v1/edge/pools/{pool} | listeners and processes |
| Certificate | /v1/certificates/{cert} | the entries of the certificate store and the certificates hosts and listeners name by their files; ACME state later |
| EventSink | /v1/events/sinks/{sink} | webhook, OTLP, journald and file sinks |
| Overlay | /v1/overlays/{overlay} | with state: inactive, active, advisory or latched |
| ClientClass | /v1/client-classes/{class} | ordered rules |
| RateLimit | /v1/rate-limits/{limit} | buckets held in edge shared memory |

**Operations**

| RPC | Gateway | Purpose |
| --- | --- | --- |
| ApplyConfig | POST /v1/config:apply | apply files, with dry_run and prune, and hold, no_wait and retention for the releases added |
| ExportConfig | GET /v1/config:export | export desired state |
| DiffConfig | POST /v1/config:diff | compare submitted configuration |
| GetConfigSchema | GET /v1/config:schema | JSON Schema |
| GetEffectiveConfig | GET /v1/apps/{app}/releases/{release}:effective | merged settings with sources |
| Deploy | POST /v1/apps/{app}:deploy | create a release and apply the default strategy |
| PlanDeploy | POST /v1/apps/{app}:planDeploy | what that deploy would do, and what would refuse it, changing nothing; with `planned_source`, a digest, the plan of a snapshot not yet stored, made from the directory and reported under the stored tree's path (section 9.18); always with `caps_in_force`, the caps on what the release may ask for a request as GetApp gives them, beside `lowered` (section 4.6, issue 1255) |
| StoreSource | POST /v1/apps/{app}/sources | client-streaming: a header naming the application, the archive's digest and size, then the archive's bytes; answers with the stored source, or the one already held; with `check`, whether it is held and nothing more (section 8.9) |
| ListStoredSources | GET /v1/sources | the stored sources, of one application or all, with what each takes on disk and the releases using it |
| Rollback | POST /v1/apps/{app}:rollback | restore the previous traffic policy |
| CheckRelease | POST /v1/apps/{app}:check | validate in a throwaway host |
| PauseRollout, ResumeRollout, PromoteRollout, AbortRollout | POST /v1/apps/{app}/rollouts/{rollout}:pause, :resume, :promote, :abort | rollout control |
| DrainRelease | POST /v1/apps/{app}/releases/{release}:drain | drain with timeouts |
| RemoveRelease | DELETE /v1/apps/{app}/releases/{release} | remove one release, the protected ones of 9.1 refused, or say what it would free |
| RemoveApp | DELETE /v1/apps/{app} | drain what runs and remove the application and its releases, refused while a route sends it traffic, or say what would go |
| SetAppSettings | PATCH /v1/apps/{app}/settings | set and remove the application's own release settings, which the releases deployed after take (section 3.3, issue 899); creates the application; GetApp returns them, the secret bindings and the application's own client classes and request filters among them (issues 1244 and 1422), and with them `caps_in_force`, the caps in force on what the application's releases may ask for a request (section 4.6, issue 1255) |
| PruneReleases | POST /v1/apps/{app}/releases:prune | remove old releases by the rules of 9.1, of an application or of all, or list what would go |
| SetScale | POST /v1/apps/{app}/releases/{release}:scale | sizes, bounds, temporary floors |
| GetScaleStatus | GET /v1/apps/{app}/releases/{release}/scale | signals, decisions, churn |
| SetMaintenance | POST /v1/apps/{app}:maintenance | maintenance mode |
| RestartRelease, CancelRestart | POST /v1/apps/{app}/releases/{release}:restart, :cancelRestart | replace every worker of a release, or of one group, in turn under the group's `max_surge` and `max_unavailable`, returning at once or waiting; cancel leaves the workers not yet replaced (10.14) |
| RunCommand | POST /v1/apps/{app}/releases/{release}:exec | a declared command by name with its inputs (secret ones optionally as STORE/KEY), or a one-off command, run with the release (9.12), output streamed and the exit status last; with `detach`, started under its own log relay and answered with its run's id at once; `stop_timeout_ms` the grace after SIGTERM in place of the command's `stop_timeout` |
| ListCommands | GET /v1/apps/{app}/releases/{release}/commands | the release's declared commands, their inputs and each one's last run |
| ListCommandRuns | GET /v1/apps/{app}/runs | the runs the daemon keeps of the application's commands, or of one by `name`, those under way first (9.12) |
| GetCommandRun | GET /v1/runs/{run} | one run (9.12) |
| TailCommandRun | GET /v1/runs/{run}/output | a run's output from its own file, followed until it ends when asked (9.12) |
| StopCommandRun | POST /v1/runs/{run}:stop | stop a run under way, as at its timeout (9.12) |
| TailLogs | GET /v1/apps/{app}/releases/{release}/logs | stream logs |
| ReopenLogs | POST /v1/logs:reopen | reopen log files, optionally in workers |
| RotateLogs | POST /v1/logs:rotate | rotate named logs now on the policy in force; refused when rotation is external |
| PruneLogs | POST /v1/logs:prune | remove archives by count or age and, when asked, the logs and archives of releases and hosts that no longer exist, or list what would go |
| TruncateLogs | POST /v1/logs:truncate | cut live logs to their newest bytes at a line boundary, or say what that would free; a running daemon holds the files against rotation while it does |
| ListLogs | GET /v1/logs | each log with its size, archives and total, and whether its release or host still exists |
| SetSecret | PUT /v1/secrets | set the value of a key of a file store, named by store and key or by application and secret; the value is text, not empty and at most 65536 bytes; answers with the key as ListSecrets gives it, never the value; a store whose directory the daemon's user cannot write is refused (section 10.8, issues 1228 and 1253) |
| RemoveSecret | DELETE /v1/secrets | remove the value of a key named the same way; the key is checked as for a write |
| ListSecrets | GET /v1/secrets | the keys of a file store, or the secrets of an application, each with whether it has a value, when it was last set and the applications' secrets that reach it; never a value |
| ListCertificates | GET /v1/certificates | the store's directory, its entries and the certificates hosts and listeners name by their files, each with its names, issuer, chain, validity, kind and what uses it |
| PutCertificate | PUT /v1/certificates/{cert} | issue the entry for the names given, or store the chain and key given, checked to go together; `localhost` is refused; the edge is given the certificate when a host or listener names the entry |
| RemoveCertificate | DELETE /v1/certificates/{cert} | remove the entry, refused while a host or listener names it |
| ListCache | GET /v1/cache | what the daemon's re-creatable data takes and what uses each entry |
| PruneCache | POST /v1/cache:prune | remove runtime libraries of other versions, or of the version or tag named, and downloaded Pythons no release uses, leaving what is in use, or list what would go; with `uv`, also clean each uv cache once no build uses it, of the packages no kept release's lock names (`packages`) or whole (`all`), each among what was removed with how it was cleaned (section 8.2) |
| ClearCache | POST /v1/cache:clear | remove everything in the daemon's re-creatable data that is not in use, or list it |
| GetMetrics | GET /metrics | the Prometheus text exposition (11.1) |
| SetLogLevel | POST /v1/apps/{app}/releases/{release}:loglevel | time-limited logger levels |
| DumpStacks | POST /v1/.../workers/{worker}:stacks | Python stacks |
| NoteBundle | POST /v1/debug:bundle | say that a diagnostic bundle is being made, with what it is limited to and its window, which is recorded as the event debug.bundle (11.9); the collection is the command's own |
| WatchEvents | GET /v1/events (Server-Sent Events) | event stream from a sequence number; when events after it are past retention, an `events.past_retention` warning stands for them first (section 11.5) |
| GetStatus | GET /v1/status | daemon, edges, snapshot version, and where the daemon's state, run, log and cache directories and its configuration file are; the instance's `instance_id`, `name` and `hostname` (section 13.8); `caps`, the node's caps on what an application may ask for a request, the six keys each as a RequestCap with its `key`, `value`, `text` and `from`, the daemon's `[limits]` or built-in, and on a run's or a serve's admin socket the table, option or variable that set it (section 4.6, issues 1255 and 1262); `file_systems`, the file systems the directories written to are on, each once as a FileSystem with its `device`, `path`, `dirs`, `size_bytes`, `avail_bytes`, `inodes`, `inodes_avail` and `low`, asked when the call is made (section 11.11, issue 1258) A development run with a tunnel adds `tunnel` (section 13.17): `url`, `state`, `provider`, `access`, `open_paths`, `pid` and `restarts`, and never an entry link; `tunnels`, the named tunnels of a daemon's tunnel listeners or of a serve, each a TunnelBrief with its `name`, `socket` (`unix:` and the path), `state` (`waiting`, `starting`, `up`, `restarting` or `failed`), `provider`, `pid`, `restarts` and `detail`, and nothing of its token (section 13.18, issue 481). |
| ApplicationUrls | GET /v1/apps/{app}:urls | every URL the application can be reached at, best first, worked out from the routing: each route to it, on each virtual host the route belongs to, under each of the host's names but wildcards, on each listener the host uses; the default route (shortest path) first, a canonical name before the others, HTTPS before HTTP, ties by the listeners' and hosts' order; each with its scheme, name, port, path, route, host, listener, bound address, whether the name is canonical and how it was chosen (issue 815). A development run answers that it needs the daemon, since its URLs come from its registry record |
| ReloadDaemonConfig | POST /v1/daemon:reload | re-read the daemon configuration; answers with `notes`, the applications' own client classes and request filters it replaced or put back in force, and `warnings`, the names of classes and of filters in use that it left with no definition (sections 4.14 and 11.2, issues 1422, 1424 and 1425) |
| PlanReload | POST /v1/daemon:plan-reload | the `notes` and `warnings` a reload would answer with, for a file whose `[[client_class]]` rules have the names given and whose request filters and access log lists are those given, against what is in force; nothing is changed (issues 1424 and 1422) |
| ListRequestFilters | GET /v1/request-filters | the request filters in force and the lists that name them, for one application or all, with a warning for each name that nothing defines (section 11.2) |
| UpgradeDaemon | POST /v1/daemon:upgrade | re-exec and replace edges |
| RestartDaemon | POST /v1/daemon:restart | re-exec from the running binary, edges kept |
| RestartTunnel | POST /v1/tunnels/{name}:restart | start a tunnel listener's agent again: a new agent beside the running one, with the token as its store has it now, and the old one stopped once the new one is connected, within `timeout_ms` or 30 seconds; answered when the old agent has gone, with `name`, `pid`, `previous_pid`, `ready_ms`, `stopped_ms` and the tunnel as GetStatus gives it (section 13.18); the daemon's alone |
| Backup, Restore | POST /v1/daemon:backup, :restore | state store |
| ActivateOverlay, EndOverlay, PromoteOverlay | POST /v1/overlays/{overlay}:activate, :end, :promote | overlay control |
| PreviewOverlay | GET /v1/overlays/{overlay}:preview | effective changes if activated |
| TriggerOverlay | POST /v1/overlays/{overlay}:trigger (signed webhook) | external trigger from monitoring systems |
| ClassifyRequest | POST /v1/client-classes:test | classify a sample request |

**Detours** (section 10.12), on the admin socket only

| RPC | Gateway | Purpose |
| --- | --- | --- |
| OpenDetour | none | open a detour of an application on the run's Unix socket and hold it while the stream is open; the first message names the release, the application's host names and data directory, later ones carry traffic changes |
| ListDetours | none | the open detours, never a secret |
| SetDetourTraffic | none | preview, all, share=N or class=NAME, with until_unix_ms for a choice that goes back to preview then |
| PreviewRelease | none | mint one-time entry links to the preview of a release, a detour or any release the edge routes to, for the application's addresses, valid for valid_for_ms (a minute by default, at most an hour), and give the Muru-Preview header value, RELEASE.SECRET; new_secret changes the release's preview secret first; with no release named, the application's open detour or its one held release A development run answers it only for its tunnel (section 13.17): one entry link to the tunnel's address, with `app` and `release` the run's and no header, refused without a tunnel under `access = "link"` that is up, and with `host`, `name`, `all` or `new_secret`. |

Message shapes are defined in proto/muru/admin/v1 during phase 2, and an OpenAPI description of the JSON gateway is generated from them and published with the documentation. This appendix fixes the surface so that every capability in the spec is reachable.
