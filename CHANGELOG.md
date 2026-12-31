# Changelog

All notable changes to Muru are recorded here. The file is assembled from
fragments in `changelog.d/` by towncrier when a release is prepared; do not
edit the released sections by hand.

Muru follows semantic versioning. Before 1.0, minor versions may contain
breaking changes, which are listed under each release.

<!-- towncrier release notes start -->

## 0.1.0a50 (2026-12-31)

### Added

- Added the `loop` setting, `asyncio` or `uvloop`, which chooses the event loop
  that ASGI and gRPC applications run on, for an application or for one of its
  worker groups, with `--loop` on `muructl run`, `serve`, `deploy` and `app set`.
  The project adds uvloop to its own dependencies, and a release that asks for it
  and cannot import it fails with a message that says so. ([#1446](https://github.com/muruhq/muru/issues/1446))
- Added `max_queued_requests`, which limits how many requests may wait for a
  worker at once in the whole edge (2500 unless set, 500 under `muructl serve`),
  an application or a worker group: one more is answered 503 `queue_full` at
  once, so an overload can no longer fill the memory of the edge. `muructl status`
  shows the limit, and the metrics `muru_queue_limit` and
  `muru_queue_refused_total` have it and what it refused. ([#1509](https://github.com/muruhq/muru/issues/1509))

### Changed

- Reduced the CPU time a WSGI worker uses to pass a request between its threads,
  so that applications with very quick handlers serve more requests a second when
  the machine is at its limit. ([#1486](https://github.com/muruhq/muru/issues/1486))
- Changed `gil_wait_ms` and `gil_waits` in the access log, and
  `muru_request_gil_wait_seconds`, to count an ASGI request's wait for the GIL only
  as it starts. Its waits to run again are in `loop_held_ms` and
  `muru_request_loop_held_seconds`. ([#1488](https://github.com/muruhq/muru/issues/1488))
- Reduced the CPU time the edge and the workers use to pass a request between
  them, so that applications with very quick handlers serve more requests a second
  when the machine is at its limit. ([#1499](https://github.com/muruhq/muru/issues/1499))
- Reduced the CPU time the edge uses to count each request in its metrics. ([#1500](https://github.com/muruhq/muru/issues/1500))
- Reduced the memory the edge allocates and copies for each request, which lowers
  the CPU time it uses, most of all for requests with many headers. ([#1501](https://github.com/muruhq/muru/issues/1501))
- Reduced the CPU time a worker uses to start an ASGI request, most of all with
  asyncio's event loop and on free-threaded Python. Applications with quick
  handlers serve more requests a second, and a busy worker has fewer threads. ([#1503](https://github.com/muruhq/muru/issues/1503))
- Built the `muructl` wheels with profile-guided optimization, trained on the
  kinds of requests a busy site has. The edge uses up to a quarter less CPU time
  for a small request. ([#1504](https://github.com/muruhq/muru/issues/1504))
- Changed the reason of a request answered 503 because it waited for a worker for
  the whole queue timeout from `queue_full` to `queue_timeout`; `queue_full` is now
  a request refused because too many were waiting already. An alert, filter or
  error page that names `queue_full` may need all three. ([#1509](https://github.com/muruhq/muru/issues/1509))
- Changed how long a request waits for a worker in an overload: while none has
  had one within a tenth of `queue_timeout` for half of it, a request may wait a
  fifth of `queue_timeout`, 1 second by default where it was 5, and one that would
  not be reached in time is refused at once, both with 503 `queue_too_slow`. A
  service whose clients are content to wait longer than that needs a longer
  `queue_timeout`. ([#1509](https://github.com/muruhq/muru/issues/1509))
- A request whose client leaves before the response has begun now has a line in
  the access log and is counted in `muru_requests_total`, with the status 499 and
  the reason `client_gone`. It is not an error: no error rate counts it, and
  `access_log = "errors"` leaves it out. ([#1511](https://github.com/muruhq/muru/issues/1511))

### Fixed

- Fixed `max_header_bytes` for limits under 8KB, with which a request head of up
  to 8KB was accepted. A request head is now refused with a 431 from one byte
  over the limit, whatever the limit is. ([#1470](https://github.com/muruhq/muru/issues/1470))
- Fixed the message with which `muructl apply` refuses a release that already
  exists with different settings, which could leave out what differed or be empty.
  It now names each setting that differs, with the worker group or the mount it
  belongs to. ([#1480](https://github.com/muruhq/muru/issues/1480))
- Fixed a worker with an event loop going silent while a call into C kept the GIL,
  if word for a waiting ASGI request arrived meanwhile: `muructl requests` now goes
  on saying which request holds the GIL. ([#1488](https://github.com/muruhq/muru/issues/1488))
- Fixed an ASGI application losing the next message sent to it, such as one on a
  WebSocket, after a `receive()` that timed out or was cancelled. ([#1489](https://github.com/muruhq/muru/issues/1489))
- Fixed the runtime library failing to load on Linux systems with glibc 2.28 or
  2.29, such as RHEL 8, with `undefined symbol: gettid`. ([#1506](https://github.com/muruhq/muru/issues/1506))
- Fixed a worker being sent more requests than it has places for when clients
  left before their responses: the place of an abandoned request is now free once
  the worker has finished with it, and a request whose client left before the
  application started on it is never started. In an overload, abandoned requests
  no longer run in place of those whose clients are still waiting, and the queue
  timeout applies. ([#1510](https://github.com/muruhq/muru/issues/1510))
- Fixed an application not being told that its client had left while a response
  was being streamed, so that an endless one, such as an event stream, kept its
  place in the worker for good: an ASGI application now receives
  `http.disconnect`, and a WSGI application's iteration stops and its `close()` is
  called. ([#1512](https://github.com/muruhq/muru/issues/1512))
- Fixed an address of an HTTP upstream never being tried again after it was set
  aside for failures, when the client of its trial request left before the
  upstream answered. ([#1513](https://github.com/muruhq/muru/issues/1513))

### Documentation

- Measured the servers on the Performance pages again, on a Linux machine, and
  rewrote the pages to show where the design of each server meets its limits
  rather than which is fastest. Performance is now a short page, which starts
  from one worker of each server and then has each as it would be deployed for
  HTTPS. The pages under it are on throughput, proxies and TLS, workers and load
  balancing, WSGI and ASGI under load, free threading, and benchmarking your own
  application, and take the place of the WSGI vs ASGI and Free threading pages.
  A Scaling model page has an experimental calculator, which estimates how many
  requests a second Muru could answer with your application, workers and cores,
  and shows where a request's time goes. ([#1495](https://github.com/muruhq/muru/issues/1495))
- Corrected the requests a second on the performance pages, which had counted the
  requests still unanswered when a measurement ended: handlers that take
  milliseconds, on one worker, come out up to 9% lower. ([#1516](https://github.com/muruhq/muru/issues/1516))
- Added a performance page on overload: what becomes of the requests, and of the
  server, when Muru, gunicorn, uvicorn and Granian are sent half as many requests
  again as they can serve, or a burst, and what to set in Muru.


## 0.1.0a49 (2026-12-25)

### Added

- Added each request's phase, application thread, wait for a worker, status,
  time to the response head, bytes sent, mount and route to
  `muructl requests --list` and to the requests in flight of `WatchRequests`,
  and the time of the last message each way to `muructl websockets --list`.
  Added `--detail` to both, for what only the worker knows, such as whether the
  application is waiting for the client. ([#510](https://github.com/muruhq/muru/issues/510))
- Added `--type`, `--app`, `--level` and `--since` to `muructl events`, and gave
  events about workers, requests and restarts their details as fields, `data`,
  in its `--json` output and in webhook deliveries: which worker, its pid, why,
  how it exited, how long it ran and how many requests it served among them. ([#511](https://github.com/muruhq/muru/issues/511))
- Added the `switch_interval` setting for applications and worker groups, and
  `--switch-interval` to `muructl run`, `serve`, `deploy` and `app set`: Python's
  GIL switch interval, for workers whose threads both compute and make short
  waits. An interval the application's own code sets holds over it. ([#533](https://github.com/muruhq/muru/issues/533))
- Added the history the dashboard's charts draw to the admin API: `GetHistory`
  answers with the points of the last hour at one second or of the last day at
  one minute, each value under its name, and `WatchHistory` streams each new
  point. A development run records the history without a dashboard, as
  `muructl serve` now does, and `muructl debug bundle` writes the history of
  its window as `figures/history.json`. ([#560](https://github.com/muruhq/muru/issues/560))
- Added a stream of the requests as they finish to the admin API:
  `WatchRequests` sends a batch about every quarter of a second, each request
  a typed record with the fields of the access log's JSON line, whether or not
  the access log is written. It filters by application, release, worker group
  and virtual host, samples with `one_in` and `max_per_second` and says how
  many requests there were, and tells a reader that fell behind how many
  records it missed instead of holding up the edge. `muructl requests --follow`
  prints the stream, with `--json` for one object a line. ([#1407](https://github.com/muruhq/muru/issues/1407))
- Added `thread` to the access log's JSON line: the application thread of the
  worker that ran the request, by its number among the worker's threads, and
  null for a request that ran on an event loop alone or that Muru answered
  itself. ([#1408](https://github.com/muruhq/muru/issues/1408))
- Added request filters. A `[[request_filter]]` table gives a name to some
  requests by their path, host, method, client class, application, virtual host,
  worker group, status, time, reason or WebSocket close, or by other filters.
  The operator, one application's table, `muru.local.toml`, `muru.serve.toml` and
  a project (`[[tool.muru.request_filter]]`) can each define them, and `errors`,
  `http-errors`, `websocket-errors` and `slow` are Muru's own.
  `muructl requests --follow` takes lists of them as `--any-of`, `--all-of` and
  `--none-of`, applied on the server and before sampling, and `--mark` says which
  each request matches. `--for` and `--count` end the command by itself, and
  `muructl filters` shows what is defined and what names it.
  `WatchRequests` of the admin API also tells of the requests in flight when it
  is asked with `in_flight_limit`: what is new, what changed and what left since
  the batch before. ([#1422](https://github.com/muruhq/muru/issues/1422))
- Added `--strict` to `muructl deploy --dry-run`, `muructl apply --dry-run`
  and `muructl daemon config check`, which makes any warning exit with 1, as
  an error does, so that a script or a pipeline can stop at one. The last
  line says when `--strict` alone is why. `muructl daemon config check` now
  gives what it warns of as `warnings` in its `--json` answer. ([#1423](https://github.com/muruhq/muru/issues/1423))
- `muructl daemon reload` and `muructl apply` now say which applications'
  client classes a node-wide class replaced, or put back in force by being
  taken away, and `muructl daemon config check` and `muructl apply --dry-run`
  say it before the change. An apply no longer refuses to remove a node-wide
  class that a worker group names when the application defines it too. ([#1424](https://github.com/muruhq/muru/issues/1424))
- Added the events `client_class.undefined` and `client_class.resolved`, for a
  release that takes requests and names a client class nothing defines.
  `muructl release show` lists such a class as not defined, and a reload or an
  apply that takes a class away warns of each release it leaves so. ([#1425](https://github.com/muruhq/muru/issues/1425))
- Added the request filter entry `http-errors:STATUS`, wherever a list of
  filters is taken. It matches the responses with a status of one class,
  `http-errors:4xx` or `http-errors:5xx`, or with one status, such as
  `http-errors:404`. ([#1438](https://github.com/muruhq/muru/issues/1438))
- Added `keep` and `keep_per_second` to `WatchRequests`, and `--keep` and
  `--keep-per-second` to `muructl requests --follow`: the requests that match
  the list are sent beside a sample of the others, with a limit and a count of
  their own. ([#1439](https://github.com/muruhq/muru/issues/1439))
- Added to `muructl requests --list` and to the requests in flight of
  `WatchRequests` how far a request without a response has got in its worker,
  such as waiting for the GIL or for the event loop, how long it was at each
  step before that, and the CPU time its application thread has used for it,
  which is read again every second. ([#1451](https://github.com/muruhq/muru/issues/1451))
- Added the process ID of the worker that has or had a request, beside its
  index, to `muructl requests`, `muructl debug request`, `WatchRequests` and
  the access log's JSON lines, so that requests of a worker and of the one
  that replaced it can be told apart. ([#1452](https://github.com/muruhq/muru/issues/1452))
- Added the CPU time each request used on its application thread, as `cpu_ms`
  on the access log's JSON lines, `muructl debug request` and
  `WatchRequests`, and in the metrics as `muru_request_cpu_seconds` and, for
  each worker, `muru_worker_request_cpu_seconds_total`.
  `request_cpu = false`, in the daemon's `[metrics]` table and in the tables of
  `muructl run` and `muructl serve`, and `--no-request-cpu` turn it off. ([#1453](https://github.com/muruhq/muru/issues/1453))
- Added metrics that add up time as it passes:
  `muru_worker_threads_held_seconds_total` for the time requests hold a
  worker's application threads and `muru_queue_waiting_seconds_total` for the
  time requests wait for a slot. `muru_request_oldest_seconds` has the age of
  the oldest request queued and running in each group, for an alert on one
  that is stuck. ([#1454](https://github.com/muruhq/muru/issues/1454))

### Changed

- Renamed the `STATE` column of `muructl requests --list` to `PHASE`, which says
  whether a request is queued, waiting for its response head or sending its body. ([#510](https://github.com/muruhq/muru/issues/510))
- The "GIL bound" diagnosis now compares the wait for the GIL with the workers'
  switch interval, in place of a fixed 10 ms. ([#533](https://github.com/muruhq/muru/issues/533))
- The histograms of a worker's GIL waits, event loop lag, handoff waits and
  garbage collection pauses, and of the edge's loop lag, have buckets at 0.25,
  2.5, 25, 250 and 2500 ms too, so that they match those of the request metrics. ([#1406](https://github.com/muruhq/muru/issues/1406))
- Changed what `access_log` and `access_log_exclude` take, in every table,
  option and `MURU_SERVE_` variable: each is now a list of request filters, such
  as `["errors", "slow:500ms"]` and `["path:/healthz"]`. `on` is `all`, `off` is
  `none`, a path is a segment pattern with `path:` before it, and `slow`,
  `--slow` and `MURU_SERVE_SLOW` are gone. `access_log = "errors"` is still
  valid and no longer writes the slow requests: `["errors", "slow"]` does.
  `muructl requests --list` shows as much of a query string as
  `access_log_query` keeps in the access log. ([#1422](https://github.com/muruhq/muru/issues/1422))
- Changed the request filter `errors` to leave out 404 responses, so
  `access_log = "errors"` no longer writes them. `["errors", "http-errors:404"]`
  has them as well, and `http-errors` still matches every 4xx and 5xx response. ([#1442](https://github.com/muruhq/muru/issues/1442))
- Replaced the `levels` list of an `[[events.sink]]` entry with `level`, which
  delivers events of that level and the more serious ones, as `--level` of
  `muructl events` shows them. A file that has `levels` is refused:
  `levels = ["warning", "error"]` becomes `level = "warning"`. ([#1448](https://github.com/muruhq/muru/issues/1448))
- `muru_request_duration_seconds` and `muru_request_phase_seconds` have
  buckets at 30, 60, 120 and 300 seconds after the one at 10, as do
  `muru_request_wait_seconds` and `muru_request_cpu_seconds`. A percentile
  above 10 seconds is now a figure on the dashboard, in a rollout's gates, in
  named conditions and in what is said of a group's queue. ([#1455](https://github.com/muruhq/muru/issues/1455))

### Removed

- Removed `muructl logging access`, with the admin API's `OverrideAccessLog`,
  the events `access_log.changed` and `access_log.reverted` and the MCP tool
  `access_log`. `muructl requests --follow` with `--any-of`, `--none-of` and
  `--for` shows the requests asked for without changing the log. ([#1422](https://github.com/muruhq/muru/issues/1422))

### Fixed

- Fixed the metrics history sometimes giving two points for one second and
  none for the next, when a reading was taken late. ([#1389](https://github.com/muruhq/muru/issues/1389))
- Fixed following a log that is written fast, as `muructl logs --access
  --follow` and `TailLogs` do: the daemon no longer falls further and further
  behind while holding a core and growing by gigabytes. A follower more than
  16 MiB behind the end of the file now moves to its last lines and says how
  many bytes it skipped, in `skipped_bytes` of a `LogLine` with no line, which
  `muructl logs` prints on standard error. ([#1413](https://github.com/muruhq/muru/issues/1413))
- Fixed `muructl deploy --dry-run` leaving out warnings the deploy gives: a
  limit that a cap lowers and a place that a snapshot leaves out were listed
  among the plan's other lines, and applied files that declare the
  application and do not have the release were not mentioned. ([#1426](https://github.com/muruhq/muru/issues/1426))
- Fixed `muructl apply`, its `--dry-run` and `muructl deployment diff` saying
  nothing of a limit that a release they add asks for and a cap lowers: it is
  a warning, as in `muructl deploy`. A deploy's dry run now counts the caps
  that `muru.deploy.toml` changes, where it held the release to the ones
  before. ([#1428](https://github.com/muruhq/muru/issues/1428))
- Fixed `muructl doctor store` reporting a fault for a client class, a rate
  limit or a condition that the daemon's file or a project defines. ([#1433](https://github.com/muruhq/muru/issues/1433))
- Fixed `muructl requests --follow` and `WatchRequests` losing the requests of a
  busy server, without counting them, when a quarter of a second of them came to
  more than 4 MiB. A batch is now sent as soon as it is full. ([#1435](https://github.com/muruhq/muru/issues/1435))
- A rotated log's `.zst` or `.gz` archive appears under that name only once it is
  complete. It was there while it was still being written, so a reader could take
  a truncated file. ([#1436](https://github.com/muruhq/muru/issues/1436))
- Fixed `muructl release show` and `muructl processes` leaving out a worker
  that is being replaced or scaled in while it finishes its requests. ([#1452](https://github.com/muruhq/muru/issues/1452))
- A request handed from ASGI to WSGI that ends just as its soft timeout is
  reached no longer leaves the timeout to the next request on its thread. ([#1456](https://github.com/muruhq/muru/issues/1456))

### Security

- A compressed log archive keeps the log's mode and owner. It took the daemon's,
  so the archive of a log that others could not read could be readable by them. ([#1444](https://github.com/muruhq/muru/issues/1444))


## 0.1.0a48 (2026-12-17)

### Changed

- The edge holds less memory for each connection: about 37 KB for an open event stream or other streaming response, where it held 57 KB, and about 26 KB for an idle keep-alive connection, where it held 39 KB. ([#1359](https://github.com/muruhq/muru/issues/1359))
- The scaling setting `queue_wait_p95` became `wait_p95`, and works in spare mode as well as target mode. It limits how long requests wait in the edge's queue and how long they wait for a worker's event loop, and a group where more than 5 percent of the requests over the scale-in window waited longer does not scale in. ([#1364](https://github.com/muruhq/muru/issues/1364))
- The edge closes a connection to a worker that has been idle for a minute, keeping four idle to each worker, so the open files and buffers a burst of requests or event streams took, in the edge and in the workers, are given back when it has passed. They were kept for as long as the worker lived. ([#1369](https://github.com/muruhq/muru/issues/1369))
- The advice for requests held up behind computing on an ASGI event loop, in `muructl scale status`, scaling decisions and the toolbar, became more processes, or moving the requests that compute off the loop. It no longer suggested a lower `concurrency` first, which measured better at some loads and worse at others. ([#1378](https://github.com/muruhq/muru/issues/1378))
- `muru_capacity_utilization` counted the share of a core the workers of a group with an event loop use as well as their slots, so that an external autoscaler grows an ASGI application whose requests compute. ([#1381](https://github.com/muruhq/muru/issues/1381))
- Names that had UK spellings now have US ones, with no alias for the old name: the metric `muru_capacity_utilisation` became `muru_capacity_utilization`, the value `capacity_utilisation` that a `when` condition reads became `capacity_utilization`, and the events `service.daemonised`, `server.daemonised`, `tunnel.daemonised`, `clock.synchronised` and `clock.unsynchronised` became `service.daemonized`, `server.daemonized`, `tunnel.daemonized`, `clock.synchronized` and `clock.unsynchronized`. A dashboard, alert, autoscaler or condition that names one of them has to be changed to the new name. ([#1385](https://github.com/muruhq/muru/issues/1385))

### Fixed

- A listener's backlog is now the longest the system allows (`net.core.somaxconn` on Linux) in place of 128, on TCP and Unix socket listeners. A proxy that opened a connection to a Unix socket listener for each request could have connections refused at once when 128 were waiting. ([#1355](https://github.com/muruhq/muru/issues/1355))
- The edge no longer exits when it cannot accept a connection, which running out of open files caused, dropping every connection it held: it logs a warning, counts the failure in `muru_accept_failures_total` and goes on serving, as every other listener of Muru's now does. `muructl daemon run`, `muructl serve` and `muructl run` raise their soft limit on open files to the hard limit when they start, to at most 1,048,576, so a login shell's or a container's 1024 no longer caps the connections served. ([#1356](https://github.com/muruhq/muru/issues/1356))
- Idle event streams and WebSockets no longer count as load when the edge chooses an ASGI worker: a request goes to the worker with the fewest other requests on its event loop, and of workers level on those to the one holding the fewest open connections. A worker that replaced another among workers holding many streams was sent every new request until it held as many. ([#1362](https://github.com/muruhq/muru/issues/1362))
- The autoscaler grew an ASGI group whose requests compute on its event loops: in spare and target mode from the CPU its workers use, and from `wait_p95` when it is set. One request in flight no longer added a second worker in spare mode, and idle WebSockets and event streams, counted in the new `muru_slots_held_open` metric, no longer counted as load. ([#1364](https://github.com/muruhq/muru/issues/1364))
- Under `muructl serve --log-format json`, a line from the instance's own logger carries the pod's fields as every other line does, and has no time in front of the JSON object when standard output is a file. ([#1372](https://github.com/muruhq/muru/issues/1372))
- `muru_slots_busy` for the `loop` side and the slots the dashboard shows now count the requests a WSGI view handed to an event loop that was already full, so a loop holding 8 with a `concurrency` of 3 reads 8 of 3 and no longer 3 of 3. Handoffs are still not held to `concurrency`, which the handoff guide now says, and for an application with `handoff = "asgi"` the edge prefers a worker whose event loop has room. ([#1376](https://github.com/muruhq/muru/issues/1376))
- A request a WSGI view handed to an ASGI application now has its wait for the event loop measured: it is the request's `loop` phase and `loop_ms`, and the worker counts the request in `muru_worker_loop_waiting` until its task starts. The wait was counted as the application's own time, so the loop wait and the diagnosis of requests waiting on the event loop did not see handed requests. ([#1377](https://github.com/muruhq/muru/issues/1377))
- The autoscaler grew a group with an event loop before WebSockets and event streams took all of its slots, in spare and target mode, and kept the workers those connections needed. ([#1384](https://github.com/muruhq/muru/issues/1384))

### Documentation

- Rewrote the Performance page with every server given the same work and sent
  requests as short visits, not over connections kept open for the whole run.
  Added sections on not benchmarking `muructl run`, on how clients connect, on
  idle connections, on each server behind nginx and on TLS. ([#1353](https://github.com/muruhq/muru/issues/1353))
- The nginx example in the guide to running behind a proxy keeps connections to the Unix socket open, with an `upstream` block and `keepalive`, passes WebSocket upgrades, and says how nginx's idle timeout for an upstream and Muru's `keep_alive_timeout_proxy` must relate. ([#1354](https://github.com/muruhq/muru/issues/1354))
- Added measurements to the WSGI vs ASGI page of CPU views beside long-lived
  event streams, served five ways, of how many requests an ASGI worker takes
  at each `concurrency`, and of how many streams a worker holds and what each
  costs. The page's comparison of servers running a blocking handler on a
  pool of threads was measured again with short visits. ([#1357](https://github.com/muruhq/muru/issues/1357))
- Added a Free threading page, which measures what the free-threaded build of
  Python changes for web applications and says when to use it and how to set
  `processes` and `threads` on it. ([#1365](https://github.com/muruhq/muru/issues/1365))
- Measured again what an open event stream costs, for the WSGI vs ASGI page: about 37 KB of memory in the edge, which was 56 KB before its connections to the workers took smaller buffers, and 32 KB in its worker. ([#1371](https://github.com/muruhq/muru/issues/1371))


## 0.1.0a47 (2026-12-13)

### Added

- Added Unix socket listeners, for a front proxy on the same machine: `address = "unix:/absolute/path"`, or `unix:NAME` for a socket in the directory `l` of the daemon's runtime directory, with `owner`, `group` and `mode` beside it. The socket is kept across a daemon restart, an upgrade and an edge replacement, and is named `unix:` and its whole path wherever a listener is named. `unix` in `trusted` became the peers of Unix socket listeners alone, which `loopback` does not cover. `muructl serve --listen unix:/PATH`, with `--listen-group` and `--listen-mode`, does the same for a proxy in the same pod. ([#157](https://github.com/muruhq/muru/issues/157))
- Added named Cloudflare Tunnels to the daemon and `muructl serve`. A
  `[[listener]]` of the daemon's file can be a tunnel's, with `tunnel = {
  token = { store, key } }`, and a serve file takes a `[serve.tunnel]`
  table. Muru runs `cloudflared` with the tunnel's token in its
  environment, serves its requests on a Unix socket of its own, shown by
  `muructl status` for the hostname's service at Cloudflare, starts the
  agent once requests can be answered and stops it before it stops
  accepting connections. ([#481](https://github.com/muruhq/muru/issues/481))
- Added `muructl run --tunnel`, which gives a development run a public HTTPS address from a cloudflared quick tunnel: a visitor needs a one-time entry link, which the run prints and `muructl preview --print` mints, unless the project's `[tool.muru.run.tunnel]` table opens the path or the whole address, and the application has the address as `MURU_TUNNEL_URL`. Added the `cf-connecting-ip` and `true-client-ip` header types to the `[proxy]` table's `headers`, each the client's address as Cloudflare or another network in front set it. ([#1322](https://github.com/muruhq/muru/issues/1322))
- Added `listener` to the access log's JSON line: the listener a request arrived on, as its address, `unix:` and the socket's path for a Unix socket listener, or `tunnel` for a run's tunnel. ([#1338](https://github.com/muruhq/muru/issues/1338))
- Added `muructl tunnel restart [NAME]`, which starts the agent of a daemon's tunnel listener again so that it takes the tunnel's token as its secret store has it now. A new agent is started beside the one that runs and the old one is stopped once the new one is connected, so the tunnel's hostnames are served throughout; a new agent that is not connected within `--timeout` (30 seconds) is stopped, the old one is kept and the command fails. The events are `tunnel.restarted` and `tunnel.restart_failed`. ([#1340](https://github.com/muruhq/muru/issues/1340))

### Changed

- Changed `muru_tunnel_requests_total` to carry `app` and `listener` labels
  beside `status`, and to be exported by the daemon and `muructl serve` as
  well as `muructl run --tunnel`, so that the requests of a named tunnel are
  counted by application and by tunnel. A development run's series now have
  its application and the listener `tunnel`. ([#481](https://github.com/muruhq/muru/issues/481))
- Renamed `muructl run --allow-public` to `--public`. `--allow-public` is no longer accepted. ([#1321](https://github.com/muruhq/muru/issues/1321))
- The table of the metrics guide says, at the end of a family's row, which of the daemon, `muructl serve` and `muructl run` report it when not all three do. After a reload, a development run no longer reports `muru_worker_modules_loaded_total`, `muru_worker_module_load_seconds_total` and `muru_worker_load_seconds` for the workers of the release it replaced, which are gone. ([#1325](https://github.com/muruhq/muru/issues/1325))
- A client that connected on a Unix socket listener, with no trusted proxy's headers giving another client, is no longer a loopback client to the rules that match a client's address. `unix` in a client class's `addresses` or `address_list`, or in a maintenance window's `exempt_addresses`, matches such a client, and `loopback`, `127.0.0.1` and every other address or range no longer do; under a rate limit's `address` key these clients draw from a bucket of their own. The application is still told `127.0.0.1` for them. `exempt_addresses` now takes the words `loopback` and `private` as well. ([#1337](https://github.com/muruhq/muru/issues/1337))
- Changed when a named tunnel's token is read: at every start of its agent, not once. An agent that exits and is started again has the token as its secret store has it then under the daemon, and as its variable or file has it under `muructl serve`. An agent that cannot be started again because the token is no longer there makes the tunnel `failed`, with the reason in `muructl status` and a `tunnel.failed` event, and is tried again. ([#1340](https://github.com/muruhq/muru/issues/1340))

### Fixed

- `muructl run` and `muructl serve` now report `muru_worker_requests_in_flight`, `muru_worker_sync_threads_busy`, `muru_worker_sync_threads`, `muru_worker_requests_total`, `muru_worker_memory_bytes` and `muru_workers_ready`, which only the daemon reported although the workers gave the figures in every case. ([#1305](https://github.com/muruhq/muru/issues/1305))
- `muructl serve` now reports `muru_workers_desired`, `muru_scaling_decisions_total` and `muru_churn_reaps_total` for its autoscaler, and `muru_budget_memory_bytes`, the container's memory limit less the headroom, which is what it admits a scale-out against. ([#1323](https://github.com/muruhq/muru/issues/1323))
- `muructl run` and `muructl serve` now report the `muru_service_` families for the project's services they run: `muru_service_instances`, `muru_service_up`, `muru_service_restarts_total`, `muru_service_exits_total`, `muru_service_memory_bytes`, `muru_service_memory_stops_total` and `muru_service_start_time_seconds`. `muructl serve` reports them from its start, before its application is served. ([#1324](https://github.com/muruhq/muru/issues/1324))
- A request whose queue timeout ran out while it waited for a worker to answer on a new connection is now answered 503 with the reason `no_workers`, and the connection is counted in `muru_link_connects_total` with the outcome `timeout`. It was answered `queue_full`, though no worker was busy, and the connection was not counted. ([#1328](https://github.com/muruhq/muru/issues/1328))
- An IPv4 client of a listener on `[::]` is now known by its IPv4 address, so `trusted = ["loopback"]` trusts a proxy that connects on `127.0.0.1`, and `REMOTE_ADDR`, the ASGI `client`, the access log and request records give `127.0.0.1`. The peer was the IPv4-mapped IPv6 address `::ffff:127.0.0.1`, which `loopback` did not match though `private` and a range did, so the proxy's forwarding headers were removed. An IPv4-mapped address in a forwarding header is read as its IPv4 address too. ([#1332](https://github.com/muruhq/muru/issues/1332))
- The `args` of a run's tunnel table can no longer set a `cloudflared` flag that is Muru's: `--url`, `--unix-socket`, `--hello-world`, `--bastion`, `--config`, `--metrics`, `--grace-period`, `--no-autoupdate`, `--name`, `--token`, `--token-file`, `--credentials-file` and `--credentials-contents`, in any spelling `cloudflared` takes. They were passed on after Muru's own and replaced them, so `args = ["--url", "http://127.0.0.1:8000"]` put the run's own listener on the tunnel's public address with no entry link needed. The run now refuses such an entry when it reads the settings, and one that is not a flag or a flag's value, such as `run`. ([#1333](https://github.com/muruhq/muru/issues/1333))
- A listener or dashboard address written as an IPv4-mapped IPv6 address, such as `[::ffff:127.0.0.1]:9080`, is now read as the IPv4 address it carries. It was treated as a public address: the dashboard refused it as not loopback, and a listener written that way gave its applications no automatic names. ([#1334](https://github.com/muruhq/muru/issues/1334))
- A run's tunnel no longer takes where it sends requests from the environment or from a `cloudflared` configuration file of the machine. `TUNNEL_HELLO_WORLD` or `TUNNEL_BASTION` in the run's environment, or an `ingress` list in `~/.cloudflared/config.yml`, replaced the address Muru gave `cloudflared` and published something else at the tunnel's address, with no entry link needed. `cloudflared` is now started with an empty configuration file and without the variables of the flags Muru sets. ([#1335](https://github.com/muruhq/muru/issues/1335))
- A request on a Unix socket listener, a named tunnel's socket included, no longer reaches the application with `SERVER_PORT` `0` and, when no virtual host matched, `SERVER_NAME` `127.0.0.1` (ASGI: `server`). The port is the one a trusted proxy forwarded, else the default port of the request's scheme, `443` for `https` and `80` for `http`, and the name when no virtual host matched is the request's host without its port, or `localhost` when the request names none. A detour's run is told the same port. ([#1342](https://github.com/muruhq/muru/issues/1342))
- A run that was stopped just after one of its workers, already being replaced for the hard timeout, was found stalled no longer waits the whole shutdown timeout for that worker: it is killed a second after the stall was found, as it is when the run carries on. ([#1347](https://github.com/muruhq/muru/issues/1347))

### Documentation

- The documentation is no longer published as a PDF on Read the Docs. It was over 1,000 pages, and Mermaid diagrams appeared in it only as source listings. ([#1318](https://github.com/muruhq/muru/issues/1318))


## 0.1.0a46 (2026-12-11)

### Added

- Added the `muru_request_phase_seconds` histogram, which says where each request's time went in nine phases from the edge to the application and back (`edge`, `transit`, `pickup`, `gil`, `prepare`, `loop`, `handler`, `return` and `body`), with its wait for a worker as the `queue` phase beside them, in buckets from 1 µs. The worker reports its part on every response head, so the figures are there in production and not only in a development run. `muru_request_duration_seconds` is unchanged. ([#1288](https://github.com/muruhq/muru/issues/1288))
- Added the `muru_request_gil_wait_seconds`, `muru_request_gc_pause_seconds` and `muru_request_loop_held_seconds` histograms: what the worker measured each request waiting for, for the GIL at the points it hands the request to Python, through garbage collections and for its event loop, told to the edge with the end of the response. The GIL figure is a sign of contention, not the time lost to it. `muru_request_wait_seconds` is what each request waited in all: for a worker, for a thread, for the GIL and for the event loop. ([#1289](https://github.com/muruhq/muru/issues/1289))
- Added each phase of a request and what it waited for to the access log's JSON line (`edge_ms`, `transit_ms`, `pickup_ms`, `gil_ms`, `prepare_ms`, `loop_ms`, `handler_ms`, `return_ms`, `body_ms`, `gil_wait_ms`, `gil_waits`, `gc_pause_ms` and `loop_held_ms`) and to the request record, whose Timing panel lists them. The compact line gained `delay=`, how long a request waited inside its worker before the application was called, and `Server-Timing` gained `pickup`, `gil` and `loop`. ([#1290](https://github.com/muruhq/muru/issues/1290))
- Added the `muru_worker_loop_waiting` and `muru_worker_loop_waiting_max` gauges, the requests an ASGI worker has scheduled on its event loop whose tasks have not started and the most there were between two reports, shown beside the loop lag by `muructl status --processes`. `muructl scale status` gives the group's `loop wait p95`, and the scaling diagnosis names a group that is CPU bound on its event loops with requests waiting on them, suggesting a lower `concurrency` or more processes. ([#1291](https://github.com/muruhq/muru/issues/1291))
- Added the `muru_edge_loop_lag_seconds` histogram, how late a task on the edge's runtime woke, measured ten times a second, and the `muru_edge_cpu_seconds_total` counter, the CPU time of the process the edge runs in. ([#1292](https://github.com/muruhq/muru/issues/1292))
- Added the `muru_request_read_seconds` histogram, how long each request took to arrive from its first byte on the connection, with the time receiving an upload, and the `muru_response_send_blocked_seconds` histogram, how long the client kept the edge from sending each response. The access log's JSON line carries both as `read_ms` and `send_blocked_ms`. ([#1293](https://github.com/muruhq/muru/issues/1293))
- Added the `muru_link_connects_total` counter and the `muru_link_connect_seconds` histogram for the connections the edge opens to workers, and a `connect` phase in `muru_request_phase_seconds` for the requests that had to open one. The access log's JSON line and the request record gain `connect_ms` for those requests. ([#1294](https://github.com/muruhq/muru/issues/1294))
- Added the `muru_cgroup_cpu_usage_seconds_total`, `muru_cgroup_cpu_periods_total`, `muru_cgroup_cpu_throttled_periods_total` and `muru_cgroup_cpu_throttled_seconds_total` counters, read from the `cpu.stat` of the cgroup the daemon or `muructl serve` runs in. `muructl status` shows the share of the last minute's periods in which the CPU quota stopped the cgroup, `muructl doctor` warns when it is over 5%, and the scaling diagnosis names the quota rather than suggesting more workers. ([#1295](https://github.com/muruhq/muru/issues/1295))
- Added to the dashboard a chart of where the requests' time went by phase, a chart of what requests waited for beside the share of slots busy, a chart of the edge's loop lag and CPU on the node's page, and Muru, Queued, Delayed and Throttled tiles for the last minute. A point of `/v1/history` carries the mean total time, the mean time in each phase, the waits' 95th percentiles, the utilisation and the edge's figures after its first eight values. A development run and `muructl serve` export the families their workers report of themselves: `muru_worker_cpu_seconds_total`, `muru_gil_wait_seconds`, `muru_loop_lag_seconds`, `muru_handoff_queue_wait_seconds` and the `muru_gc_` families. ([#1296](https://github.com/muruhq/muru/issues/1296))
- Added to the dashboard's workers table each worker's contention over the last minute (GIL wait share, loop lag p95, requests waiting on the loop, GC share and CPU share, marked at their thresholds) with the scaling diagnosis of the release's groups above it; a bar of its phases on each recent request, with filters for the requests that were mostly queued for a worker and those mostly delayed inside one; and a "Latency by group" table on the node's page. `muructl status --processes --json` carries each worker's `contention` and the groups' `diagnoses`. The scaling diagnosis gains "the edge is behind", when the edge's own loop lag p95 is 100 ms or more and nothing in the workers accounts for the group. ([#1297](https://github.com/muruhq/muru/issues/1297))
- Added to the toolbar's Timing panel spans for routing at the edge, crossing to the worker, waiting for the GIL before the application started, waiting for the event loop, preparing the request and crossing back, on a clock that starts as the request arrives. The badge shows `delay` beside `queue` when a request waited inside its worker for more than a millisecond before the application was called, the "This page" and History tabs have a Delay column, and four hints name a long wait for the event loop, a long wait for the GIL before the start, slow crossings between the edge and the worker, and an edge that was itself behind. A request's record carries `edge_lag_ms`. ([#1298](https://github.com/muruhq/muru/issues/1298))

### Changed

- A worker's own figures reach the daemon each second and no longer at its memory `check_interval`: its CPU time, GIL waits, event loop lag, requests waiting for its event loop, handoff waits and garbage collections, with its requests in flight and served. `check_interval` now sets how often memory is measured and the limits checked, and nothing else. `muru_worker_loop_waiting_max` is the most over the worker's last five seconds, and the loop gauges are there within a second or two of a worker starting to serve. ([#1303](https://github.com/muruhq/muru/issues/1303))

### Documentation

- Added a Performance page to the documentation: what server benchmarks measure, what Muru costs a request, and how to measure a server with your own application. ([#1300](https://github.com/muruhq/muru/issues/1300))
- Added a WSGI vs ASGI page to the documentation: which model suits which application, how the wrong fit shows in the request phases, and how handoff, mounts and worker groups run both in one application. ([#1301](https://github.com/muruhq/muru/issues/1301))


## 0.1.0a45 (2026-12-10)

### Removed

- Removed the `writable` key of a `[secrets.store.NAME]` table: the daemon sets and removes the values of any file store, so `muructl secret set` gives the same answer whether or not the daemon runs. A daemon's file that still has `writable` is refused and must drop the key. A store whose directory is read-only or not permitted to the daemon's user is refused with a message that names the store and the directory, and a directory that exists keeps the permissions its owner set. ([#1253](https://github.com/muruhq/muru/issues/1253))
- Removed the warning `muructl deploy` gave when its source directory differed from the serving release's: a deploy from a new directory, such as one of a directory per release, makes the next release and says nothing of the directory. ([#1279](https://github.com/muruhq/muru/issues/1279))

### Fixed

- Fixed a request waiting at `breakpoint()`, or held by a `muructl debug attach` session, being answered 504 at its request deadline, 60 seconds by default: the worker tells the edge when a debugger holds a request and when it lets go, and the deadline's clock is stopped meanwhile, under `muructl run`, `muructl serve` and the daemon. For an ASGI request, whose timeouts and deadline still run, the `debug.breakpoint` line says so. ([#1276](https://github.com/muruhq/muru/issues/1276))
- Fixed `muructl run --host NAME` printing no `is at` line when the name was not under `.localhost`: the line shows the first `--host` name, the address `--open` and `muructl open` use. ([#1277](https://github.com/muruhq/muru/issues/1277))
- Fixed a user daemon's automatic `APP.localhost` name missing the routes of the declared host that serves the application: the automatic host takes that host's routes and settings, so a static route or an upstream beside the application answers at `APP.localhost` as it does at the declared name, and the host's maintenance mode covers it. `muructl host list` and `muructl route list` show `-` as the deployment of an automatic host and route, which belong to none. ([#1278](https://github.com/muruhq/muru/issues/1278))
- Fixed the hint on an answer of Muru's own for a deadline, a queue or body idle timeout, or a body over its size limit, which named `--timeout` or `--max-body-size` as how a run sets the limit, though those options are caps: the hint names where the application sets the limit, in `[tool.muru]` or a `[[tool.muru.requests]]` rule, and then the cap. ([#1280](https://github.com/muruhq/muru/issues/1280))
- Fixed a request by an application's automatic `APP.localhost` name being left out of what names the declared host whose site it reaches: a worker group or a request rule with that host in its `host` list now takes the request, where it was served by the default group and without the rule, and `muructl logs --access --host` shows the automatic name's records with the host's. `muructl host list --json` names the declared host in `like`. ([#1281](https://github.com/muruhq/muru/issues/1281))
- Fixed a streamed response being cut at its response idle timeout, 60 seconds by default, while the code that produces it waited at `breakpoint()` or was held by a `muructl debug attach` session after the first of the response had gone: the idle timeout is stopped while a debugger holds the request, as the request deadline is. ([#1283](https://github.com/muruhq/muru/issues/1283))


## 0.1.0a44 (2026-12-09)

### Added

- Added `[daemon] prune_cache` to the daemon's file: with it the daemon removes the runtime libraries of other versions of Muru and the downloaded Pythons that no release uses, as `muructl cache prune daemon` does, when it starts as another version than the daemon that last ran and after releases are removed. A prune that removed something is a `cache.pruned` event with the space given back and why it ran, which a prune by hand through the daemon raises too, and one that fails is a `cache.prune_failed` warning. `muructl deployment show --effective` lists the setting. ([#1202](https://github.com/muruhq/muru/issues/1202))
- Added the caps in force on what an application may ask for a request to the admin API and `muructl`: `GetStatus` and `muructl status` give the node's, each from the daemon's `[limits]` or built-in, and `GetApp`, `PlanDeploy`, `muructl app show` and `muructl deploy --dry-run` give an application's as `caps_in_force`, with the virtual hosts' and routes' that reach it. ([#1255](https://github.com/muruhq/muru/issues/1255))
- Added the `[daemon.uv_cache]` table to the daemon's file, which keeps the uv caches the daemon builds with within bounds. `mode = "prune"` cleans, after releases are removed, the packages no kept release was built with, `mode = "per-build"` gives each build a cache that goes when it ends, and `max_size` and `max_age` clean a whole cache by what only it holds and by the time since its last whole clean. A cache is never cleaned while a build uses it, and a clean that gave space back is a `cache.pruned` event. `muructl cache prune daemon --uv` and `--uv=all` clean by hand through the daemon, `muructl cache list` shows how much of each uv cache only the cache holds, and `muructl deployment show --effective` lists the settings. ([#1257](https://github.com/muruhq/muru/issues/1257))
- Added the file systems the daemon's directories are on to `GetStatus` and `muructl status`, each once with its size, room and inodes, and to the metrics as `muru_filesystem_*`, with the cgroup's figures as `muru_cgroup_*` and the node's memory budget as `muru_budget_memory_bytes`. `[daemon] disk_warning`, 10% unless set, is the room a file system must have left: the daemon raises `disk.low` when one goes under it and `disk.recovered` when it has room again, and `muructl doctor` warns of one. ([#1258](https://github.com/muruhq/muru/issues/1258))
- Added `[logs] max_age` to the daemon's file: built-in rotation removes an archive older than it, beside the count `keep` holds each log to, after each rotation, when the daemon starts and once an hour. With `max_age` alone there is no limit by count. What the daemon removes is a `logs.pruned` event with the bytes given back, and `muructl deployment show --effective` lists the rotation settings in force. ([#1260](https://github.com/muruhq/muru/issues/1260))
- Added the file system families (`muru_filesystem_*`) to the metrics of `muructl serve` and of a development run, for the directories their status lists, and the cgroup families (`muru_cgroup_*`) to a serve's in a cgroup v2. A serve's `/metrics` gives them from the moment its admin port answers, before the application is served. ([#1261](https://github.com/muruhq/muru/issues/1261))

### Changed

- `[logs] rotate = "external"` now refuses `size`, `every`, `keep`, `max_age` and `compress` in the same table, which it used to ignore, since whatever rotates the files decides them. ([#1260](https://github.com/muruhq/muru/issues/1260))
- Changed the caps on a request in a `muructl serve`'s status to name what set each (`--max-body-size`, `MURU_SERVE_TIMEOUT`, `[serve.limits]` with its file) in place of `the serve's settings`, each of the four request timeouts by the layer that gave it. `muructl serve --print-config` names the same in its line of caps. ([#1262](https://github.com/muruhq/muru/issues/1262))

### Fixed

- Events are now kept by age, 7 days unless `[events] keep` in the daemon's file says otherwise, with `[events] max_count`, 100,000 by default, as a cap, in place of the newest 10,000. A webhook sink that is behind holds back removal by age, and one further behind than `max_count` records an `events.sink.lost` warning with the events it skipped. `muructl events --after N`, `ListEvents` and `WatchEvents` say when events after N are no longer kept, `muructl deployment show --effective` lists both settings, and `muructl doctor store` reports how many events are kept and the oldest. ([#1256](https://github.com/muruhq/muru/issues/1256))
- A daemon that starts and takes over the applications a previous one left serving now takes over every application's hosts before it gives the edge any routing. It used to send the edge routing after each application, so that for a moment the edge had only some of them, and where no hosts were declared it sent every request to the one application it had. ([#1267](https://github.com/muruhq/muru/issues/1267))
- The daemon now builds environments with `UV_LINK_MODE=hardlink`, so an environment's files are hard links into the daemon's uv cache on macOS too, where uv cloned them. A file both hold takes its space once, and `muructl cache list` shows it as shared with environments. ([#1268](https://github.com/muruhq/muru/issues/1268))

### Documentation

- The logging guide says how a rotated log's archive is named, the log's name with the UTC time of the rotation and `.zst` or `.gz`, and that `keep` counts every archive of a log whatever rotated it. ([#1259](https://github.com/muruhq/muru/issues/1259))


## 0.1.0a43 (2026-12-08)

### Added

- A project defines the client classes its worker groups and requests rules name, in `[[tool.muru.client_class]]`, for its own application, so they work under `muructl run`, `muructl serve` and a daemon. Each mode has a layer for the one application that adds a class or replaces one by name: `[[client_class]]` in `muru.local.toml`, in `muru.serve.toml`, and `[[app.NAME.client_class]]` in `muru.deploy.toml` or an applied file, which `muructl deploy` reads. The serve file `--config` names takes `[[client_class]]` for the operator's classes. An application's own classes are tried after routing, for its own requests that the node's rules left `default`, so two applications on one daemon may each define a class of one name. A replacement is said at start and by `deploy` and `apply`, and `--print-config`, `deploy --dry-run` and `release show` name the level each class came from. ([#1172](https://github.com/muruhq/muru/issues/1172))
- Added rewrite rules: a project's `[[tool.muru.rewrite]]` and a route's `rewrite` serve a request for one path as another with its method and body kept, or answer it with a redirect whose status `redirect` and `method` choose. A rewritten request carries `muru.rewritten_by` and the client's request in `muru.original_*`, and the access log names the rule. ([#1173](https://github.com/muruhq/muru/issues/1173))
- A project names the secrets it needs, as `DB_PASSWORD = { secret = "db_password" }`, and each way of running it binds the name: `[secrets]` in `muru.local.toml`, `muru.serve.toml` and the serve file, `--secret NAME=env:VARIABLE` or `NAME=file:PATH` on `muructl run` and `muructl serve`, and `MURU_SERVE_SECRET_NAME`; `[app.NAME.secrets]`, `muructl deploy --secret NAME=STORE:KEY`, `muructl app set --secret` and `[secrets.default]` in the daemon's file under a daemon. With no binding, `run` and `serve` take the variable of the same name from their environment, or `NAME_FILE` for a secret delivered as a file. A start, `--print-config`, `deploy --dry-run` and `release show` name where each binding came from, and never a value. ([#1185](https://github.com/muruhq/muru/issues/1185))
- `muructl apply` now warns when it changes an object of the deployment `default` that another file declared last, naming that file, and `apply --dry-run` says the deployment each file belongs to and why. ([#1222](https://github.com/muruhq/muru/issues/1222))
- `muructl deploy` now warns when the serving release of the application came from another source directory than the deploy's, naming both, since the two make releases of one application. `deploy --dry-run` prints the same warning, and names the deployment the application would belong to. ([#1223](https://github.com/muruhq/muru/issues/1223))
- Added `SetSecret`, `RemoveSecret` and `ListSecrets` to the Admin API, which set, remove and list the values of a file secret store marked `writable = true` in `[secrets.store.NAME]`, by store and key or by application and secret name, and never give a value back. Changed `muructl secret set`, `list` and `remove` to go through the daemon when one is running, so they work with `--instance`, added `--app APP NAME` to them, and made `list` show when each key was set and which secrets read it. Changed `muructl deploy` and `deploy --dry-run` to refuse a release whose secret is bound to a key that has no value. A file store needs `writable = true` for `muructl secret set` to write it while the daemon runs. ([#1228](https://github.com/muruhq/muru/issues/1228))
- Added permanent redirects to a virtual host's `https_redirect` and `canonical_redirect`: each takes `true` or `"temporary"`, which answers 307 as before, or `"permanent"`, which answers 308. ([#1239](https://github.com/muruhq/muru/issues/1239))
- Added the template reference `${app:NAME}`, the application a template is filled for: `${app:name}`, `${app:release}`, `${app:revision}` (the commit the release came from, empty when none is known) and `${app:deployment}`. It is taken in `env` templates, command lines and named values. `muructl serve` takes the commit from `--metadata commit=COMMIT` or `MURU_SERVE_METADATA_COMMIT`, and `muructl run` from the project's git checkout. ([#1246](https://github.com/muruhq/muru/issues/1246))

### Changed

- A request body sent with a `Content-Encoding` is now answered 415 `unsupported_encoding` instead of reaching the application still encoded. A requests rule or a route to an application sets `request_encoding`: `"decode"` has the edge decode a `gzip`, `zstd` or `br` body, bounded by `max_body_size` both as sent and as decoded, and hand the application the decoded body with no `Content-Encoding` and no `Content-Length`, naming the coding in `muru.request_encoding`; `"pass"` hands the body on as sent. An upload with `"decode"` stores and hashes the decoded file. A route to an upstream passes the body on as sent. ([#153](https://github.com/muruhq/muru/issues/153))
- A worker group or a requests rule that names a client class nothing defines is a warning at the start of `muructl run` and `muructl serve` and from `muructl deploy` and `muructl apply`, where an applied release's group was refused and a run said nothing. A route, a traffic policy, an overlay or a rate limit that names a class only applications define is refused, saying which applications define it. ([#1172](https://github.com/muruhq/muru/issues/1172))
- A project's settings no longer name a secret store: `{ secret = { store = "...", key = "..." } }` in `[tool.muru.env]`, or in the `env` of a project's command or service, is refused, and the name form takes its place. A declared release's `env` and `[app.NAME.env]` in an applied file keep the store and key form. `muructl run` and `muructl serve` start a project that names secrets, where both refused one, and a secret with no value is refused in every mode. ([#1185](https://github.com/muruhq/muru/issues/1185))
- A file given to `muructl apply` with no `deployment` key that declares exactly one application now belongs to that application's deployment, as it does for `muructl deploy`, so two projects' files with no key no longer share `default`. `muructl apply --prune` is now refused when the deployment `default` would lose an object, listing what would go; `--prune=default` reaches `default`, and `--prune=all` every deployment as before. `muructl deployment export` writes `deployment = "default"` for `default`, and with no name writes the one deployment that holds anything. ([#1222](https://github.com/muruhq/muru/issues/1222))
- `muructl deploy` with no `deployment` key in the project's `muru.deploy.toml`, or with no file, now puts the application in a deployment named for the application, where it used `default`. An application a named deployment owns already stays there, one in `default` moves with a note, and the deploy says which deployment it used and why. `muructl app set` works on an application whose deployment a deploy chose, and a file given to `muructl apply` may take such an application into its own deployment. ([#1223](https://github.com/muruhq/muru/issues/1223))
- A request body sent without a `Content-Length` (chunked) is now answered 411 `length_required` instead of being read into memory and given a length. A requests rule or a route with `chunked_body = "stream"` passes such a body to the application as it arrives, with no `CONTENT_LENGTH`, counted against `max_body_size` on the way; an upload rule receives one as before. An internal redirect with `X-Muru-Redirect-Method: preserve` keeps the body of an upload only. ([#1231](https://github.com/muruhq/muru/issues/1231))
- An upstream route now passes a request body sent without a `Content-Length` to the upstream as it arrives, chunked to an HTTP/1.1 server, instead of reading it into memory and sending it with a length. It is counted against `max_body_size` on the way, and the body idle timeout applies to every body sent to an upstream. ([#1232](https://github.com/muruhq/muru/issues/1232))
- Changed how an application is told that the edge made a request for itself. `muru.subrequest` is `"redirect"`, `"error_page"` or `"auth_check"`, and `muru.original_method`, `muru.original_path`, `muru.original_query` and `muru.original_host` describe the request as the client sent it; an error page request also carries `muru.original_status`, an integer. `muru.is_internal()` became `muru.is_subrequest()`, and the `X-Original-*` headers of an authentication check are sent only to an upstream. ([#1237](https://github.com/muruhq/muru/issues/1237))
- Renamed five keys of the WSGI environ, and of the ASGI scope's `extensions["muru"]`: `muru.mode` became `muru.site_mode`, `muru.precheck` became `muru.upload_precheck`, `muru.deadline` became `muru.request_deadline`, `muru.state` became `muru.asgi_state` and `muru.received_length` became `muru.encoded_length`. The scope's keys are the same without the `muru.` prefix, and the scope's own `state` is unchanged. ([#1238](https://github.com/muruhq/muru/issues/1238))
- Changed the `key` of `[secrets.default]` in the daemon's file to a template: `${app:name}` is the application's name and `${secret:name}` the secret's, `$$` is a literal `$`, and any other reference, a mistyped one included, refuses the file when it is read. The form `${app}.${name}` is no longer read: write `${app:name}.${secret:name}`. ([#1245](https://github.com/muruhq/muru/issues/1245))

### Removed

- Removed `X-Muru-Redirect-Method: preserve`. The sub-request of an internal redirect is always a `GET` (a `HEAD` stays `HEAD`) with no body, and the application that redirects is the one that reads the request body. ([#1235](https://github.com/muruhq/muru/issues/1235))
- Removed `REDIRECT_URL`, `REDIRECT_QUERY_STRING`, `REDIRECT_STATUS`, `muru.internal`, `muru.auth_request` and `muru.original_uri` from the WSGI environ, and `internal`, `auth_request`, `redirect_url`, `redirect_query_string`, `redirect_status` and `original_uri` from the ASGI scope's `extensions["muru"]`. ([#1237](https://github.com/muruhq/muru/issues/1237))

### Fixed

- `muructl secret remove` checked nothing about the key, so a key such as `../x` removed a file outside the store. It now refuses a key that is empty, has a `/` or starts with a `.`, as `muructl secret set` does. ([#1226](https://github.com/muruhq/muru/issues/1226))
- A request the edge makes without the client's body, for an error page handler, an internal redirect that carries no body or an authentication check, no longer carries the client's `Content-Encoding`, `Content-Language` or digest headers, as it already carried no `Content-Length` or `Content-Type`. ([#1229](https://github.com/muruhq/muru/issues/1229))
- A WSGI application reading a request body that stopped before its end, because the client went away or stopped sending or the body was malformed, now gets `OSError` from `wsgi.input` instead of an early end of the body, and a malformed chunked body is answered 400 `malformed`. ([#1234](https://github.com/muruhq/muru/issues/1234))
- Fixed an internal redirect waiting, over HTTP/1, for the rest of a request body the application had not read: the target of the redirect is now asked at once, while what the client still sends is discarded. ([#1240](https://github.com/muruhq/muru/issues/1240))
- `muructl secret set` removed a key's old value before writing the new one, so a release that started at that moment found no value. The value is now written to a temporary file in the store's directory and renamed over the key. ([#1243](https://github.com/muruhq/muru/issues/1243))
- Fixed `muructl app show` and the Admin API's application settings leaving out the application's secret bindings and its own client classes: both are shown, as `secrets.NAME` and `client_class.NAME`, `SetAppSettings` takes them, `muructl app unset` removes them by those keys, and `muructl app set --secret NAME=STORE:KEY` records a binding rather than a variable when NAME is a secret's name. ([#1244](https://github.com/muruhq/muru/issues/1244))

### Security

- A request body sent without `Content-Length` is no longer read without a time limit: a client that stops sending for the body idle timeout is answered 408 `client_timeout`, where it could hold the connection and the memory of what it had sent indefinitely. ([#1230](https://github.com/muruhq/muru/issues/1230))


## 0.1.0a42 (2026-12-06)

### Added

- The daemon stores a release's source: the admin API's `StoreSource` call
  takes the archive `muructl source pack` writes, checks its digest and
  unpacks it read-only under `sources` in the state directory, and a deploy
  or an applied file (`source = { stored = "sha256:..." }`) names it by its
  digest. A stored source is removed with the last release made from it,
  `muructl source stored` lists what the daemon holds, and
  `max_source_size` in the `[daemon]` table is the largest archive taken,
  1GB by default. ([#865](https://github.com/muruhq/muru/issues/865))
- Added `keep_releases`, for an application (in its `[app.NAME]` table or
  with `muructl app set --keep-releases`) and as the node's default in the
  daemon's `[daemon]` table: after a release takes all of an application's
  traffic the daemon removes the older releases, as `muructl release prune
  --keep` does, with their logs and the logs of releases already gone. ([#1157](https://github.com/muruhq/muru/issues/1157))
- A certificate can be named as an entry of the certificate store: `tls =
  "certs:NAME"` on a virtual host, and `--tls-cert certs:NAME` or
  `tls_cert = "certs:NAME"` for `muructl run`. A listener's `tls` takes a
  certificate too, as `"certs:NAME"` or a `{ certificate, key }` table,
  which turns TLS on and is served to a connection no host with a
  certificate claims. A user daemon whose listener or host names
  `certs:localhost` serves the development certificate and keeps it
  covering `APP.localhost` and `*.APP.localhost` for every application it
  has, so HTTPS works with no host declared. ([#1195](https://github.com/muruhq/muru/issues/1195))
- `muructl cert` manages the certificate store. `muructl cert list` shows
  the store's entries and every certificate a daemon's hosts and
  listeners serve, with the names each covers, its issuer, its expiry
  (marked within thirty days of it), its kind and what uses it, and
  `muructl cert show NAME` one entry in full. `muructl cert create NAME
  --name NAME...` issues a certificate for names of your own, by the
  mkcert authority when there is one, `muructl cert add NAME
  --certificate FILE --key FILE` copies in one you have, and `muructl
  cert remove NAME` removes an entry nothing names. With a daemon running
  the commands work on its store, and the edge is given a changed
  certificate at once; with none they work on your own store. ([#1196](https://github.com/muruhq/muru/issues/1196))
- A user daemon answers every application that serves at `APP.localhost`
  and `*.APP.localhost` on its loopback listeners, with nothing declared,
  so several applications are served side by side: a second deploy is no
  longer refused for lack of hosts where every listener is loopback, a
  request for `localhost` is shown each application's address, `muructl
  deploy` prints the address, and `muructl host list` and `muructl route
  list` mark the names automatic. Declared hosts keep the names they
  claim, and `local_names = false` in `[daemon]` turns the names off. ([#1198](https://github.com/muruhq/muru/issues/1198))
- `muructl serve` reads `muru.serve.toml` from the project directory when
  there is one, with no flag or variable: a committed file of the image's
  settings in the serve file's format, laid over `[tool.muru.serve]` and
  under the file `--config` or `MURU_SERVE_CONFIG` names. It may name
  absolute paths, such as a volume's mount point. `muructl command run`,
  `muructl exec` and `--print-config` read it where they take serve's
  settings. `muructl serve` now warns at start when the project has a
  `muru.local.toml`, which it never reads, and when it is not running in
  a container. ([#1199](https://github.com/muruhq/muru/issues/1199))
- `muructl deploy` with no application named deploys the application the
  project in the source directory names, and reads the `deployment` key and
  the application's `[app.NAME]` table (settings, `env`, `places`, `vars`,
  `limits`, `user`) of a `muru.deploy.toml` beside the source; `-f FILE`
  reads another file and `--no-file` none. A file with release tables,
  another application's table, hosts or routes is refused. ([#1200](https://github.com/muruhq/muru/issues/1200))
- A guide, "Developing locally with Muru", is the recommended way to use
  Muru on your own machine: when `muructl run`, a user daemon with
  `muructl deploy` and a detour each fit, the names and ports they use,
  certificates, which file each command reads, what carries over from a
  run to the daemon, what a deploy from the working directory does, and
  keeping the disk in check. ([#1201](https://github.com/muruhq/muru/issues/1201))
- `muructl deploy --snapshot` deploys a copy of the source: it packs the
  project's files as `muructl source pack` does, the daemon stores them, and
  the release runs from the stored copy in an environment built from
  `uv.lock`, so the release does not change when the directory is edited and
  a rollback returns to its code. `snapshot = true` at the top of
  `muru.deploy.toml` makes it the project's way of deploying, and
  `--no-snapshot` deploys the directory in place for one deploy. ([#1206](https://github.com/muruhq/muru/issues/1206))

### Changed

- The development certificate of `muructl run --https` is now the entry
  `localhost` of a certificate store, `certs/` in the user state
  directory, in place of `certs/dev.pem` in the user cache. It covers the
  application's own names, `APP.localhost` and `*.APP.localhost`, with no
  flag, is shared by every run, and is issued again only when a name is
  missing or it nears expiry. A run is shown, and opened by `--open` and
  `muructl open`, at `APP.localhost`, so that each project keeps cookies
  of its own. `muructl cache list` no longer lists certificates and
  `muructl cache clear` has no `--certs` flag; a certificate left in the
  cache is not moved, and a new one is issued on first use. ([#1194](https://github.com/muruhq/muru/issues/1194))
- The daemon serves on `127.0.0.1:9080` when its configuration names no
  listener, where it served on port 8080, so a user daemon and `muructl run`
  (on 8080 and 8443) can run on one machine at once. ([#1197](https://github.com/muruhq/muru/issues/1197))
- A managed HTTP server release can be deployed with
  `muructl deploy --snapshot`, where it was refused. Its environment is
  built from the snapshot's `uv.lock` and its instances run on it, so the
  command names the server bare, such as `gunicorn`; a server the lock
  does not install fails to start, and the release's log says why. ([#1209](https://github.com/muruhq/muru/issues/1209))

### Fixed

- A percent-encoded `X-Forwarded-Prefix` from a trusted proxy is decoded for
  `SCRIPT_NAME` and ASGI's `root_path`, where its escapes were kept and
  `PATH_INFO` became the whole path. A prefix with an encoded slash, a
  backslash, an encoded NUL or a `.` or `..` segment is not applied. ([#1189](https://github.com/muruhq/muru/issues/1189))
- `muructl export` writes a release's `[build]` table and `bytecode` key, so
  a release deployed with `--build always`, with extras or groups, or with
  another build setting applies from its exported file with nothing to change,
  where `muructl apply` refused it as differing from the recorded release. ([#1208](https://github.com/muruhq/muru/issues/1208))
- When a project has no `uv.lock`, Muru names commands that make one for
  the project in front of it: `uv init --bare` and
  `uv add -r requirements.txt` for a project with a `requirements.txt` and
  no `pyproject.toml`, and declaring the dependencies in `[project]`
  before `uv lock` for one whose `pyproject.toml` has no `[project]`
  table, such as a Poetry project, where it always said to run `uv lock`.
  A build from a lock that can only be empty, made from a `pyproject.toml`
  with neither a `[project]` nor a `[tool.uv.workspace]` table, is
  refused, where it built an empty environment. ([#1214](https://github.com/muruhq/muru/issues/1214))
- A managed HTTP server runs on the source's environment: the source's
  `.venv`, or one the daemon builds from its `uv.lock` under the same
  build settings as a release of workers (`--build`, `--build-extra`,
  `--build-group`, `[tool.muru.build]` and a declared release's `build`
  table). Its `bin` directory is first on the instances' `PATH` and
  `VIRTUAL_ENV` names it, so a bare `gunicorn` in `command` runs the one
  installed there, where the instances got neither and a bare name was
  looked up on the daemon's `PATH`. A source with a lock and no `.venv`
  now has an environment built for its managed server. ([#1215](https://github.com/muruhq/muru/issues/1215))
- Fixed a wide gap of spaces in the middle of several messages: the error
  for a secret reference in a command's or a service's `env` under
  `muructl command run` and `muructl run`, the error for a deploy that
  needs an environment built where the daemon has no uv, the refusals of
  `muructl overlay promote`, the notice after runtime libraries are
  re-created, and the error for a `websocket_max_message_size` key in a
  serve table. ([#1216](https://github.com/muruhq/muru/issues/1216))
- Fixed `muructl build` and `muructl run` building a project that names
  only `requires-python` on a free-threaded Python newer than the
  machine's build with the GIL, where the daemon built the same project
  on the build with the GIL, and a managed HTTP server's environment
  being built on whatever Python uv chose. Every build now chooses its
  Python the same way, from `--python`, `python` in `[tool.muru]`,
  `.python-version`, then `requires-python`, with the build with the GIL
  for a request that names no build; a `.venv` that already meets
  `requires-python` is still kept. ([#1218](https://github.com/muruhq/muru/issues/1218))

### Security

- Request paths are now compared decoded: a route, mount, worker group,
  request rule, static path, detour path or maintenance exemption matches
  every spelling of its path, where a request that percent-encoded a
  character, such as `/%61dmin` for `/admin`, missed its route and reached a
  broader one, passing the route's authentication and other policy. A path
  in the configuration is written as text, such as `/café`, and matched as
  its UTF-8 bytes; a `%` in one is refused. A request path with `%2F`, a
  backslash, `%00` or a `%` that begins no escape is answered 400
  `bad_path`. `SCRIPT_NAME` and `PATH_INFO` (ASGI `root_path` and `path`)
  are the decoded path in two parts. ([#1188](https://github.com/muruhq/muru/issues/1188))

### Documentation

- The WSGI environ and ASGI scope references name the three parts of
  `SCRIPT_NAME` and `root_path`: a trusted proxy's prefix, the part the
  route strips with `strip_prefix`, and the mount's path. ([#1174](https://github.com/muruhq/muru/issues/1174))
- The ASGI scope reference says what `raw_path` holds behind a trusted proxy
  that stripped a prefix: the path as the client spelled it with the prefix
  in front, so that it decodes to `path`. ([#1190](https://github.com/muruhq/muru/issues/1190))
- The guide Developing locally with Muru and the tutorial Develop behind
  your local daemon were rewritten around snapshots: development is
  `muructl run` and a detour, and the user daemon holds finished work
  deployed with `snapshot = true`, which the tutorial deploys, leaves
  unchanged under a detour, deploys again and rolls back. ([#1207](https://github.com/muruhq/muru/issues/1207))


## 0.1.0a41 (2026-12-05)

### Added

- Added uploads received by the edge under `muructl run` and `muructl serve`,
  for the requests a `[[tool.muru.requests]]` rule declares with `upload`.
  `muructl run` gained `--spool-quota`, 1GB by default as under serve, and
  answers 507 past it. ([#1151](https://github.com/muruhq/muru/issues/1151))
- Added `websocket_max_message_size`, the largest message a client may send on
  a WebSocket, which was fixed at 1MB. A project asks for it in `[tool.muru]`
  or in a `[[tool.muru.requests]]` rule, and the operator caps it in every
  `limits` table, with `--websocket-max-message-size` on `muructl run` and
  `muructl serve` and with `MURU_SERVE_WEBSOCKET_MAX_MESSAGE_SIZE`. The default
  stayed 1MB and the cap is 64MB where none is set. A message larger than 4MB
  crossed the worker link in pieces. ([#1171](https://github.com/muruhq/muru/issues/1171))

### Changed

- Changed who sets a request's limits. The application's settings ask for
  `max_body_size` and the four request timeouts, and every operator `limits`
  table (the daemon's `[limits]`, a virtual host's, a route's, the new
  `[app.NAME.limits]` and `muructl app set --limit`, `[serve.limits]` in the
  serve file and `[run.limits]` in `muru.local.toml`) and the `--max-body-size`
  and `--timeout` options became caps, which lower what is asked and never
  supply a value. The defaults became 10MB, a 60s deadline (from 300s), a 5s
  queue and 60s idle timeouts in every mode, under built-in caps of 100MB, 10m,
  30s and 5m, so `muructl run` lost its 100MB body default. A host's and a
  route's `max_body_size` and `timeouts` keys moved into `limits`, and the
  project's serve table lost `max_body_size` and its request timeouts. A limit
  the application asked for that a cap lowered was reported by `muructl run`,
  `muructl serve` and `muructl deploy` with what raises the cap, and shown by
  `--print-config`, `muructl release show`, `muructl deployment show
  --effective` and the 413 and 504 pages. ([#1153](https://github.com/muruhq/muru/issues/1153))
- Added `[[tool.muru.requests]]` rules, which set `max_body_size`, the request
  timeouts, uploads, `compression` and `response_headers` for the requests a
  rule covers by `paths`, `exact` and a `match` of method, host and client
  class, under `muructl run`, `muructl serve` and the daemon. Rules are ranked
  by match lists, then path length, then literal segments before `*`, and a
  request takes each key from the first rule that sets it, then the release.
  A `*` in a rule's or a worker group's path became exactly one segment, so
  `/reports/*` no longer covers `/reports`. Mounts lost `max_body_size`, and
  worker groups lost `max_body_size`, `request_deadline`, `body_idle_timeout`
  and `response_idle_timeout`: a rule with the same paths sets them. ([#1154](https://github.com/muruhq/muru/issues/1154))
- Changed the file `muructl serve --config` or `MURU_SERVE_CONFIG` names into
  the operator's serve file, read over the project's settings and no longer in
  place of them. It holds `[serve]`, `[places]`, `[vars]`, `[[static]]`,
  `[[instrumentation]]`, `tracing`, `lazy_imports` and `import_report`, and
  refuses anything else. A list combines with the layer beneath by what it
  holds: `timeout` and `memory` by name, static entries by path prefix, the
  serve file adds to `pass_env` and `access_log_exclude`, and `trusted_proxy`
  and `services` are replaced. `[tool.muru.serve]` takes
  `[[tool.muru.serve.static]]` entries in place of `static = ['PREFIX=DIR']`,
  `muru.local.toml` takes `[[static]]`, and a static directory may be an
  absolute path in the serve file, in `muru.local.toml` and on `--static` and
  `MURU_SERVE_STATIC` of `muructl run` and `muructl serve`. The serve table
  lost its `python` key: `--python` or `MURU_SERVE_PYTHON` names the
  interpreter. A command run for the project reads the serve file only when
  it takes serve's way, and `--config` is refused under the run's. ([#1158](https://github.com/muruhq/muru/issues/1158))
- Changed what a place binding may hold, by where it is written. A relative
  path is a directory in the project on every option and in every file of a
  project, with no `..` in it: `muructl run --place NAME=DIR` no longer takes a
  relative `DIR` from the directory the command runs in, and `muru.local.toml`
  no longer takes one from its own directory. `--place`, `MURU_SERVE_PLACE_NAME`
  and `muru.local.toml` take an absolute path for a directory elsewhere, and
  `[tool.muru.serve.places]` no longer takes one, as `[tool.muru.run.places]`
  never did. The daemon's own files are unchanged. ([#1159](https://github.com/muruhq/muru/issues/1159))
- `run_dir` and `runtime_dir` are no longer keys of the serve table
  (`[tool.muru.serve]`, and `[serve]` in `muru.toml` or a file `muructl serve
  --config` names). A file with either is refused with a message naming what sets
  it: `--run-dir`, `MURU_SERVE_RUN_DIR` or `MURU_RUN_DIR` for the run directory,
  and `--runtime-dir` or `MURU_SERVE_RUNTIME_DIR` for the runtime directory.
  `muructl serve --print-config` names the two directories, and what set each, in
  the lines after its `[serve]` table. ([#1169](https://github.com/muruhq/muru/issues/1169))
- `muructl run --print-config` and `muructl serve --print-config` show a relative
  path the command reads for the project as the absolute path it resolves to:
  `python` when it is a path, `env_file`, `tls_cert`, `tls_key`, `reload_dirs`,
  `access_log_file`, `data_dir` and `static_dir`, and a relative `media_dir` or
  `uploads_dir` in the data directory. `muructl deployment show --effective`
  against a run or a serve shows the same paths. `muructl serve
  --print-config` names the interpreter it would use and what named it, as
  `muructl run --print-config` does. The `place` lines of the report
  keep a place's reference beside its directory, as `(its default in
  [tool.muru.places]; as media:reports)`. ([#1170](https://github.com/muruhq/muru/issues/1170))

### Fixed

- Fixed `muructl run`, `serve` and `check` given the project as a relative path
  from another directory: the check did not find the project's own modules, the
  environment build asked uv for a project under the project, and a file hint
  root and a place value in `env` were relative. The project is now made
  absolute as the command starts. ([#1156](https://github.com/muruhq/muru/issues/1156))
- Fixed the path keys of the daemon's own file being taken from the directory
  the daemon was started in: a secret store's `path`, the `secret_file` of an
  event sink and of the overlay webhook, and `uv`, `uv_config`,
  `python_install_dir` and `wheel_dir` in `[tools]`. A relative path is now
  taken from the file's directory, and an error page's `file` may be relative
  there too. ([#1161](https://github.com/muruhq/muru/issues/1161))
- Fixed a relative `--run-dir` or `--runtime-dir` on `muructl serve`, and a
  relative `--runtime-dir` on `muructl exec` and `muructl command`, which were
  kept as typed and so named another directory for the host and the project's
  commands, which run in the project. Both are now made absolute from the
  directory the command runs in, as are the variables that stand for them. ([#1162](https://github.com/muruhq/muru/issues/1162))
- Fixed a relative `MURU_UV`, which named one file when muructl asked uv for an
  interpreter and another, under the project, when it built the environment. It
  is now made absolute from the directory the command runs in. ([#1163](https://github.com/muruhq/muru/issues/1163))
- Fixed a relative `HOME`, or a relative `XDG_STATE_HOME`, `XDG_CACHE_HOME`,
  `XDG_CONFIG_HOME` or `XDG_RUNTIME_DIR`, giving the application relative data,
  media, uploads and static directories. The default locations worked out from
  those variables are now absolute, taken from the directory the command runs
  in. ([#1164](https://github.com/muruhq/muru/issues/1164))
- Fixed `muructl check --env-file`, and `--python` on `muructl deploy` and
  `muructl render`, which took a relative path from the directory the command
  ran in. They now take it from the project or the source, as the same flags
  of the other commands do. ([#1165](https://github.com/muruhq/muru/issues/1165))
- Fixed a `--python` value with no directory in it, such as `python3.13`,
  being read as a path when a file of that name was in the directory the
  command ran in. Such a value is now always a request, and a file at the top
  of the project is written `./python3.13`. ([#1166](https://github.com/muruhq/muru/issues/1166))
- Fixed `muructl serve` taking an empty `MURU_RUN_DIR` as its run directory,
  which put its sockets in the directory the command ran in. An empty value
  now means the default, as it does for the other location variables. ([#1167](https://github.com/muruhq/muru/issues/1167))
- Fixed a WebSocket that the edge closes itself, for a message over the size
  limit (1009), a protocol failure (1002) or text that is not UTF-8 (1007),
  keeping its connection open until the client hung up or the idle timeout
  passed. The edge now ends the connection as soon as the client has answered
  with its own close frame. ([#1187](https://github.com/muruhq/muru/issues/1187))

### Documentation

- Added a reference page, Relative paths, that states what a relative path on a
  muructl command line, in a variable or in a configuration file is relative
  to, and named the base in the help of every option that takes a path. ([#1160](https://github.com/muruhq/muru/issues/1160))


## 0.1.0a40 (2026-12-03)

### Added

- Added `muructl completion SHELL`, which prints the script that makes bash,
  zsh or fish complete muructl's commands, subcommands and flags with the
  tab key. External commands are completed by name, and what follows one by
  the completion the shell has for `muructl-NAME`.
  ([#388](https://github.com/muruhq/muru/issues/388))
- Added `import_report` to the run table, `[tool.muru.run]` or `[run]` in a
  `muru.toml`, where it takes the place of the project's `import_report` for
  `muructl run` and `muructl detour run` alone, as `tracing` there does, and
  the `--import-report` and `--no-import-report` flags of both commands,
  which apply over every settings file.
  ([#1144](https://github.com/muruhq/muru/issues/1144))
- Added external commands: `muructl NAME`, for a `NAME` muructl does not
  have, runs an executable called `muructl-NAME`, found beside `muructl` and
  then on `PATH`, with the rest of the command line, and with `MURUCTL`,
  `MURUCTL_VERSION`, `MURU_PROJECT` and `MURU_PROJECT_FILE` in its
  environment. `muructl help` lists the external commands it finds, and
  `muructl help NAME` runs `muructl-NAME --help`.
  ([#1145](https://github.com/muruhq/muru/issues/1145))
- Added `muructl project show`, which prints a project's settings as Muru
  reads them with no daemon, as text or with `--json`, and `muructl check
  --json`, which prints the outcome of a check, the interpreter used and
  each problem with its severity and what it concerns as one JSON document.
  ([#1146](https://github.com/muruhq/muru/issues/1146))
- Added `muructl source pack`, which writes a project's source as a
  reproducible tar archive and reports its SHA-256 digest, size, file count
  and the git commit, ref and dirty flag, and `muructl source list`, which
  lists the files that would go in. A `[tool.muru.pack]` table, `[pack]` in
  a `muru.toml`, adds to and takes from the files with `include` and
  `exclude`. ([#1147](https://github.com/muruhq/muru/issues/1147))


## 0.1.0a39 (2026-12-02)

### Added

- Added named places: a project declares the directories it needs by name
  in `[tool.muru.places]`, each with a default in its source or in
  another place, or none. `muructl run` binds them with
  `[tool.muru.run.places]`, `[places]` in `muru.local.toml` and `--place
  NAME=DIR`, `muructl serve` with `[tool.muru.serve.places]`,
  `MURU_SERVE_PLACE_NAME` and `--place`, and the daemon with
  `[app.NAME.places]` in an applied file and `[places]` in its own
  configuration file. `sendfile_roots`, a static entry's `dir` and an
  `env` value (`{ place = "NAME:SUBDIR" }`) refer to a place by name,
  every process of the application is given `MURU_PLACE_NAME`, and a
  place may have Muru make its directory with `create` and `mode`. ([#1030](https://github.com/muruhq/muru/issues/1030))
- Added templates to `env` tables: a value written as `{ template =
  "${place:models}/cache" }` is built from places (`${place:NAME}`) and other variables (`${env:NAME}`) each time a
  process starts, with `$$` for a `$`. A value written as a string stays
  literal. A reference to the variable's own name is the value it had
  without the entry, so `PATH = { template = "${place:tools}/bin:${env:PATH}" }`
  adds to `PATH`; a reference to an unset variable or to a secret is
  refused. `muructl deploy --dry-run` shows each template with its value. ([#1031](https://github.com/muruhq/muru/issues/1031))
- A declared command's `env` table takes every value form an `env` table does: text, a secret, the path of a place as `{ place = "NAME" }` and a template as `{ template = "..." }`, laid over the release's variables at each run of the command. It holds under the daemon, through `muructl run` and `muructl serve`, and for `muructl command run` on its own, where a secret is refused. ([#1034](https://github.com/muruhq/muru/issues/1034))
- Added named values: a project declares a value once in
  `[tool.muru.vars]` and refers to it as `${var:NAME}` wherever a
  template is read, in a `template` value of any `env` table and in every
  argument of a command's `run`, a service's `command` and a managed
  server's `command`. A value is itself built from places and other
  named values (`workers_dir = "${place:data}/workers"`), is given to no
  process as a variable and holds no secret, and `queue = {}` declares
  one that each way of running must set. `muructl run` sets them with
  `[tool.muru.run.vars]`, `[vars]` in `muru.local.toml` and `--var
  NAME=VALUE`, `muructl serve` with `[tool.muru.serve.vars]`,
  `MURU_SERVE_VAR_NAME` and `--var`, and the daemon with
  `[app.NAME.vars]` in an applied file and `[vars]` in its own
  configuration file. ([#1042](https://github.com/muruhq/muru/issues/1042))
- Added a clean environment for `muructl run` and `muructl serve`. With
  `clean_env = true` in `[tool.muru.run]`, or `--clean-env`, the
  application's host and workers, the project's commands and its services
  started from `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `LC_*`, `TZ` and
  `TMPDIR`, the variables `pass_env` names (names and `PREFIX*` patterns,
  with `--pass-env NAME` and `muru.local.toml`'s list added to the
  project's), the project's `env` and what Muru sets, as a release does
  under a daemon, in place of everything the shell had. `muructl serve`
  took the same two settings in `[tool.muru.serve]`, as `--clean-env` and
  `--pass-env`, and as `MURU_SERVE_CLEAN_ENV` and `MURU_SERVE_PASS_ENV`.
  Both are off by default, and `--print-config`, the start-up lines and
  `muructl debug inspect` show what was passed. ([#1052](https://github.com/muruhq/muru/issues/1052))
- Added every command line a release would run to `muructl deploy --dry-run`: a managed server's `command`, each service's `command` and each declared command's `run`, as written with where it came from and as it resolves now, with what only a start or a run gives left as written; a managed server's command that would be refused when it starts refuses the deploy, and a service's or a command's says it would fail at start. ([#1053](https://github.com/muruhq/muru/issues/1053))
- Added a release's places and vars to `muructl release show` (and its JSON and the MCP `release` tool), `muructl deploy --dry-run`, `muructl debug inspect` and `muructl deployment show --effective`, each with the value a start resolves now and where it came from, and the running releases that take a change to `[app.NAME.places]` or `[app.NAME.vars]` to the plans of `muructl apply --dry-run` and `muructl deployment diff`. ([#1054](https://github.com/muruhq/muru/issues/1054))
- `app` in `[tool.muru]` names the application a project is, which `muructl run`, `muructl serve`, the detour commands, `muructl preview`, `muructl open` and the project's commands take when no application is named, before `[project] name` and the entrypoint's module; a release directory with no `[project]` table of its own can say which application it is. `muructl detour run` and `muructl open` run from a project whose application the daemon does not have use the daemon's one application when it has only one, saying so, and `muructl deploy` says when its APP differs from the source's `app`. ([#1121](https://github.com/muruhq/muru/issues/1121))
- Added `start_timeout`, how long a start may take, 120 seconds by
  default and at least 1 second: `--timeout start=DURATION` on `muructl
  run`, `muructl serve` and `muructl deploy`, and `start_timeout` in a
  `timeouts` table, a worker group's included. A worker that has not
  reported within its group's start timeout of its fork has its stacks
  written to the log and is killed as a failed start, and `muructl run`,
  `muructl serve` and the daemon wait for a release's workers for the
  longest start timeout of the release and of its required groups.
  `muructl release show`, `--print-config` and `muructl deployment
  export` show it with the other timeouts. ([#1130](https://github.com/muruhq/muru/issues/1130))

### Changed

- Changed a release's `sendfile_roots`, `--sendfile-root`, a static
  entry's `dir` and `--static` to refuse an absolute path: the directory
  is declared as a named place and bound where the project runs. A
  directory written as a lower-case name and a colon is now a reference
  to a place, and one that names no place is an error. An upstream's
  `sendfile_roots` stay absolute. ([#1030](https://github.com/muruhq/muru/issues/1030))
- Every value Muru puts into configuration is now written as a typed reference, `${KIND:NAME}`, and the `{name}` forms are no longer read: a command's input is `${input:NAME}` in `run` and in a template of `env`, with `{ input = "NAME" }` as a whole `env` value, a service's instance is `${service:index}` and `${service:run_dir}`, a managed HTTP server's address is `${server:bind}`, `${server:socket}` and `${server:port}`, with `${server:index}` added, and an exec secret store's key is `${store:key}`. Every argument of those command lines, and what a service's readiness and liveness probe with, is a template that also takes `${place:NAME}` and `${env:NAME}`; `$$` is a `$` and any other `$` is refused, so a shell's variable in an argument of `sh -c` is written `$$NAME`. In a template `${place:NAME}` takes a place's name alone, with a directory in it written after the reference, as in `${place:data}/exports`. A string is text in every `env` table, braces are text everywhere, and no secret is taken on a command line. Configuration written with the brace forms has to be edited: its braces are passed to the program as they are. ([#1039](https://github.com/muruhq/muru/issues/1039))
- An error page given as `template` is now a MiniJinja template, written
  `{{ status }}` with `{% if %}` and the other tags, filters and tests the
  error pages guide lists, and has the new values `method`, `scheme`,
  `query`, `url`, `app` and `release`. A template is checked when its
  configuration is applied, and one with a syntax error or a name that is
  not a value is refused with the page and the line. The single-brace form,
  `{status}`, is no longer filled in: rewrite such pages with double braces. ([#1043](https://github.com/muruhq/muru/issues/1043))
- Changed `muructl events` with no `--after` to show the newest events, the last 200, as the tail of a log does: it showed the oldest 200 kept, so on a daemon past 200 events the latest were never shown. `-n COUNT` (`--lines`, as for `muructl logs`) sets how many, `--after N` lists forward from after a sequence number as before, and `--after 0` starts at the oldest kept. The MCP `events` tool shows the newest too, and takes `last` for how many. The admin API's `ListEventsRequest` has a `last` count for the newest events after `after`. ([#1119](https://github.com/muruhq/muru/issues/1119))

### Fixed

- On macOS, a worker a preloading host forks can no longer be killed by SIGKILL at the fork when another thread of the host was looking up an account, or otherwise first using libnotify, at that moment: the host has it set up before it forks its first worker. ([#1021](https://github.com/muruhq/muru/issues/1021))
- Fixed `muructl daemon stop` returning while the instance registry still listed the daemon as running: for a moment afterwards `muructl instance list` could show a stopped daemon, and a daemon started at once after a detach could be refused its port as held by the one that had just gone. ([#1025](https://github.com/muruhq/muru/issues/1025))
- Fixed `muructl run` with a relative `MURU_STATE_DIR`, which did not start because the host was given the run's media directory as a relative path. muructl now makes a relative `MURU_STATE_DIR`, `MURU_CACHE_DIR`, `MURU_LOG_DIR`, `MURU_DAEMON_CONFIG` or `MURU_RUN_DIR` absolute as it starts, from the directory the command runs in, so every process it starts sees one path, and a relative `--run-dir` is accepted as the other location options are. ([#1026](https://github.com/muruhq/muru/issues/1026))
- Fixed a release's relative `sendfile_roots` entry or static `dir` that leaves its source with `..`, such as `../reports`: the `..` was dropped, so the path was checked and served as the directory of that name in the source. It is now refused, naming the path, the release's source and what to write instead: a directory in the source, `media:SUBDIR`, or a named place declared in `[tool.muru.places]` and bound where the project runs. ([#1027](https://github.com/muruhq/muru/issues/1027))
- Fixed a `muructl` command run by a process a daemon started reaching another daemon's files: `muructl cache` always did, and every command did while its own daemon was detached. Such a command now takes the instance from `MURU_INSTANCE_ID` while its daemon is detached too, the commands that work on a daemon's files (`cache`, and `logs`, `daemon status`, `diagnostics`, `daemon config` and `daemon reset` with no daemon answering) use the locations in that instance's registry record, which now has `cache_dir`, and a command that needs the daemon says that this instance's daemon is not running and how to start it again. ([#1029](https://github.com/muruhq/muru/issues/1029))
- Fixed `muructl daemon stop` reporting that the daemon did not exit when another daemon had started over the same socket and registry entry straight away, as a service manager that restarts the unit at once does: the command now knows the daemon it stopped by its pid and start time, and says it stopped and that another runs in its place. ([#1032](https://github.com/muruhq/muru/issues/1032))
- Fixed the layers recorded for the variables of a release declared in an
  applied file: one from the release's own `env` table was recorded as
  from `--env`, and one from the project's `[tool.muru.env]` as from the
  release table. ([#1035](https://github.com/muruhq/muru/issues/1035))
- A service's readiness or liveness `command` was run with the service's variables as written, not as its instance has them. It now has the instance's variables. ([#1051](https://github.com/muruhq/muru/issues/1051))
- The host and workers of `muructl run`, `muructl serve` and `muructl detour run` now have `MURU_APP`, `MURU_RELEASE`, `MURU_RELEASE_DIR`, the interpreter's directory first on `PATH` and `VIRTUAL_ENV`, as they have under the daemon, and an `env` template can refer to them there; a detour's `MURU_RELEASE` is the release ID the daemon gives it. ([#1055](https://github.com/muruhq/muru/issues/1055))
- A project's service removed during a changeover that starts first now stops the old release's instances at once, rather than when the new instances' readiness timeout had passed. ([#1059](https://github.com/muruhq/muru/issues/1059))
- Fixed the warning the host logs before forking a worker while other threads run telling the application to start an instrumentation module's thread from a `post_fork` hook: a thread an instrumentation module started is now named with the module, which should stop it in its `load_finished`, before the fork, and the `post_fork` advice is kept for the application's own threads. The warning also says "1 other thread is running" rather than "1 other threads are running". ([#1065](https://github.com/muruhq/muru/issues/1065))
- Fixed the host forking a worker, in the place of one that exited or was recycled, while the thread of a `muructl debug profile` read from outside the workers was running: the host now pauses the profile around every worker it starts and carries on after it until the period asked for. A profile of every worker of a release takes in such a worker once it is ready, the summary says how often the profile was paused, and a profile paused more than 10 times, or for more than a quarter of its period, ends early and is marked incomplete, with the time it sampled. ([#1066](https://github.com/muruhq/muru/issues/1066))
- A request that finds every slot of its worker group taken waits for the first slot to free on any of the group's workers, rather than on the one worker it was given as it arrived, so a slow request holds back only the requests its own worker is serving. ([#1089](https://github.com/muruhq/muru/issues/1089))
- Fixed a worker whose `post_fork` or `on_ready` hook raised logging only `worker 0 failed to start: RuntimeError: ...`, with nothing but the traceback to say a hook had failed: the line now names the hook, as `worker 0 failed to start: the post_fork hook failed: RuntimeError: ...`, as the host's lines do, and a factory called in each worker that raises is named the same way. ([#1091](https://github.com/muruhq/muru/issues/1091))
- The churn budget's documentation says what the code does: each worker group counts its own scale-ins against its own `churn_budget`, and one group's spent budget leaves the release's other groups scaling in. ([#1095](https://github.com/muruhq/muru/issues/1095))
- Fixed `muructl serve` stopping at start with "making the static directory failed" in an image that runs as a user who cannot write the project, as the containers guide's does, or with a read-only root filesystem: serve no longer makes the static directory, which is the image's and filled when it is built, and its `static` line at start-up says `(not there)` when there is none; `muructl command run` does not make one that `MURU_SERVE_STATIC_DIR` names either. ([#1102](https://github.com/muruhq/muru/issues/1102))
- Fixed a warning logged for every request under a `static:` entry whose directory is not there, as in an image whose collected files are absent: such a request falls through to the application quietly, as it does for an empty directory. ([#1104](https://github.com/muruhq/muru/issues/1104))
- A project's command run on its own with `muructl command run` or `muructl exec` in an image built as the containers guide says no longer fails making a data directory under a home the image's user cannot write: `muructl build` now records the build in `muru.build.toml` at the top of the environment, and in an environment a deployment build made the command takes `muructl serve`'s places and clean environment settings, from the serve table and the `MURU_SERVE_` variables alike, so a migration Job writes where the serving containers read. `--as run` or `--as serve`, or `MURU_COMMAND_AS`, chooses the way for an image built some other way; with `muructl run`'s way, places that cannot be made are left out with a line saying so rather than failing the command; and `muructl serve` and the commands find the runtime library from the record's `runtime_dir` when no setting names one. A command on its own no longer lays serve's variables over the run's places one at a time. ([#1105](https://github.com/muruhq/muru/issues/1105))
- Fixed `muructl preview`, `muructl detour list`, `muructl detour traffic`, `muructl release list` and the other commands only a daemon answers failing from the checkout of an open detour, or the project of a development run, with "needs the daemon: this is the development run": they pass over the run and reach the daemon, and `muructl preview` with no target takes the open detour, as the detours guide says. ([#1106](https://github.com/muruhq/muru/issues/1106))
- Fixed `muru.context().release` in a detour being the development run's own `r1`, then `r2` after a reload, while `MURU_RELEASE` and the daemon named the detour's release: the context now gives the detour's release ID, such as `dev-7f3a`, through every reload, `muructl status` from the detour's checkout names it on its `app` line, and `muructl debug` takes it as the release that serves. ([#1107](https://github.com/muruhq/muru/issues/1107))
- Fixed `muructl detour run --open-preview` and `muructl preview` printing a second "opened" line with the one-time entry link after the line naming the address and release opened in preview: the entry link is printed only when no browser could be opened. ([#1108](https://github.com/muruhq/muru/issues/1108))
- Fixed `muructl release list` with a detour open: the detour's WORKERS cell, such as `- (detour, pid 92078)`, was wider than its column, so COMMIT, DISK and SOURCE moved right on that row alone. Each column is now as wide as its widest cell. ([#1109](https://github.com/muruhq/muru/issues/1109))
- Fixed `muructl service list --app APP` printing `no services` straight after a deploy of a project with services: they were made only on the daemon's next one-second check. A deploy, a promotion, a rollback and a restore now make the release's services, starting, before they answer, so `service list`, `muructl status`, the dashboard and `muructl logs --service` have them at once. ([#1111](https://github.com/muruhq/muru/issues/1111))
- Fixed `muructl daemon config set` writing empty parent tables for a nested key: setting `secrets.store.local.kind` in a file without a `[secrets]` table wrote empty `[secrets]` and `[secrets.store]` tables above `[secrets.store.local]`. Only the table that holds the key is written now, and a key under a dotted parent is written in the dotted form. ([#1112](https://github.com/muruhq/muru/issues/1112))
- A Python version or specifier that names no build, such as `3.15` or `>=3.12`, means the build with the GIL when an interpreter is found for it, even where a free-threaded build of the same version is newer; `3.15t` or `3.15+freethreaded` asks for the free-threaded build. `muructl run` and `muructl build` give `uv sync` a pinned version the same way, so the environment is built for the interpreter the pin resolves to. ([#1113](https://github.com/muruhq/muru/issues/1113))
- Fixed `muructl events` misaligning a row whose kind was longer than its column, such as `release.state_changed`, which pushed that row's subject and message right. Each column is now as wide as its widest cell, and `--follow` keeps the widths of the events it prints first. ([#1116](https://github.com/muruhq/muru/issues/1116))
- Fixed `muructl scale status` showing SLOTS `0/0` and IDLE `0.00` for a group straight after a deploy, before the daemon had measured it. SLOTS and IDLE show `-` until the group's first sample, about a second after its workers start, and in `--json` its `slots_busy`, `slots_total` and `idle_workers` are null until then. ([#1120](https://github.com/muruhq/muru/issues/1120))
- Fixed a worker that could hang as it started serving, with no thread able to run Python until the GIL stall timeout replaced it, when its first request reached an application thread at the moment it first reported to the host: the two each waited on the other to learn whether the interpreter has a GIL. ([#1122](https://github.com/muruhq/muru/issues/1122))
- Fixed `muructl events --follow` skipping events: it printed at most 1,000 stored events after `--after` and then only new ones, so on a daemon with more the events between were never shown, and with no `--after` it replayed from the oldest kept. It now prints every stored event after `--after` before the new ones, and with no `--after` the newest, as many as `-n` asks for, then follows. The admin API's `WatchEvents` reads the stored events a page at a time until it is caught up, and its `last` count starts the stream at the newest events. ([#1123](https://github.com/muruhq/muru/issues/1123))
- Fixed `muructl service list`, `muructl status`, the dashboard and `muructl logs --service` finding no services straight after an apply or an overlay promotion that makes a release current: its services are made and listed at once, as after a deploy. ([#1124](https://github.com/muruhq/muru/issues/1124))
- `muructl events --follow` and other event watchers no longer miss an event recorded at the same moment as another from a different thread: events reach watchers in sequence order. ([#1126](https://github.com/muruhq/muru/issues/1126))
- Fixed a worker started again after a crash taking requests from its fork, before it had said it was ready: it now listens on a socket of its own and enters routing only once it serves, as a replacement does, so the edge sends its requests to the other workers meanwhile. A worker that does not say it is ready within its start timeout, 120 seconds unless `start_timeout` sets another, has its stacks written to the log and is killed as a start that failed, and a worker whose Python is stuck as it starts to serve still reports, so the GIL stall timeout replaces it. ([#1128](https://github.com/muruhq/muru/issues/1128))
- Fixed a hazard in the garbage collection signals: whether the collector has generations is cached with a lock that lets go of the GIL while it waits, as the GIL check now does (#1122), so a second caller holding the GIL cannot stop the worker. ([#1132](https://github.com/muruhq/muru/issues/1132))
- `muructl build --target` with a relative path, given with a project in another directory, builds the environment where the path names from the working directory, where muructl then probes it and records the build, rather than inside the project. ([#1134](https://github.com/muruhq/muru/issues/1134))
- The memory guard waits for a worker it asked to be replaced as long as the worker's group's start timeout allows its successor to take, rather than a fixed 120 seconds, so it does not choose another worker while that successor may still be starting. ([#1137](https://github.com/muruhq/muru/issues/1137))

### Security

- Fixed secrets delivered as files being left in the daemon's state directory when a command was refused before it started, as when its release's environment was not built yet, a place could not be made or a template had no value: what is written for a run is now removed however the run is given up, and a daemon that starts removes what earlier daemons left of runs that are over. ([#1038](https://github.com/muruhq/muru/issues/1038))
- Fixed secrets delivered as files being left in the daemon's state directory when a release or a service failed to start after they were written, as when a later secret was not found, a place could not be made, a template had no value or the release's environment was not built yet: what is written for a start is now removed however the start is given up, and a daemon that starts removes what an earlier daemon left of a service that nothing runs from. ([#1040](https://github.com/muruhq/muru/issues/1040))
- A project's service that changed over to another release now removes the directories of the release it left, and the secret files delivered to its instances there, once those instances have stopped, rather than keeping them until the daemon was started from nothing. ([#1047](https://github.com/muruhq/muru/issues/1047))
- A template in a service's or a declared command's `env` that referred to a variable its release sets from a secret was resolved, copying the secret into another variable. It is now refused, as a reference to a secret of the table itself is. ([#1050](https://github.com/muruhq/muru/issues/1050))

### Documentation

- The preload explanation has a section on macOS, where Apple's system frameworks can end a worker forked from a preloading host with SIGABRT, as the proxy lookup of `requests` and `urllib` does once the host has imported `grpc`: how it shows, what Muru covers, and `preload = "false"` as the setting that avoids it, with `NO_PROXY` for the proxy lookup alone. The platforms reference lists it among the differences between Linux and macOS. ([#1058](https://github.com/muruhq/muru/issues/1058))
- Added a tutorial, "Serve your app in a container": it builds an image of a small application with `muructl` installed, runs it with `muructl serve` under `docker run`, shows its logs, its health check and `muructl status` through `docker exec`, stops it with `docker stop` while a request is in flight and sees the request finish and the container exit 0, runs the same image under Docker Compose with a `MURU_SERVE_` setting and a read-only root filesystem, and builds and rolls out a new version. The tutorials index lists it, "Learning Muru" puts it first under "In a container" in stage 8, and How Muru works points to it for `muructl serve`. ([#1074](https://github.com/muruhq/muru/issues/1074))
- Added a tutorial, "Develop behind your local daemon": it turns detours on, deploys a small application to a daemon on your own machine, opens a detour to a copy of it with `muructl detour run --toolbar --open-preview`, previews it in a browser and with `muructl preview --header` while other clients keep the deployed release, changes the code and sees the reload through the daemon's edge, reads a traceback, and closes the detour with Ctrl-C. The tutorials index lists it, and "Learning Muru" puts it after "Deploy with the daemon and roll back" in stage 4. ([#1075](https://github.com/muruhq/muru/issues/1075))
- Added a tutorial, "A background service beside your app": a small application queues jobs in a SQLite database and a worker declared in `[tool.muru.services]` runs them, the two sharing the database in a named place and a signing key, from a `.env` file under `muructl run` and from a secret store under the daemon. It runs the pair with `muructl run`, then deploys it to the daemon with `--wait-services`, reads the worker's log, and deploys new releases to show the worker finishing the job in hand before the new release's worker takes over, and with `switch = "start-first"` the two running side by side. The tutorials index lists it, and "Learning Muru" puts it after "Commands and migrations" in stage 5. ([#1076](https://github.com/muruhq/muru/issues/1076))
- Added a tutorial, "Move to a new Python version": it deploys a small application to the daemon on Python 3.13, named in `.python-version`, deploys the same source with `--python 3.14t --hold` so it starts beside the first on the free-threaded build, each on an environment the daemon builds from `uv.lock`, shows the interpreter of each with `muructl release list`, `release show`, a preview of a page that prints `sys.version` and whether the GIL is enabled, and `muructl debug inspect`, moves the traffic with `muructl rollout bluegreen`, rolls back to 3.13 at once, and makes 3.14t the project's own choice with `uv python pin`. The tutorials index lists it, and "Learning Muru" puts it after "Develop behind your local daemon" in stage 4. ([#1077](https://github.com/muruhq/muru/issues/1077))
- Added a page, "Learning Muru", for someone new to Muru: eight stages, from what Muru is and serving an application with `muructl run` through the daemon, commands and services, workers and scaling and moving traffic to production, each with its tutorials, how-to guides and explanation pages in order, a checkpoint for moving on and the blog posts and workshops that go with it, then the how-to guides on the edge and on extending Muru to read as they are needed. The home page's getting started list points to it first. ([#1078](https://github.com/muruhq/muru/issues/1078))
- Added two pages: "Blog posts", which links every blog post on Muru in the order and groups of the guide on grahamdumpleton.me, with a line on what each one shows, and "Workshops", which lists the workshops of the "Meet Muru" and "Developing with muructl run" collections in order, with a line on each and the links that start them on Binder or in GitHub Codespaces. ([#1079](https://github.com/muruhq/muru/issues/1079))
- The explanation pages are now a section, "How Muru works", at `how-it-works/` in place of `explanation/`, and its first page is an introduction for someone new to Muru: the edge, the host and its workers and the controller, the path a request takes, `muructl run`, the daemon and `muructl serve` as the same parts arranged differently, releases side by side under the daemon, and the three kinds of configuration, each with a link to the page that goes further. The architecture page is merged into it, its section on what the hop between the edge and a worker costs moving to the worker protocol page. The section's pages follow in an order for reading, the home page's "How it works" is a few sentences and a link to the introduction, and the first stage of "Learning Muru" points to the introduction. The `docs` tool of `muructl mcp serve` names the section's pages `how-it-works/` too. ([#1082](https://github.com/muruhq/muru/issues/1082))
- The "Scaling under load" tutorial shows the output of the current `muructl`: `scale status` with its `gc` figure and the diagnosis it gives under the tutorial's load, the scale-out decision in full, and the scale-in events with idle workers to two decimal places. ([#1097](https://github.com/muruhq/muru/issues/1097))
- The `muructl release list` tables in the deploy and commands tutorials, "Releases and traffic policies", and the overlays and disk space guides show the columns the command prints, COMMIT and DISK among them, from real runs, and the disk space guide's prune and remove examples show the same run's releases and sizes. ([#1110](https://github.com/muruhq/muru/issues/1110))
- The daemon tutorials work in the order "Learning Muru" gives them: each one's clean-up removes what it deployed, with `muructl app remove --data`, or with `muructl deployment remove default --data` where it applied hosts and routes, so the next starts from an empty daemon. "Your first canary" deploys the deploy tutorial's first release again, "Develop behind your local daemon" works in a `welcome` directory of its own, and "From gunicorn to Muru" has a clean-up. Stale output on the way was brought up to date: the access and release log lines with their times, the deploy tutorial's events and exported file, the slow request's stack, and the commands tutorial says its run numbers count every application's runs. ([#1114](https://github.com/muruhq/muru/issues/1114))


## 0.1.0a38 (2026-11-29)

### Added

- Added the `restart` table of a managed HTTP server release, which says what happens when an instance exits: `policy` (`always`, `on-failure` or `never`), `success_exit_codes`, `delay`, `max_delay`, `stable_after` and `give_up_after`, each also a `--restart KEY=VALUE` flag of `muructl deploy`. ([#393](https://github.com/muruhq/muru/issues/393))
- Added a state for each instance of a managed HTTP server release (`running`, `starting`, `backoff`, `exited` or `failed`), shown by `muructl release show` with when an instance in `backoff` is started next, the `server.crash_looping` event for an instance that has exited three times in a row soon after starting, the `server.gave_up` event for one left failed by `give_up_after`, and the `muru_server_exits_total` counter of instance exits by outcome. ([#393](https://github.com/muruhq/muru/issues/393))
- Added `muructl restart APP --all` for a managed HTTP server release, which restarts its instances one at a time, each answering its readiness probe before the next is stopped, and starts an instance that was left `exited` or `failed`; `--cancel` ends it. It used to fail with "not running with a host control connection". ([#393](https://github.com/muruhq/muru/issues/393))
- Added services: a `[service.NAME]` table in an applied file names a command the daemon keeps running beside the applications, such as a cache or a queue worker, with a restart policy, a readiness check, a log of its own, and adoption across restarts of the daemon. ([#486](https://github.com/muruhq/muru/issues/486))
- Added the `muructl service` commands (`list`, `status`, `start`, `stop`, `restart`, `logs` and `signal`), the `service.*` events, the `muru_service_*` metrics, a services table on the dashboard and a line in `muructl status`. ([#487](https://github.com/muruhq/muru/issues/487))
- Added services a project declares, in `[tool.muru.services.NAME]`: they are fixed with each release, run beside the application's serving release as `APP/NAME` with what a command of the release runs with, and change over when another release takes over, stopping first or starting first as `switch` says. `muructl deploy --wait-services` waits for them. ([#488](https://github.com/muruhq/muru/issues/488))
- Added a project's services under `muructl serve`: they run in the container beside the application with their output on standard output, `--services` or `MURU_SERVE_SERVICES` chooses which, and a service with `required = true` is part of the container's health. ([#489](https://github.com/muruhq/muru/issues/489))
- Added a project's services under `muructl run`: those that start automatically run beside the application and are restarted when a reload starts a new release; `--no-services` and `--services` choose. ([#490](https://github.com/muruhq/muru/issues/490))
- Added `liveness` to a service's table and to a managed server release: a check made of each running instance, by `tcp`, `unix`, `http` or `command` for a service and by an HTTP path for a managed server, which restarts an instance that fails it several times in a row, with the `service.unresponsive` and `server.unresponsive` events. ([#491](https://github.com/muruhq/muru/issues/491))
- With `tracing = true`, each call to a gRPC entry point or mount is recorded by wrapture as the root of its tree, a `server` block labelled with the method's path and carrying its service, method, client and status code, and a `traceparent` in the call's metadata is joined. ([#856](https://github.com/muruhq/muru/issues/856))
- Added the memory of each managed HTTP server instance: the daemon measures its process group every five seconds, the proportional set size on Linux and the resident size on macOS, and shows it in `muructl release show` and as `muru_server_memory_bytes`. The node's memory budget counts each instance at what it measures, and the memory guard names an instance that holds more than any worker when the container is short, rather than replacing workers that cannot help. ([#996](https://github.com/muruhq/muru/issues/996))
- Added `stop_timeout` to `[tool.muru.commands.NAME]` and `--stop-timeout` to `muructl command run` and `muructl exec`: how long a stopped command has after SIGTERM before it is killed, 10 seconds by default, wherever the command runs and however it is stopped, so a worker run with `muructl command run` as a container's main process can use the pod's termination grace period to finish its work. ([#997](https://github.com/muruhq/muru/issues/997))
- Added `muructl restart APP --index N` for a managed HTTP server release, which restarts one instance and leaves the others as they are; with `--force` the instance is killed at once. ([#1002](https://github.com/muruhq/muru/issues/1002))
- Added the memory of each service instance: its process group is measured every five seconds, under the daemon, `muructl serve` and `muructl run`, shown in `muructl service status` and its JSON and as `muru_service_memory_bytes`. The node's memory budget counts the services at what they measure, and the memory guard counts them among what holds the container. ([#1008](https://github.com/muruhq/muru/issues/1008))
- Added `services` to the daemon's `[daemon]` table: `node` refuses a release that declares services, and `none` refuses a `[service.NAME]` table as well. ([#1009](https://github.com/muruhq/muru/issues/1009))
- Added a node's own settings for a project's service: `[app.NAME.service.SERVICE]` in an applied file, or `muructl app set --service SERVICE.KEY=VALUE`, sets `autostart`, `instances`, `restart`, `stop_timeout`, `on_idle` and `env` for every release deployed from then on. ([#1011](https://github.com/muruhq/muru/issues/1011))
- Added memory limits for managed HTTP server instances and service instances: `soft_limit`, `soft_for` and `hard_limit` in a `kind = 'http'` release's `memory` table (and `--memory` flags) and in a service's `memory` table. An instance over a limit is a `server.memory_stopped` or `service.memory_stopped` warning, is stopped with its stop timeout and started again by its restart policy as after a failure, and its exit, kept among the last exits that `muructl release show` and `muructl service status` give, says why; `muru_server_memory_stops_total` and `muru_service_memory_stops_total` count the stops by reason. ([#1014](https://github.com/muruhq/muru/issues/1014))

### Changed

- Changed what happens when a release the daemon starts as it comes up, after a reboot say, fails to start: the start is now tried again after a wait that doubles from one second to a minute, with a `release.restarting` event for each attempt, where the application used to stay down until someone deployed or rolled back. A managed HTTP server release follows its `restart` table. A deploy that fails still fails at once. ([#393](https://github.com/muruhq/muru/issues/393))
- Changed the longest wait before an instance of a managed HTTP server release that keeps exiting is started again from 30 seconds to a minute, and the first quick exit after a run that lasted now waits as long as the exit that ended the run. ([#393](https://github.com/muruhq/muru/issues/393))
- Changed the state store's schema to version 25, which adds the services of applied files. ([#486](https://github.com/muruhq/muru/issues/486))
- Changed the state store's schema to version 26, which adds what is kept of an application's services across its releases. ([#488](https://github.com/muruhq/muru/issues/488))
- A request to a managed server release whose instances have all exited and are not started again is answered 503 `upstream_down` at once, where it waited for the queue timeout and was answered 502 `upstream_failed`. ([#1001](https://github.com/muruhq/muru/issues/1001))
- The last exits of a service's instances, which `muructl service status` lists, are kept when the daemon restarts. ([#1010](https://github.com/muruhq/muru/issues/1010))
- Changed the memory guard to act on the largest holder of a container's memory of either kind, replacing a worker or stopping a managed server instance or service instance, a managed server release's only instance in service last; the node's budget counts an instance at its hard limit, else what it measures, else its soft limit; instances raise their own `oom_score_adj` to 500 as workers do; and `server.crash_looping`, `server.gave_up`, `service.crash_looping` and `service.gave_up` name the reason for the last exit. ([#1014](https://github.com/muruhq/muru/issues/1014))

### Fixed

- A request with a body sent to the worker as it arrives, and a gRPC call, are no longer failed when the worker they reach is stopping and did not start them: the edge keeps up to 1 MiB of what it has sent of the body or the call's messages until the response begins, and sends the request again to the next worker with it. ([#993](https://github.com/muruhq/muru/issues/993))
- On macOS, a process the daemon starts is no longer killed by SIGKILL at its start, as one could be when another thread of the daemon was looking up an account at that moment. ([#1005](https://github.com/muruhq/muru/issues/1005))
- Fixed a stopped command's SIGTERM going to its whole session, which killed a background worker's pool processes, Celery's and RQ's among them, with the task in flight: it goes to the command's own process first, and to the rest of its session once that process has ended, so the worker stops its pool itself within its grace. ([#1016](https://github.com/muruhq/muru/issues/1016))
- A `muructl` command run in a project's directory, or the directory a `muructl serve` was started from, now finds that serve wherever its run directory came from (`--run-dir`, `MURU_SERVE_RUN_DIR` or the settings file), and `muructl command run` and `muructl exec` say on standard error when they run a command themselves while a serve or development run of the project is running but does not answer. ([#1019](https://github.com/muruhq/muru/issues/1019))
- `muructl command run` and `muructl exec` with no application named run the command through the instance `--instance` or `MURU_INSTANCE` chooses, where they ignored both, and refuse one that is not running. ([#1020](https://github.com/muruhq/muru/issues/1020))

### Documentation

- The admin API client guide says how to find a daemon's admin socket: `muructl daemon status --json` given the daemon's location options, running or not, or `muructl status --json` inside the instance. ([#867](https://github.com/muruhq/muru/issues/867))
- The Kubernetes guide shows a background worker, such as Celery, RQ or Dramatiq, as a Deployment of its own from the application's image with `muructl command run worker`: its settings, probes, stop grace and scaling, with a pointer from the containers guide. ([#998](https://github.com/muruhq/muru/issues/998))


## 0.1.0a37 (2026-11-28)

### Added

- Added `max_surge` and `max_unavailable`, for a release and for a worker group, which say how many workers a group may run over and under its count while its workers are replaced. Recycles for `max_requests`, `max_lifetime` and the soft memory limit now take turns within them, one replacement of a group at a time by default, where every due worker used to be replaced at once. With `max_surge = 0` a worker stops before its replacement starts, for a host with no memory for an extra worker, and that order holds for a hard timeout, a stall, the hard memory limit and the memory guard too. A replacement that waits is a `worker.swap_waiting` event and counts in `muru_worker_swaps_waiting`. The settings are flags of `muructl run`, `serve`, `deploy`, `render` and `app set`, and `muructl release show` and `deploy --dry-run` print them. ([#151](https://github.com/muruhq/muru/issues/151))
- Added `muructl rollout canary --capacity shared`, for upgrading on a node with no room for two full copies of an application: the baseline and the candidate share the worker count the baseline has when the rollout starts, each sized by its share of the traffic and never below one worker. At each step the candidate is grown and ready before the traffic moves and the baseline drains after it, within the node's budget; where the budget has no room the baseline gives up `max_unavailable` workers at a time first. A rollback grows the baseline back at once, and the rollout's pins are lifted when it ends. Each move is a `rollout.capacity` event, and a managed HTTP server release is refused. ([#321](https://github.com/muruhq/muru/issues/321))
- Added `RestartRelease` to the admin API, which restarts every worker of a release, or of one worker group, in one call: the release's host replaces each worker in its turn under the group's `max_surge` and `max_unavailable`, so the restart carries on while the daemon is stopped or upgrading. It returns once the workers are marked, or waits when asked, the events `restart.started`, `worker.restarted` and `restart.finished` follow it, `muructl release show` says how far it has got, and `CancelRestart` leaves the workers not yet replaced. It is apart from `Debug`, so a client can be allowed to restart workers and nothing else. ([#871](https://github.com/muruhq/muru/issues/871))
- Added `muructl daemon config`, for the daemon's own configuration file: `path` prints where it is, `show` prints it (with `--full`, every setting with its default), `check [FILE]` says whether the daemon would take it, and `set`, `unset`, `edit` and `replace` change it, each checking the result before the file is written and then having the running daemon reload. A reload now says which settings read only at start the file has changed since the daemon started. ([#894](https://github.com/muruhq/muru/issues/894))
- Added `muructl preview [TARGET]`, which opens a one-time entry link to the preview of any release the daemon routes to, or prints it with `--print` or the `Muru-Preview` header with `--header`; `--valid-for` makes a link that lasts up to an hour and `--new-secret` gives the release a new preview secret. `muructl deploy --hold --open-preview` opens the link once the release is ready, and the MCP server has a `preview` tool. ([#928](https://github.com/muruhq/muru/issues/928))
- `muructl apply` and `muructl deployment diff` take `-f` more than once, the files and directories named read as one. A project's directory given to `-f` is refused with a message naming the file to give, where it failed on the first key of the project's `pyproject.toml`. ([#931](https://github.com/muruhq/muru/issues/931))
- `muructl render` records where a release's code came from as `muructl deploy` does: it takes `--metadata KEY=VALUE` and `--no-git-metadata`, and writes the commit and ref of the source's git checkout into the release's `metadata` table. ([#932](https://github.com/muruhq/muru/issues/932))
- `muructl deploy` on an application that applied files declare warns that the files do not have the release and says what the next apply does with it, and `muructl deployment diff` lists such a release although a prune would leave it for later. ([#933](https://github.com/muruhq/muru/issues/933))
- Added `--apply FILE or DIR` to `muructl daemon start`, `muructl daemon run` and `muructl up`, with `--prune` beside it: the files are applied once the daemon is up, at every start and to a daemon that is already running, and the daemon reports ready only when they are applied. With nothing running the daemon starts what it had before it applies, saying first what the apply will change. A start whose files cannot be applied fails, leaving what was serving as it was. ([#934](https://github.com/muruhq/muru/issues/934))
- Added `muructl daemon reset`, which puts a daemon back to nothing with everything of it stopped: it removes the state store and what releases left (environments, bytecode, static directories, the upload spool) after listing what goes and what stays and asking, keeps the configuration file, and keeps application data and logs unless `--data` and `--logs`. It is refused while a daemon, an edge or a host of the instance runs. ([#935](https://github.com/muruhq/muru/issues/935))
- Added named deployments. A `deployment` key at the top of an applied file names a set of applications, hosts, routes and the rest that is applied, pruned and removed together; files without one, and what commands make, belong to `default`. Only its owner changes an object, a named deployment takes one from `default` by declaring it, and nothing is removed while a route of another deployment names it. `muructl deployment list` shows the deployments, `muructl deployment remove NAME` removes one as a unit, and `muructl render --deployment NAME` writes the key. ([#936](https://github.com/muruhq/muru/issues/936))
- Added export by deployment: `muructl deployment export NAME` writes one deployment with its `deployment` key, `--dir DIR` a file for each deployment into an empty directory, which applies back without changes, and `--app APP --as NAME` one application under a deployment key, for moving it out of `default`. With no name, a daemon that has named deployments says to name one. ([#937](https://github.com/muruhq/muru/issues/937))
- Added `muructl daemon restart`, which re-executes the daemon in place from the `muructl` it runs so that the settings read only at start take effect: hosts and the edge keep serving, the daemon keeps its pid, a service manager sees a reload, and the files of `--apply` are not applied again. It is refused when the installed `muructl` is of another version, which `muructl daemon upgrade` is for. `muructl daemon config set`, `unset`, `edit` and `replace` take `--restart`, which restarts the daemon when the change needs it, and a reload's JSON lists the settings that wait for a restart as `stale`. ([#940](https://github.com/muruhq/muru/issues/940))
- Added two MCP tools for the daemon's own configuration file: `daemon_config` shows or checks it, and `set_daemon_config` sets one key or takes it out, with `restart` to restart the daemon in place when the change needs it. `muructl daemon config show`, `check`, `set` and `unset` take `--json`. ([#941](https://github.com/muruhq/muru/issues/941))
- Added the deployment of each object to `muructl app list`, `host list`, `route list`, `upstream list` and `overlay list`: a DEPLOYMENT column once any object belongs to a named deployment, `--deployment NAME` to list one deployment's, and `deployment` in their JSON and the admin API. `muructl deployment show NAME` prints one deployment as its files would state it, and `muructl deployment remove NAME --data` removes the data directories of the applications it removes, listed with their sizes before it asks. ([#943](https://github.com/muruhq/muru/issues/943))
- Added `muructl doctor`, which checks Muru itself: it lists every socket and file of an installation with what it is for, who owns it and its condition, checks the registry, the locks, the paths, the store, the releases, the edge, the versions and the disk against one another, and names the command that puts a failure right. `muructl doctor store` checks the state store read-only, with `--dump-schema` to print its schema and `--copy FILE` to take a consistent copy while the daemon runs, and `muructl doctor timeline` merges the last events, the daemon's last log lines and each process's start in order. All read and never change anything, work with no daemon, and take `--json`; the first two exit 1 when a check fails. `muructl debug bundle` carries what doctor finds, which `muructl doctor --bundle FILE` prints on another machine, and the MCP tool `doctor` runs it for an agent. ([#950](https://github.com/muruhq/muru/issues/950))
- Added the surge allowance to the node's budget: each group of each release that takes traffic is granted room for as many workers over its count as its `max_surge` says, or as many as the budget has room for, and that room counts as held, so a node at its budget no longer goes over it each time a worker is replaced. `muructl daemon status` shows it as workers held for swaps and `muructl release show` says when a group has less than its `max_surge`. With no room, a recycle stops the old worker first when `max_unavailable` allows it and otherwise waits, with a `worker.swap_waiting` event naming the limit. A release that takes no traffic, held or kept warm, is granted none and replaces its workers by stopping the old one first. ([#960](https://github.com/muruhq/muru/issues/960))
- Added a `budget` check to `muructl doctor`, which says where the node's memory limit comes from, the daemon's configuration file or the daemon's own cgroup, and warns when there is none: every scale-out is then admitted and every release starts whatever memory the machine has. It names the two ways to set one, is a warning that does not fail doctor, and has `warning` true in the JSON document. The daemon's status carries the limit as `budget_memory` and `budget_memory_from`. ([#961](https://github.com/muruhq/muru/issues/961))
- Added `muructl deploy --initial-processes N` (and `NAME=N` for one worker group): the count a release starts with, where that is fewer than the `processes` it is declared with. The node's budget checks the deploy at it, the release keeps it while it takes no traffic, and once it serves it takes its `processes`, or what its scaling policy says, as the budget admits the workers. `DeployRequest` carries it as `initial_processes` and `group_initial_processes`, and `muructl release show` gives it. ([#964](https://github.com/muruhq/muru/issues/964))

### Changed

- The daemon's configuration file and the files `muructl apply` reads each refuse the other's tables. A daemon does not start or reload with an application, host, route, upstream or overlay in its file, which it read and ignored without a word, and an apply fails on a table of the daemon's own configuration, such as `[[listener]]` or `[limits]`, which it skipped with a warning or none. An applied condition with the name of one the daemon's file defines is refused, as a client class or a rate limit is. The configuration reference has a page and a JSON Schema for each file, `deployment.schema.json` for applied files. ([#862](https://github.com/muruhq/muru/issues/862))
- Changed `muructl restart --all` to one call of the admin API that the release's host carries out, where the command used to restart each worker itself. `--group NAME` no longer needs `--all`, `--cancel` ends a restart under way, and `--force` is for one worker and is refused with `--all` and `--group`. The command prints how many workers were marked and that the restart has finished, in place of a line for each worker. ([#871](https://github.com/muruhq/muru/issues/871))
- An application's own settings are now declared in one file of an apply: a second file that sets any key of its `[app.NAME]` table is refused, where the later file's value replaced the earlier one's without a word. Releases of one application still add up across files. ([#925](https://github.com/muruhq/muru/issues/925))
- An apply that adds more than one release of an application now needs the application's `serving` key to say which serves, and is refused without it (or `--hold`), where the last release in id order served. An apply that adds one release still gives it the traffic. ([#926](https://github.com/muruhq/muru/issues/926))
- A daemon's edge answers paths under `/_muru/preview/` itself whether or not detours are enabled, and `muructl deploy --hold` and `muructl apply --hold` say that `muructl preview APP@RELEASE` previews a held release. ([#928](https://github.com/muruhq/muru/issues/928))
- `muructl config` is now `muructl deployment` (`deployment export`, `deployment show` and `deployment diff`), since it reads what the daemon serves and not the daemon's own configuration, and the MCP tool `config` is `deployment`. A file for `muructl apply` kept beside a project's code is named `muru.deploy.toml` by convention, in place of `muru.daemon.toml`. ([#931](https://github.com/muruhq/muru/issues/931))
- `muructl render` now needs `--release ID`: the id of a release written for a file is the author's to choose, such as a date or a commit, where it defaulted to `r1`. ([#932](https://github.com/muruhq/muru/issues/932))
- An apply no longer undoes a rollback on its own: after `muructl rollback`, an apply whose `serving` key still names the release rolled back from is refused, until the key names another release or that release is promoted again by command. An apply that moves traffic away from a release a command made serving says so in its plan, a plan names each setting it removes from an application, and `muructl apply --prune` leaves the release a rollback restores for a later prune, where it removed it. ([#933](https://github.com/muruhq/muru/issues/933))
- `muructl apply --prune` now reaches only the deployments the files name, and `--prune=all` every deployment, `default` among them; the same goes for `--prune` beside `--apply` at start. For a node whose files name no deployment, `--prune` leaves any named deployment alone. `muructl app set` and `muructl app unset` are refused on an application a named deployment owns, and warn when applied files wrote the application's settings last. ([#936](https://github.com/muruhq/muru/issues/936))
- `muructl deployment show` takes a deployment's name as its argument, and one application with `--app APP`, as `muructl deployment export` does. The MCP `deployment` tool takes `deployment` beside `app`. ([#943](https://github.com/muruhq/muru/issues/943))
- The layout of the run directory and where the daemon's runtime files are changed, with nothing carried over. Stop a daemon of an earlier version with `muructl daemon stop --shutdown` before starting this one: `muructl daemon upgrade` refuses to upgrade it in place, and a daemon refuses to start beside an edge or releases an earlier version left running. An instance still running under an earlier version is not listed by `muructl instance list`. `muructl release show` prints the release's `number`, a named worker group's sockets are named by the group's place instead of its name, `muructl run` writes its pid file under the state location, and the state store's schema version is 22. ([#948](https://github.com/muruhq/muru/issues/948))

### Removed

- Removed `muructl detour preview`, which `muructl preview` replaces, the `link` action of the MCP `detours` tool, which the `preview` tool replaces, the admin API's `PreviewDetour` call, which `PreviewRelease` replaces, and previews of an upstream as `upstream:NAME`. ([#928](https://github.com/muruhq/muru/issues/928))

### Fixed

- Fixed `muructl apply` dropping the settings on an application's own table (`env`, `processes`, `threads`, `sync_threads`, `concurrency`, `max_requests`, `max_lifetime`, `timeouts` and `memory`) before they reached the daemon, so a file that declared them applied without them. ([#925](https://github.com/muruhq/muru/issues/925))
- Fixed `muructl release remove` removing a release that applied files declare, which the next `muructl apply` then created again and gave the application's traffic in place of a newer release. It is now refused as `muructl release prune` leaves such a release, unless `--force` is given. ([#926](https://github.com/muruhq/muru/issues/926))
- Fixed `muructl render` writing a relative interpreter path from the source's settings as it was, which an applied file then took from its own directory: it is now written under the source, so the file means the same wherever it is kept. ([#927](https://github.com/muruhq/muru/issues/927))
- Fixed a daemon started after `muructl daemon stop` keeping the listeners of the edge it took over, whatever its configuration file said, until the next reload. A start now reads the file as a reload does and replaces the edge when the listeners differ. ([#930](https://github.com/muruhq/muru/issues/930))
- An apply with `--prune` and `muructl deployment remove` are refused while anything that stays names something they would remove, whichever kind of object names it: a host's rate limits, a rate limit's and a worker group's client classes, a route's fallback and auth upstreams and its traffic, and everything an overlay names, where only part of what a route names was checked. `--prune=all` no longer leaves a route the files keep on a host it removes. The refusal names the deployment that holds the reference. ([#944](https://github.com/muruhq/muru/issues/944))
- A start with `--apply` that fails with nothing serving, as on a first start, leaves no edge behind: files that cannot be applied fail the start before a listener is bound, a release that does not start stops the edge with the daemon, and the message says which happened. An edge was left listening with nothing to serve. ([#945](https://github.com/muruhq/muru/issues/945))
- An instance that ran for more than three days on macOS disappeared from `muructl instance list` and lost its lock, its pid file and the records a restarted daemon takes its edge and releases over from, because macOS deletes untouched files under `/tmp` by age. The run directory now holds sockets and nothing else: every file a running daemon or `muructl run` keeps is in `run` under the state directory, and the registry of running instances is in the state location under your home directory. A release whose application name and release ID were long no longer fails to start for a socket path over the platform's limit: a host's sockets are in a directory named by the release's number, and no socket's path carries a name. ([#948](https://github.com/muruhq/muru/issues/948))
- Fixed the events a release's host raises while the daemon is stopped, restarting or being upgraded, which were lost: the host now holds the last 256 and sends them to the daemon that takes it over, which records each with the time it happened, counts it in the metrics and delivers it to the sinks, and a `host.events_dropped` warning says how many were dropped past that. The `worker.started` and `worker.ready` events of a release's first workers, raised before the daemon had connected, are recorded as well. ([#965](https://github.com/muruhq/muru/issues/965))
- Fixed a worker replaced while the daemon is stopped, restarting or being upgraded: the edge went on routing to the old worker's socket, so a release with one worker answered nothing until the daemon was back, and the daemon that started next could not take the release's host over, started a second one and left the first running. The host now makes the new worker reachable at the path the edge has, and the daemon asks a host it takes over which sockets its workers listen on. ([#981](https://github.com/muruhq/muru/issues/981))
- Fixed an event a release's host raised in the moment the daemon stopped, restarted or was upgraded, which could be lost: the host now holds each event until the daemon has told it the event is recorded and sends the rest to the daemon that follows, which records each once. ([#982](https://github.com/muruhq/muru/issues/982))
- Fixed a daemon that stalled for long enough that a release's host closed its connection to it: the daemon never connected again, so it heard nothing more from that host, the edge was not told of workers replaced since, and `muructl restart --all` waited to its timeout. The daemon now connects again and is sent the host's state and the events it held, and a worker replaced while the daemon does not answer is reached by the edge meanwhile. ([#983](https://github.com/muruhq/muru/issues/983))
- Fixed requests answered 502 when a worker was replaced while the daemon was stopped, restarting or being upgraded, about two for each worker under load: a worker that is stopping now tells the edge it did not start a request sent to it in that moment, and the edge sends the request to the worker that replaced it. ([#986](https://github.com/muruhq/muru/issues/986))
- Fixed the socket file of a replaced worker, which was left in the release's socket directory until the release stopped, one for every worker replaced: the host now removes it when the worker has exited. ([#987](https://github.com/muruhq/muru/issues/987))
- Fixed `muructl run` and `muructl serve` hearing nothing more from their host once its connection to them had ended, which a run or serve that stalled for long enough caused: they now connect again, as the daemon does, and are sent the host's state and the events it held. ([#988](https://github.com/muruhq/muru/issues/988))
- Fixed the message and the event of a pin to one worker, which said "1 workers". ([#989](https://github.com/muruhq/muru/issues/989))

### Security

- A release is previewed only with its preview secret: the `Muru-Preview` header and the `muru_preview` cookie carry `RELEASE.SECRET`, a release's ID alone previews nothing, and every preview that is not honoured is answered alike, with `muru-preview: ignored`. The edge removes the header and the cookie from requests before an application or an upstream sees them, and the secret is in no listing, event, log, bundle or copy of the state store. ([#928](https://github.com/muruhq/muru/issues/928))
- A sticky cookie is honoured only for the serving release, a release or upstream the route's traffic policy names, and a release in its sticky grace. A `muru_release` cookie naming a release deployed with `--hold`, or an upstream of another route, used to be honoured. ([#955](https://github.com/muruhq/muru/issues/955))

### Documentation

- Added an explanation page, "Three kinds of configuration", on what project settings, the daemon's configuration and deployments each say and where a release's settings come from, and a how-to, "Commands and files", on running a node by command, from files or both, on moving an application from commands to files, and on several deployments on one node. ([#450](https://github.com/muruhq/muru/issues/450))
- Added a how-to, "Upgrading in place on a host with limited memory", on moving an application to a new release on a node whose budget cannot hold two full copies: the new release started held with one worker, a canary approved a step at a time, and the pins that grow one release and shrink the other at each step. ([#958](https://github.com/muruhq/muru/issues/958))
- Added a how-to, "A worker that needs a resource to itself", for an application that can run only one copy at a time: taking the resource in the worker after the fork, a release of one worker with `max_surge = 0` and `max_unavailable = 1`, under which every replacement stops the old worker first, and a deploy by hand that stops the old release before the new one starts, with what to do when the new release does not start. ([#959](https://github.com/muruhq/muru/issues/959))


## 0.1.0a36 (2026-11-25)

### Added

- Added `MURU_WORKER_ID`, the worker's index within its group, to each worker's environment, and `MURU_DEVELOPMENT=1` with the new `muru.context().development` to a development run (`muructl run` without `--allow-public`, and a detour). The environment variables reference now lists these and the variables a managed server's instances are given, `MURU_HTTP_BIND`, `MURU_SERVER_INDEX` and `PORT`. ([#852](https://github.com/muruhq/muru/issues/852))
- Added `muructl proto`, which writes out the admin API's `.proto` files
  this muructl was built from (`export`, with `--descriptor-set` for a
  compiled descriptor set), checks a copy against them (`status`), and
  prints or lists them, so a client's stubs come from the release
  installed. ([#858](https://github.com/muruhq/muru/issues/858))
- `[tool.muru.run]` (and `[run]` in `muru.toml` and `muru.local.toml`) took
  `tracing`, so a project could trace every `muructl run` and nothing else,
  and `muructl run` and `muructl detour run` gained `--tracing` and
  `--no-tracing`. ([#860](https://github.com/muruhq/muru/issues/860))
- Added release metadata: `muructl deploy` records the commit, the branch or tag, and whether the checkout had changes when the source is a git checkout, and `--metadata KEY=VALUE` records more, such as `url` and `description`. `release list` shows the commit, `release show`, `--json`, the dashboard and the `release.created` event show the rest, and `config export` writes it as a release table's `metadata`. ([#866](https://github.com/muruhq/muru/issues/866))
- An application held release settings of its own, which every release
  deployed after they were set took over the source's `[tool.muru]` and
  under the deploy's flags: variables, secrets by reference, worker counts,
  recycling, the host's timeouts and the memory policy. `muructl app set`,
  `app unset` and `app show` managed them, `[app.NAME]` in a file given to
  `muructl apply` took the same keys, `muructl config export` wrote them,
  and the MCP tools `app_settings`, `set_app_settings` and
  `unset_app_settings` ran the same commands. ([#899](https://github.com/muruhq/muru/issues/899))
- `source:` and `source:SUBDIR` named the release's source directory, or a
  directory in it, in a static entry's `dir`, `--static` and
  `sendfile_roots`, beside `static:` and `media:`. A plain relative path
  meant the same, and both were recorded by place, so `muructl config
  export` wrote `source:SUBDIR` rather than the absolute path one source
  resolved to. ([#900](https://github.com/muruhq/muru/issues/900))
- Added `muructl detour run --mounts release`, which serves a detour with the serving release's mounts, and a warning as a detour opens for each of its checkout's mounts that differs from the serving release's, which were otherwise changed silently. ([#907](https://github.com/muruhq/muru/issues/907))
- Added path-scoped detours: `muructl detour run --path PREFIX` (or `--mount NAME`) and `muructl detour traffic --path PREFIX` make a detour take only the requests under those client URL paths, for previews and every traffic choice alike, leaving the rest to the serving release, and `--all-paths` takes every path again. Two detours of one application may take all of it under paths that do not overlap. ([#909](https://github.com/muruhq/muru/issues/909))
- Added `strip_prefix` to routes: the leading part of a route's path where the application lives, which an application's release gets as `SCRIPT_NAME` with its mounts matched against the rest of the path, and which an upstream, a managed HTTP release or a detour gets as `X-Forwarded-Prefix`, with the rest of the path as the path sent. ([#910](https://github.com/muruhq/muru/issues/910))
- Added a wait at the edge for a managed server whose every instance is starting again: a request now waits up to the queue timeout for an instance to answer and is sent as soon as one does, instead of failing on a refused connection, so a release with one instance no longer fails the requests that arrive while it restarts. Too many waiting requests are answered 503 `upstream_starting`. ([#919](https://github.com/muruhq/muru/issues/919))

### Changed

- A managed server's instance that exits, or that a restarted daemon finds gone, is now out of service until it is started again and answers its readiness probe, rather than taking requests from the moment its process starts and being set aside after three refused connections. A `server.ready` event says when it takes requests again, and a warning says when it did not answer within the readiness timeout and takes them all the same. ([#917](https://github.com/muruhq/muru/issues/917))

### Removed

- A deploy took nothing from the release before it: a setting given by flag
  applied to that release alone, a source without static entries served
  none of another source's files, and the interpreter never came from an
  earlier release. Settings meant to last go on the application, with
  `muructl app set` or `[app.NAME]`. `muructl deploy --fresh`, the deploy
  request's `fresh`, the deploy plan's `settings_from` and the layer
  `the previous release` were removed. ([#861](https://github.com/muruhq/muru/issues/861))

### Fixed

- Fixed an upstream address, or a managed server's instance, that was ejected while another address served never being tried again: once its ejection is over it now takes its one trial request at its turn and is back in service when it answers. ([#905](https://github.com/muruhq/muru/issues/905))
- Fixed applications reached only through a default host with no names, through hosts whose names are all patterns, or as a static route's fallback having no URL: `muructl open`, `muructl detour preview`, `--open-preview`, the MCP `detours` tool and the dashboard now give the default host's listener addresses and the fallback's route, `detour preview --header` works whatever the hosts are, and an application behind pattern names says to give the host a canonical name or pass one with the new `--name`. Preview links are now checked to reach this machine, as `muructl open`'s are. ([#908](https://github.com/muruhq/muru/issues/908))
- Fixed a detour's toolbar refusing its files and records with 403 when the page was reached by a name the daemon routes to the detour but had not told the run: the default host's names, wildcard and pattern names, and names added after the detour opened. A detour's toolbar now answers any host name, and still refuses another site's pages. ([#911](https://github.com/muruhq/muru/issues/911))
- Fixed a detour's toolbar being unreachable (404 `no_route`) when its application is routed at a sub path such as `/app`: the toolbar now lives under the route, at `/app/_muru/toolbar/`, with or without the route's `strip_prefix`. ([#912](https://github.com/muruhq/muru/issues/912))
- Fixed `muructl apply` describing a static route's change as `to ` with nothing after it: the line now names the directory and the fallback, as `static DIR, else APP`. ([#915](https://github.com/muruhq/muru/issues/915))
- Fixed a re-adopted managed server reporting an instance that exited while no daemon ran twice, once as gone and again as a fresh exit: the `release.adopted` event now says how the instance ended and when it is started again, and the exit is not reported a second time. ([#916](https://github.com/muruhq/muru/issues/916))
- Fixed `muructl config export --app NAME` leaving out a static route whose `fallback` sends requests to the application, and the route's host: the exported file now carries every route that reaches the application. ([#918](https://github.com/muruhq/muru/issues/918))
- Fixed a managed server's instance that exited taking requests until the daemon's next check noticed, up to several seconds when a process it left behind still held its output: its relay now reports the end at once, so the instance is out of service, and requests to a lone instance wait for it, from the moment it ends. ([#922](https://github.com/muruhq/muru/issues/922))

### Security

- A detour's toolbar is now shown only on pages reached by the detour's preview, and its `/_muru/toolbar/` paths answer only previewed requests: a client that `muructl detour traffic all`, `share=N` or `class=NAME` sends to the detour gets the page without the toolbar and can no longer read the run's request records. ([#913](https://github.com/muruhq/muru/issues/913))

### Documentation

- The comments of the admin API's `.proto` file, which `muructl proto`
  gives out, described each call and field without citing the design
  specification. ([#902](https://github.com/muruhq/muru/issues/902))
- Corrected the documentation of what a route's path does: it selects requests and does not set `SCRIPT_NAME`, and a mount's path is a URL path from the host's root unless the route that reaches the release has `strip_prefix`. ([#906](https://github.com/muruhq/muru/issues/906))


## 0.1.0a35 (2026-11-24)

### Added

- The daemon's edge reaches a detour over HTTP/2 for gRPC calls and over HTTP/1.1 for everything else, WebSockets included, chosen request by request, so a detour serves whatever its application serves. ([#875](https://github.com/muruhq/muru/issues/875))
- Added `detours = true` in the daemon's `[daemon]` table, which lets a development run on the same machine serve an application through the daemon's routing as a release of kind `detour` for as long as it runs. A system daemon refuses the setting. ([#876](https://github.com/muruhq/muru/issues/876))
- The daemon's edge leaves a detour's responses as its run made them: no error override or error page replaces them, so tracebacks reach the browser; a request has no deadline and its response may pause for up to an hour, so a breakpoint holds it; the run is never taken out of service for failing; and the WebSockets open through a detour close when it ends. ([#877](https://github.com/muruhq/muru/issues/877))
- Added `muructl detour run`, development mode served through a local daemon's edge as a release of kind `detour` of the application, for as long as it runs: reload, the toolbar, tracebacks and `--single` work as under `muructl run`, the run serves on a Unix socket in its own directory with no port, it opens its detour again when the daemon restarts, and Ctrl-C ends it. The `[run]` table is read as `muructl run` reads it, its listener, TLS, `hosts` and `compression` keys not used. ([#878](https://github.com/muruhq/muru/issues/878))
- Added `muructl detour traffic [DETOUR] preview|all|share=N|class=NAME` and `--traffic` on `muructl detour run`: a detour takes previews only by default, and the other choices are an overlay named `detour:APP` that the detour owns, listed by `muructl overlay list` with the source `detour` and ended with the detour. `all` and `share` wait for a rollout of the application to end. ([#879](https://github.com/muruhq/muru/issues/879))
- Added `muructl detour preview [DETOUR]` and `--open-preview` on `muructl detour run`: a one-time entry link, valid for a minute, gives a browser a preview cookie carrying a secret the daemon made for the detour, and leads to the application's address; `--host`, `--list`, `--print` and `--header` give another host's link, a link for each address, a link to print, or the `Muru-Preview` header for curl. `/_muru/preview/leave` leaves preview, and a cookie of a detour that has ended is let go. ([#880](https://github.com/muruhq/muru/issues/880))
- A detour's requests are counted under its release with the group `detour`, so they show in `muructl metrics`, the access log and the dashboard beside the application's, and conditions, rollout gates and the autoscaler leave them out. ([#881](https://github.com/muruhq/muru/issues/881))
- Added `muructl detour list`, with `--json`, which lists a daemon's open detours with their application, release, label, pid, traffic and directory and never a secret; `muructl instance list --kind detour`, where a detour's run is listed with the tag `detour:` and its short ID, which `--instance` takes; and the MCP tools `detours`, which lists detours and gives an entry link with the `Muru-Preview` value, and `detour_traffic`. ([#882](https://github.com/muruhq/muru/issues/882))
- `muructl detour traffic` takes `--for DURATION`, or `--until TIME` with `--timezone`, after which the detour goes back to preview on its own, as do the MCP `detour_traffic` tool with `for`; `detour list`, `release list` and the dashboard show when a timed choice ends. ([#891](https://github.com/muruhq/muru/issues/891))

### Changed

- The development toolbar's files and data moved under `/_muru/toolbar/`:
  the script and stylesheet, each request's record and panels, the
  summaries by ID and the history. A development run still reserves every
  path under `/_muru/`, and answers any other path there with 404. ([#872](https://github.com/muruhq/muru/issues/872))
- When a command could have reached more than one instance, its messages
  listed every development run inline with its admin socket's path. They
  now give the short `--instance` value `muructl instance list` shows, say
  how many runs there are where there are several, and list candidates one
  to a line, at most five, only where a choice is needed. ([#885](https://github.com/muruhq/muru/issues/885))

### Fixed

- `muructl command run` and `muructl exec` with no development run up
  ignored `data_dir` in the run table and `muru.local.toml`, so a
  migration run before the first `muructl run` used a different data
  directory from the run's. They now use the same one. ([#859](https://github.com/muruhq/muru/issues/859))
- `--instance` and `MURU_INSTANCE` reached only named instances, while
  `muructl instance list` showed unnamed ones as `run:9080` or a daemon's
  short ID. They now select a running instance by the name the list shows,
  the start of its ID, its label or its application, and refuse an
  ambiguous value with each candidate and what to pass for it. `--label` on
  `muructl run`, `serve`, `daemon start`, `daemon run` and `up` sets the
  label, a command that chose among several instances says which it
  reached, and every MCP tool that reaches an instance takes an `instance`
  argument.
  A `muructl` command run inside an instance, such as by its web
  application, reaches that instance unless told otherwise, and the tag
  every process of an instance carries is now `MURU_INSTANCE_TAG`, so
  `MURU_INSTANCE` only ever names the instance a person chose. ([#868](https://github.com/muruhq/muru/issues/868))
- The edge takes the request ID a trusted proxy gives in `X-Request-ID`, of 1 to 200 visible ASCII characters, in place of one of its own, as the access log, error pages and the application's `muru.request_id` then show, so a proxy's records and Muru's match. ([#890](https://github.com/muruhq/muru/issues/890))
- A WebSocket a client opens over HTTP/2, as a browser on HTTPS may, reaches an `http1` upstream, a managed HTTP release or a detour as the HTTP/1.1 handshake the server expects, where it was sent as a CONNECT and refused. ([#892](https://github.com/muruhq/muru/issues/892))
- A gRPC call through an `h2c` or `h2` upstream reaches the server as the client made it: its request body streams, so client streaming and bidirectional calls are answered as they go, and `te: trailers` is kept, without which grpcio servers refused every call. ([#893](https://github.com/muruhq/muru/issues/893))

### Security

- Updated the url library the edge uses, through ammonia, to 2.5.9, for
  RUSTSEC-2026-0592. ([#887](https://github.com/muruhq/muru/issues/887))


## 0.1.0a34 (2026-11-22)

### Added

- Added an application data directory shared by every release, given to the
  release's host, workers and commands as `MURU_DATA_DIR`, with a media part
  (`MURU_MEDIA_DIR`), which is a file hint root of every mount and is named
  `media:` in `sendfile_roots` and static entries, and an uploads part
  (`MURU_UPLOADS_DIR`), never served and where `upload.save()` now puts a
  file by default. It is `STATE/data/APP` under the daemon (`[app.NAME]
  data_dir`, `media_dir` and `uploads_dir` move it), `runs/NAME-HASH/data`
  in the user state directory under `muructl run` (`--data-dir`), and a
  volume named with `--data-dir` under `muructl serve`; `muructl data show`,
  `muructl data check` and `muructl status --app` report it, and `muructl
  app remove --data` removes it.
  ([#849](https://github.com/muruhq/muru/issues/849))
- Added a directory of each release's own for built static files, given as
  `MURU_STATIC_DIR` and named `static:` in a static entry, so
  `collectstatic` run as a `before_fork` gate never writes into a shared
  source directory: `STATE/static/APP/RELEASE` under the daemon, made empty
  with the release and removed with it, beside the run's data directory
  under `muructl run`, and `staticfiles` in the project under `muructl
  serve` (`--static-dir`).
  ([#850](https://github.com/muruhq/muru/issues/850))

### Changed

- On a terminal, `muructl status --processes` fits the terminal's width:
  figure columns empty in every row are left out, a long WHAT is cut with
  an ellipsis, columns that still do not fit are left out and named, and
  the instance's figures wrap. A daemon's state directory is on a line of
  its own above the table, and in `--json` as `state_dir`, so the daemon's
  row is `user daemon` or `system daemon`. ([#840](https://github.com/muruhq/muru/issues/840))
- `muructl status --processes` names a managed server's instance by the
  program its command runs, such as `gunicorn`, rather than its
  interpreter, and lists the processes the instance started, such as
  gunicorn's workers, without `--all`, under the role `server-worker`. ([#841](https://github.com/muruhq/muru/issues/841))
- A relative `sendfile_roots` entry is now taken from the release's source
  directory, in `[tool.muru]`, in `--sendfile-root` and in an applied
  release table alike, and must be a directory there when the release is
  deployed or `muructl run` starts; a root may be a symbolic link, and is
  opened afresh when it is pointed somewhere else.
  ([#847](https://github.com/muruhq/muru/issues/847))
- A path hint (`X-Muru-Sendfile`, or `X-Sendfile` in compatibility mode)
  from an application Muru's workers serve is now opened by the worker as
  the application's user, within the mount's `sendfile_roots`, and handed to
  the edge open, so the edge's user needs no access to the file and one
  written `0600` is served; it keeps Range, conditional requests, ETag,
  Last-Modified and HEAD, and now gets a precompressed `.br`, `.zst` or
  `.gz` variant beside the file as a static route does.
  ([#848](https://github.com/muruhq/muru/issues/848))
- The data directory, the uploads part and any directory containing either
  are refused as a `sendfile_roots` entry or a static directory, and `data:`
  and `uploads:` with them, and `muructl run` no longer says that nothing is
  persisted. ([#849](https://github.com/muruhq/muru/issues/849))

### Fixed

- A daemon adopting a release whose log relay was just replaced finds the
  relay, where before it could read the relay's record while it was being
  rewritten and take the release for one with no relay. The daemon's other
  records, its pid file, its instance ID, the run's `pid` file and a
  serve's `serve.json` are written the same way, whole or not at all. ([#833](https://github.com/muruhq/muru/issues/833))
- In a development run, the GIL stall timeout again answers every request
  the stalled worker held at once, `502` with the reason `worker_stalled`.
  A request that reached the worker while the GIL was held had waited for
  the worker to be killed and was answered `worker_crashed`. ([#836](https://github.com/muruhq/muru/issues/836))
- A daemon listener that cannot bind its address names the program and pid
  holding it, as `muructl run` does, when that program is not Muru's, and
  so does a listener a reload adds. ([#837](https://github.com/muruhq/muru/issues/837))
- When a run reloads, the lines the new release's workers write while they
  start, such as those of `post_fork` and `on_ready` hooks, are printed
  before `switched to release rN`, rather than sometimes after it and after
  the old release's `on_drain` lines. ([#838](https://github.com/muruhq/muru/issues/838))
- After a settings file changes under `muructl run`, a setting only a
  restart applies is named once, against the file it changed in. A later
  reload no longer names it again against whichever settings file changed
  last. ([#839](https://github.com/muruhq/muru/issues/839))
- The GIL stall timeout answers an ASGI request that reached the worker
  while the GIL was held at once too, `502` with the reason
  `worker_stalled`, rather than when the worker is killed with
  `worker_crashed`. Two such requests no longer hold up every other
  connection to the worker until the GIL is free. ([#842](https://github.com/muruhq/muru/issues/842))
- The host logs `preloaded APP in N ms` once the application is imported
  and before its `on_load` hook runs, with N the import's time alone, so
  the hook's output follows the line rather than coming before it. A
  hooks module's `on_load` and `pre_fork` each get a line of their own
  once they return, such as `on_load hook ran in 500 ms`.
  `muru_release_load_seconds` still counts the `on_load` hook. ([#846](https://github.com/muruhq/muru/issues/846))

### Security

- Static files and files named by `X-Muru-Sendfile` are now opened beneath
  their directory's open descriptor and read from that open file, so nothing
  that can write inside the directory can swap a path for a symbolic link
  and lead the edge out of it between a check and the open; a symbolic link
  inside is followed only when its target is relative and stays inside, so
  an absolute link is no longer served even when it names a file inside the
  directory. ([#847](https://github.com/muruhq/muru/issues/847))


## 0.1.0a33 (2026-11-20)

### Added

- Every Muru instance on a machine, a daemon, a `muructl run` or a `muructl serve`, registers itself in one registry per user, in `registry` in the user's default runtime location whatever its run directory, with one entry each that only its owner writes and that is live while its owner holds a lock on it. A daemon keeps its instance ID in its state directory, `muructl status --json` reports the ID and the hostname, and `muructl cache` reads what each live instance uses from its entry. ([#805](https://github.com/muruhq/muru/issues/805))
- Added `muructl instance list`, which lists every Muru instance on the machine, daemons, development runs and serves, from the instance registry, each `running`, `detached` or `stale` with its pid, uptime, listeners, dashboard and where it works from, and with `--orphans` the Muru processes no live instance accounts for, exiting 1 when there are any; `--label`, `--kind`, `--all-users` and `--json` narrow and shape it, the read-only MCP tool `instances` returns it, and `muructl status` with nothing listening says how many instances it shows. ([#807](https://github.com/muruhq/muru/issues/807))
- A port another instance of Muru's holds is named as that instance when a bind fails, in `muructl run`, `muructl serve`, the daemon's listeners and a dashboard's address, `port 8000 on 127.0.0.1 is in use by the development run of shop in ~/src/shop (pid 4123, dashboard http://127.0.0.1:8001/)`, before falling back to lsof or ss, `muructl daemon start` refuses an address a running instance holds before it starts anything, and `muructl instance list --ports` lists the ports every instance uses or is configured to use, with the clashes between them. ([#808](https://github.com/muruhq/muru/issues/808))
- Added `muructl instance prune`, which removes stale instance registry entries and stops orphaned Muru processes, SIGTERM and after a grace period SIGKILL, each pid checked by its start time first so a reused pid is never signalled, after listing what it will do and asking; a detached daemon's edge and hosts are left unless `--detached`, and `--label`, `--instance`, `--entries-only`, `--grace`, `--dry-run`, `--yes` and `--json` narrow and shape it. ([#809](https://github.com/muruhq/muru/issues/809))
- Added named daemon instances: `muructl instance create NAME --listen ADDRESS` defines one in the configuration area, with an `instance.toml` and its own `muru.toml`, `--instance NAME` or `MURU_INSTANCE` on the daemon's commands puts every location under `instances/NAME` so `muructl daemon start --instance dev` needs nothing else, `muructl instance list` shows a defined instance that is not running as `stopped`, `muructl instance remove` removes one, with `--state` its state and logs too, and a systemd template unit, `muru@.service`, runs one by name. ([#810](https://github.com/muruhq/muru/issues/810))
- Commands that talk to a daemon reach a named instance by `--instance NAME`, by `MURU_INSTANCE`, or by `instance = "NAME"` in the checkout's `muru.local.toml`, a key of that file alone, with no machine-wide current instance; a development run of the checkout still answers first what it can, saying so, a change sent to a named instance says where it went, `muru: deploying shop to instance dev (from muru.local.toml)`, with an `instance` field in `--json` output, `muructl mcp serve` settles its instance once at start, and the commands that work only on this machine's processes and files say so for an instance that is not on it. ([#811](https://github.com/muruhq/muru/issues/811))
- Added `muructl open`, which opens the current project's application, an application on a daemon, or with `--dashboard` an instance's dashboard, signed in, in the browser on this machine, a run's URL coming from its registry entry and a daemon application's from its routes, virtual hosts and listeners, best first and leaving out names that reach another machine; `--print`, `--list` and `--json` print the URLs instead, `muructl run --open` opens the application once the run answers, the dashboard lists each application's addresses, and the read-only MCP tool `urls` returns them. ([#815](https://github.com/muruhq/muru/issues/815))

### Changed

- A development run keeps its admin socket, its `pid` file and its releases' run directories in a directory of its own named by its instance ID, `RUNTIME/run-7f3a9c2e`, in place of `RUNTIME/runs/PORT` and a directory under the temporary directory, and `run.json` is gone: commands find runs through the instance registry, so a run killed outright is never reached, and two runs on one port on different addresses no longer collide. ([#805](https://github.com/muruhq/muru/issues/805))
- Every process of a Muru instance names its instance: a host's, a log relay's and a worker's process title ends with it in parentheses, `muru host shop@r3 (user)` or `muru worker blog@r1 default/0 (run:8000)`, a daemon started with its own `--state-dir`, and its edge, add its short instance ID, and every process the daemon, a run or a serve starts, and everything those start, has `MURU_INSTANCE_ID` and `MURU_INSTANCE` in its environment. ([#806](https://github.com/muruhq/muru/issues/806))
- `MURU_SOCKET` is read alongside `MURU_INSTANCE`, and setting both is refused, as giving `--socket` and `--instance` together is. ([#811](https://github.com/muruhq/muru/issues/811))
- A dashboard login link may carry `next`, a relative path under the dashboard to go to once signed in, which `muructl open --dashboard --request ID` uses. ([#815](https://github.com/muruhq/muru/issues/815))
- A managed server's instance is given its index as `MURU_SERVER_INDEX` in place of `MURU_INSTANCE`, which now names the Muru instance in the environment of every process Muru starts. ([#816](https://github.com/muruhq/muru/issues/816))

### Fixed

- A second daemon started on the state or run directory of one already running is refused before it touches anything, naming the daemon that has the directory, its pid and its admin socket, where before it took over the first daemon's admin socket and edge and left the first running but unreachable by `muructl daemon status` and `muructl daemon stop`. `muructl daemon start` reports the same refusal. ([#804](https://github.com/muruhq/muru/issues/804))
- `muructl instance prune` and `muructl instance remove` remove a stale registry entry even when another command is reading the registry at the same moment, where before they could leave it, saying its owner held its lock again. ([#818](https://github.com/muruhq/muru/issues/818))
- A daemon that restarts while `muructl instance prune` removes its stale registry entry registers afresh, where before it could run with no entry a command could find, or have its new entry removed by the prune. ([#819](https://github.com/muruhq/muru/issues/819))


## 0.1.0a32 (2026-11-19)

### Added

- A release with tracing on says at start-up where its wrapture configuration came from and what it instruments, `tracing on: wrapture configuration from [tool.wrapture] in ./pyproject.toml, instrumenting flask, sqlite3`, and when tracing cannot apply, a one-line warning that the release is served untraced, and why. ([#781](https://github.com/muruhq/muru/issues/781))
- A request that waits on a module another request in the worker is still loading for the first time now says so: its record's Timing panel has a "waiting for an import" row naming the module and the request loading it, `Server-Timing` has an `import_wait` entry apart from `import`, and the "modules loaded on first use" hint counts the wait too. ([#787](https://github.com/muruhq/muru/issues/787))
- The workers section of `muructl debug imports` says, for each import the host's load deferred, how many of the workers have loaded it so far: none, "the deferral is paying off"; some, loading on first use pays off; every one, the `preload_modules` advice. ([#793](https://github.com/muruhq/muru/issues/793))

### Changed

- `lazy_imports` and `import_report` now need unwrapt 1.0.0a5 or later in the project's environment, and a release with an older one starts without deferral or a report, with the two versions in the log.

### Fixed

- `muructl run` stops with an error naming the process that holds its dashboard's address, as it does for its HTTP port, rather than serving without a dashboard while the browser and the toolbar's links reach whatever holds it; the dashboard's banner names the run's project directory and start time. ([#750](https://github.com/muruhq/muru/issues/750))
- `overlay.warming` gives the overlay's `lead` as it declares it, "its window begins in 1m" for a lead of `1m`, where it said "in 59s" because the daemon sees the lead begin a moment late; a warm-up that begins later in the lead, after an apply or a restart, gives the time left. ([#756](https://github.com/muruhq/muru/issues/756))
- Fixed the workers section of `muructl debug imports`: its heading reads "Modules loaded for the first time since the fork, by the 2 workers that answered", and a private module such as `_osx_support` is never suggested for `preload_modules`; the suggestion names the nearest public module whose load contained it, or none. ([#763](https://github.com/muruhq/muru/issues/763))
- `muructl run`'s process title names its HTTP and dashboard addresses, `muru run shop 127.0.0.1:18631 dashboard 127.0.0.1:8081`, so a run can be found by its port, and the run prints its process id at start-up and writes it to `pid` beside its admin socket, for a script to stop the run it started. ([#764](https://github.com/muruhq/muru/issues/764))
- A promoted overlay is no longer activated again, by hand, by the webhook or by its trigger, which for a pin sent every request back to the release it promoted; it stays `promoted` until an apply changes or removes it. ([#776](https://github.com/muruhq/muru/issues/776))
- muructl prints a command's error as one line, `muru: error: MESSAGE: CAUSE`, on a terminal as it does elsewhere, where a terminal showed `Error:` with a `Caused by:` section; the guides' examples show the same line. ([#777](https://github.com/muruhq/muru/issues/777))
- The configuration reference and the error pages, overlays and client classes guides now state one rule for paths: a relative path in a file given to `muructl apply` is taken from that file's directory, and a release's own static directories and error pages from its source directory. `muructl apply` now does the same for an upstream's and a mount's `sendfile_roots` and a client class's `ja4_list`, which it sent as written. ([#778](https://github.com/muruhq/muru/issues/778))
- `muructl apply` refuses an overlay whose error page file does not exist, and an overlay activation or end the edge refuses no longer stands: by hand it fails and the overlay keeps its state, and by schedule or condition it is skipped with an `overlay.skipped` warning giving the edge's reason, where before the overlay was recorded as active though not in force. ([#779](https://github.com/muruhq/muru/issues/779))
- `muructl debug request` prints a capture's stack, and each of the worker's other threads, below its name with every line indented, where only the first line was; a value of several lines in a table a worker's panel adds keeps its lines in the toolbar and on the dashboard. ([#780](https://github.com/muruhq/muru/issues/780))
- Fixed a request that loads more than 200 modules on first use keeping the innermost loads and dropping the outermost, which left the Timing panel's "importing modules" row short and had the "modules loaded on first use" hint name the wrong module; the record keeps the first 200 loads to start, and the workers' section of `muructl debug imports` its first 2,000 the same way. ([#782](https://github.com/muruhq/muru/issues/782))
- Fixed a reload of `muructl run` for a changed `pyproject.toml` keeping the `[tool.muru]` settings the run started with: every reload for a changed settings file (`pyproject.toml`, `muru.toml`, `muru.local.toml` or the file `--settings-file` names, all of them now watched) reads the settings again and the new release starts with them, and a changed setting only a restart applies is named on a line of its own. ([#783](https://github.com/muruhq/muru/issues/783))
- `muructl debug imports` lists by default only the imports there is something to do about, naming under NOTES the module whose eager import keeps a row's saving at nothing, with `--all` for every row; the imports compiled extension modules make as they load are credited to them and never advised, and the summary counts modules rather than top-level packages. ([#784](https://github.com/muruhq/muru/issues/784))
- Fixed `muructl debug imports` advising to defer what a `preload_modules` entry imports, which undid the list: nothing loaded for an entry is advised to be deferred, its rows are noted `preload_modules`, and each entry's own load time is given on a line of its own. ([#785](https://github.com/muruhq/muru/issues/785))
- An import a module's `__lazy_modules__` or unwrapt's `lazy_modules` names that a load with `lazy_imports` off imported eagerly is no longer shown in `muructl debug imports` as already lazy with nothing to save: it keeps its cost, and the advice names the setting that is missing and where it is off; `--target` narrows the summary to the target, with the whole load's time beside it. ([#786](https://github.com/muruhq/muru/issues/786))
- Fixed the import report missing every module first loaded by a `from` import, Flask's own load among them: the import check now attributes what an import leaves through each module's loader and no longer loads modules itself, so the report counts them with their time and line, and advises a `from` import only in the project's own code when its load takes at least 10 ms. ([#788](https://github.com/muruhq/muru/issues/788))
- `muructl debug imports` no longer advises deferring an import its module uses as it loads, which saves nothing, and the workers section lists a deferred import used as the module deferring it loaded, with the line, advising the entry's removal. ([#789](https://github.com/muruhq/muru/issues/789))
- `muructl overlay promote` refused by the edge changes nothing and fails with the edge's reason, where before the promotion was recorded and the serving release switched though the edge kept the configuration it had, and an overlay whose end by schedule or condition the edge refuses raises an `overlay.end_refused` warning (`schedule.end_refused` for an application's schedule) with the edge's reason. ([#790](https://github.com/muruhq/muru/issues/790))
- A request waiting on a module another request in the worker is still loading is now shown as "waiting for an import" in the Timing panel, and as `import_wait` in `Server-Timing`, when it asked through `importlib.import_module`, as Django does to load views, not only with an `import` statement. ([#794](https://github.com/muruhq/muru/issues/794))


## 0.1.0a31 (2026-11-18)

### Changed

- An overlay whose `preconditions.probe` fails names the release it probed and the host it asked at, as in "its probe of shop@r2 failed: /healthz (as a preview, at host shop) answered 503 Service Unavailable", rather than the edge's listener. ([#758](https://github.com/muruhq/muru/issues/758))
- `muructl overlay promote` makes the release an overlay pins the application's serving release, as a deploy would, rather than writing a pin into the route that later deploys never moved and the next apply undid. It refuses an overlay that pins only some of the application's routes, a client class's route, or splits traffic, and it prints what to put in the applied files for the next apply to keep the promotion. `muructl release list` and `muructl scale status` show a release's share of each route that splits traffic on a `traffic:` line. ([#759](https://github.com/muruhq/muru/issues/759))

### Fixed

- An apply that changes a scheduled overlay skipped by its preconditions clears the skip, so the overlay is judged again at its next window; one that changes its trigger clears an end by hand too. `muructl overlay list` shows a skip with no end as lasting until the overlay is activated by hand or changed. ([#755](https://github.com/muruhq/muru/issues/755))
- `overlay.warming` gives the time until the window to the nearest second, and minute, so a lead of `1m` reads "its window begins in 1m" rather than "in 59s". ([#756](https://github.com/muruhq/muru/issues/756))
- `muructl app list` marks an application an active overlay put in maintenance as `[maintenance by overlay NAME]`, and one an overlay keeps out of it as `[maintenance off by overlay NAME]`; the dashboard's overview names the overlay too, and the JSON gives it as `maintenance_overlay`. ([#757](https://github.com/muruhq/muru/issues/757))
- `muructl logs --access` shows `class=` for a request whose client class is not `default`, and `redirects=`, `retried=1` and `handoff=` where the edge's own text lines show them. ([#760](https://github.com/muruhq/muru/issues/760))


## 0.1.0a30 (2026-11-17)

### Added

- Added the modules a request loads for the first time in its worker to its record: the development toolbar's Timing panel draws them as "importing modules" and lists each with its time and the line that imported it, `Server-Timing` carries their time before the response head as `import`, the Hints panel names them when they take a large share of the request, and `muructl debug status` counts the modules each worker has loaded since the fork. ([#738](https://github.com/muruhq/muru/issues/738))
- Added `preload_modules` to `[tool.muru]` and to a release's table: modules the host imports after the entrypoint and the mounts, and before the `on_load` and `pre_fork` hooks, so a module the application only imports on first use is loaded once before the fork rather than in every worker. A module that cannot be imported fails the load, `muructl check` imports and reports the list, and `--print-config` shows it. ([#739](https://github.com/muruhq/muru/issues/739))
- Added `lazy_imports` to `[tool.muru]`, `muru.local.toml` and a release's table: with unwrapt in the project's environment, the imports a module names in `__lazy_modules__` are deferred to first use from Python 3.11, as Python 3.15 does natively, along with those unwrapt's own configuration lists for code the project does not own. Deferral stays in place through the fork, the host logs as it forks which deferred imports were used before it, the toolbar's Timing panel marks a module a request loaded through a deferred import, and `--print-config` shows the key and the unwrapt configuration the host finds. ([#740](https://github.com/muruhq/muru/issues/740))
- Added `import_report` to `[tool.muru]`, `muru.local.toml` and a release's table, `muructl debug imports`, `muructl check --imports` and an `imports` tool in `muructl mcp serve`: the host records its imports with unwrapt as it loads, each labelled with the entry point being loaded, and the report says what each import cost, who pays for it under preload, and what to defer or load before the fork, written as the `__lazy_modules__`, `[tool.unwrapt.lazy_modules]` or `preload_modules` entry to add; with each module the workers have loaded for the first time since the fork, by how many of them. The daemon keeps each release's report beside it, and `muructl run` and `muructl serve` the last four loads'. ([#741](https://github.com/muruhq/muru/issues/741))
- "Muru" in the dashboard's title banner links back to the front page on every page: the run's page under `muructl run`, the node's under the daemon. ([#747](https://github.com/muruhq/muru/issues/747))
- Added a `release.loaded` event when a release's host has imported the application, giving how long it took and, with `import_report` on, the import report's headline figures; and the metrics `muru_release_load_seconds`, `muru_worker_load_seconds` (a worker that imported the application itself), and `muru_worker_modules_loaded_total` and `muru_worker_module_load_seconds_total` for the modules each worker has loaded for the first time since the fork. ([#753](https://github.com/muruhq/muru/issues/753))

### Changed

- The host logged a worker that exited with a failure status or by a signal while the host stopped it, and the 502 for a worker that sent an unexpected frame before its response head said so, rather than that the worker sent no response head. ([#734](https://github.com/muruhq/muru/issues/734))
- The toolbar's Timing panel drew moments as moments and repeated waits one by one: the response head reaching the edge and the response starting became events, shown as a diamond with a dashed line through every row, the application's own time became "running the application", every wait for the GIL and every stretch with the event loop held was drawn as a segment on its row, and a tooltip on every bar, segment and event opened on hover, keyboard focus and tap. `muru.panels.Span` took `at` for an event and `segments` of the new `muru.panels.Segment`, drawn the same way in panels of your own. ([#737](https://github.com/muruhq/muru/issues/737))

### Fixed

- The open toolbar stayed within a narrow window, such as a phone's, scrolling a wide panel sideways, instead of running off the window's left edge. ([#742](https://github.com/muruhq/muru/issues/742))
- A dashboard section that refreshes no longer sends its scrollable regions, such as the output and the request tables, back to the top: each keeps its place, one scrolled to its end stays at the end as lines arrive, and a section is not refreshed while it is being scrolled. ([#748](https://github.com/muruhq/muru/issues/748))


## 0.1.0a29 (2026-11-16)

### Added

- A span in a spans panel can now be marked failed: `muru.panels.Span` takes `failed`, a `span()` block that an exception escapes is marked, and the Trace panel marks each operation an exception escaped or was noted against. The toolbar draws a failed span with a red outline and a mark beside its name, and `muructl debug request` and the record's JSON show it too. ([#705](https://github.com/muruhq/muru/issues/705))
- The development toolbar's Errors panel now shows the evidence Muru captured of a timeout or a killed worker: the request's stack at a soft timeout, at its deadline or when its worker was killed, with the worker's other threads and links to the other requests in flight on it. `request.past_deadline` names where the request was, and a record whose worker never sent its part says so in its Logs and Errors panels. ([#706](https://github.com/muruhq/muru/issues/706))
- With tracing on, the development toolbar now has an **Outbound** panel: a request's calls to other services, grouped by method, host and path with how many times each was called and their total time, so an endpoint called once per row shows as one line, then each call with its URL and status. ([#707](https://github.com/muruhq/muru/issues/707))
- The development toolbar has a **History** tab: the run's recent document requests, newest first, with each redirect joined to the request it led to, so the POST of a form that redirects is a click away from the page it led to. ([#708](https://github.com/muruhq/muru/issues/708))
- The development toolbar has a **Hints** panel, the first of a record's panels, listing what stands out: a statement or an outbound endpoint repeated (N+1), a slow query or call, an HTML or JSON response that went out uncompressed, the event loop held, long waits for a worker or a thread, garbage collection, and an answer of Muru's own with the setting behind it. The badge counts the hints, and `muructl debug request` and the record's JSON carry them. ([#709](https://github.com/muruhq/muru/issues/709))
- Added `cap_workers` to overlays and capacity schedules, which caps a worker group at a count whatever its policy and floors say, draining the excess at once, and `muructl scale APP --cap N --for DURATION`, which sets a temporary cap and waits until the group is under it. ([#712](https://github.com/muruhq/muru/issues/712))

### Changed

- The development toolbar now appears on an HTML page with no `</body>`, such as the error pages of Flask and other Werkzeug applications: for a browser loading the page, the edge appends its tag at the end. ([#703](https://github.com/muruhq/muru/issues/703))

### Fixed

- With several `muructl run`s of one project listening, `muructl` commands reach the newest and name the others with their `--socket`, and a run started beside another of its project says so, where commands reached the run on the lowest port. ([#714](https://github.com/muruhq/muru/issues/714))
- A worker killed for a timeout or a stall that cannot answer for its stacks, such as one whose thread holds the GIL in C or one stopped whole, still gives each request in flight on it a capture in its record, with the event's message, the worker, its pid and why. ([#715](https://github.com/muruhq/muru/issues/715))
- The development toolbar's Errors panel now shows a 500 that the application answered itself, as Flask and Django do after catching an exception, with the traceback the request logged, rather than nothing. ([#722](https://github.com/muruhq/muru/issues/722))
- `muructl run` reloads a project kept in a directory that the repository around it ignores, such as another repository's scratch directory, by watching it with its own `.gitignore` alone, and says at start when no watched file matches the reload patterns. ([#723](https://github.com/muruhq/muru/issues/723))
- A request a rate limit, a method restriction or a site mode refuses is counted in `muru_requests_total` under the application it was routed to, so conditions on the application see it. ([#724](https://github.com/muruhq/muru/issues/724))
- `muructl apply` warns of an overlay whose route for a client class sends the class to a static snapshot while its condition reads that class's share of the application's requests, and the overlays guide's crawler example uses a rate limit, which the condition still sees. ([#725](https://github.com/muruhq/muru/issues/725))
- `muructl condition list` shows a condition waiting out `for` as `pending`, and `condition show` says how long its `when` or `clear_when` has held of the wait it needs, where it read `unknown:` with no reason before its first change. ([#727](https://github.com/muruhq/muru/issues/727))
- `muructl overlay list` keeps its columns in line when an overlay's state or trigger is long, such as `active (condition)` or a cooldown with its end. ([#728](https://github.com/muruhq/muru/issues/728))
- `muructl apply` no longer warns that an overlay with `latch = true` takes away the traffic its condition reads, since its condition does not end it. ([#729](https://github.com/muruhq/muru/issues/729))

### Documentation

- Added a "Capacity on a condition" section to the scaling guide: an overlay triggered by a condition that warms one application while another is busy, or holds capacity while an upstream is down. ([#711](https://github.com/muruhq/muru/issues/711))
- Added the tutorial "Responding to traffic", in which a condition on the crawlers' share of a shop's requests is watched before it acts, then rate-limits them through an overlay, holds capacity while it fires, and shows why a response must not take away what its condition reads. ([#713](https://github.com/muruhq/muru/issues/713))
- Added the tutorial "Debugging a page", which finds and fixes the faults of a small Flask shop with the development toolbar and tracing: an N+1 query, a failing page, a call to another service per row, a form that redirects, a request past the soft timeout, and the hints that point at them. ([#716](https://github.com/muruhq/muru/issues/716))
- Added the tutorial "Commands and migrations", in which a small catalog with a sqlite database declares commands, runs its migration as a gate a release must pass, runs a backup detached from the terminal and the daemon, and puts a cleanup on a schedule. ([#717](https://github.com/muruhq/muru/issues/717))


## 0.1.0a28 (2026-11-15)

### Added

- Added named conditions: `[condition.NAME]` with `when`, `for`, `clear_when`,
  `clear_for` and `min_requests`, in the daemon's file or an applied file,
  written in a small PromQL-shaped language over Muru's own figures
  (`error_rate`, `request_share`, `latency`, `queue_depth` and more). The
  daemon evaluates each every second and raises `condition.firing` and
  `condition.resolved` events, and `muructl condition list` and `muructl
  condition show` give their states and figures. ([#123](https://github.com/muruhq/muru/issues/123))
- Added gates: `before_fork = true` on a declared command runs it as a release
  starts, once its host has preloaded and before any worker forks, failing the
  start if it fails, and `before_promote = true` runs it just before a rollout
  or blue/green promotion moves all traffic, stopping the promotion if it
  fails. A gate runs once a release unless `every_start = true`, needs a
  `timeout`, is always exclusive, runs under the daemon only, and `muructl
  release show` lists the gates a release has passed. ([#266](https://github.com/muruhq/muru/issues/266))
- Added schedules for declared commands: `schedule = { cron = "30 3 * * *",
  timezone = "Australia/Sydney" }` runs the command under the daemon at those
  times with the application's current release, and `schedule = { at_boot =
  true }` when the daemon starts from nothing. A scheduled command needs a
  `timeout`, a run due while one is under way is skipped with a
  `command.skipped` event, each scheduled run is a detached run with the
  trigger `schedule`, and `muructl command list` shows each schedule and its
  next run. ([#268](https://github.com/muruhq/muru/issues/268))
- Added detached command runs: `muructl command run APP NAME --detach` and
  `muructl exec APP --detach -- ...` start a run that outlives its caller and
  a daemon restart or upgrade, and `muructl command runs`, `status`, `logs`
  (with `--follow`) and `stop` list, show, follow and stop runs. The daemon
  keeps the last 20 runs of each command (`[daemon] keep_command_runs`), each
  with its output in a file of its own, and an exclusive command's claim now
  survives a daemon restart. ([#688](https://github.com/muruhq/muru/issues/688))
- Added overlays triggered by a named condition: `trigger = { condition =
  'NAME' }` keeps an overlay active while the condition is firing and ends it
  once it resolves, held as it is while the condition is unknown, with
  `min_active`, `cooldown` and `max_per_hour` against flapping, `latch = true`
  to keep it until ended by hand, and `preconditions.probe`, a path the
  `release_ready` release must answer before activation. `muructl overlay
  list` and `preview` show the condition's state and figures. ([#689](https://github.com/muruhq/muru/issues/689))

### Changed

- A managed HTTP server's instances now run under a log relay each, so their
  lines carry the time and a tag naming the instance and stream
  (`muru.instance[0]:`, `muru.instance[0].stdout:`), the release's log is
  rotated and reopened without losing lines (no `copytruncate` is needed under
  `rotate = 'external'`), and an instance that exits while no daemon runs is
  reported with its real exit status. ([#492](https://github.com/muruhq/muru/issues/492))
- `muructl logs list` now shows the output files of each command's runs, one
  line for each command with how many runs it has and what they take, and
  `muructl logs prune --orphaned` removes those of an application that no
  longer exists and of runs the daemon no longer keeps. `truncate`, `rotate`
  and a prune by `--keep` or `--older-than` leave them alone. ([#692](https://github.com/muruhq/muru/issues/692))

### Fixed

- Fixed the daemon stopping everything else while a release started: a
  release's build, preload, `before_fork` gates and wait for its workers, and
  a promotion's `before_promote` gates, now run beside the daemon's loop, so
  `muructl status`, other applications' deploys and the daemon's own checks go
  on meanwhile. A drain or removal of a release that is starting cancels its
  start, and a scale of it is refused until it is ready. ([#693](https://github.com/muruhq/muru/issues/693))
- Fixed a detached or scheduled command run carrying on writing to the
  release's renamed log after a rotation or `muructl logs reopen`, which lost
  its lines once the archive was compressed: its log relay now opens the files
  again as a release's relays do, and `muructl logs reopen` waits for it. ([#698](https://github.com/muruhq/muru/issues/698))
- Fixed the daemon stopping everything else while a release stopped: a drain's
  wait for the release's host or instances to stop, with their grace periods,
  now runs beside the daemon's loop, so `muructl status`, other applications'
  deploys and the daemon's own checks go on meanwhile. `muructl drain` still
  answers once the release has stopped. ([#699](https://github.com/muruhq/muru/issues/699))

### Documentation

- The metrics guide now gives `muru_request_duration_seconds`'s labels as the
  edge writes them: `app`, `release`, `group` and `phase`. ([#697](https://github.com/muruhq/muru/issues/697))


## 0.1.0a27 (2026-11-15)

### Added

- Added instrumentation modules: an ordered list in
  `[[tool.muru.instrumentation]]`, `[[instrumentation]]` in `muru.toml`
  and `muru.local.toml`, or a declared release, each a module and its
  settings. Muru imports them before anything of the application and
  calls each one's `configure(settings)` with its own settings. A module
  that cannot be imported stops the release; an exception from a callback
  is logged. ([#501](https://github.com/muruhq/muru/issues/501))
- Added the load callbacks of instrumentation modules: `load_started`
  before anything of the application is imported, `before_import` and
  `after_import` around the hooks module, the entrypoint and each mount,
  and `load_finished` with how the load ended, in the host under preload,
  in each worker with per-worker imports, and under `muructl check`, so an
  import timer can measure each entry point's imports. ([#502](https://github.com/muruhq/muru/issues/502))
- Added the `worker_started` and `worker_stopped` callbacks of
  instrumentation modules: `worker_started` just before the `post_fork`
  hook in each worker, and `worker_stopped` as the last thing a worker
  does, after lifespan shutdown, `on_exit` and the `atexit` callbacks,
  also when the worker failed to start or to serve. ([#503](https://github.com/muruhq/muru/issues/503))
- Added the `wrap_application(context, target, application, interface)`
  callback of instrumentation modules, which receives each entry point's
  application in each worker, after any factory and before lifespan
  starts, and returns a wrapper to serve in its place, so an APM agent can
  wrap a plain WSGI or ASGI application without a change to its code. ([#504](https://github.com/muruhq/muru/issues/504))
- Every response of `muructl run` in development mode carries
  `Server-Timing`, with the time the request waited for a worker as
  `queue`, the time to the response head as `app` and the request's ID as
  `muru`, so the browser's Network tab shows them, and `Muru-Request-Link`
  with the address of the request's page on the dashboard. ([#633](https://github.com/muruhq/muru/issues/633))
- `muructl run` in development mode keeps a record of each of its last
  1000 requests: the access log's record, the connection it arrived on,
  its request and response headers with secret values masked, and whether
  the response was compressed and why not. `muructl debug request ID`
  prints it, with `--json` for the whole record, the MCP server's `debug`
  tool reads it as `request`, and the dashboard shows it as panels at
  `/request/ID`, with `/v1/requests/ID` as JSON, each recent request
  linking to its page. The access log's JSON lines name the connection as
  `connection` and the request's position on it as `connection_requests`,
  in every mode. ([#634](https://github.com/muruhq/muru/issues/634))
- A development run's record of a request has the worker's part: the
  thread that ran it, the times to `start_response`, the first and last
  body bytes and the application's end, the body's size and source, the
  outcome with the unhandled exception and its traceback, and the
  request's log records and warnings. The dashboard's request page and
  `muructl debug request` show them in new Logs and Errors panels and on
  the Timing panel. ([#635](https://github.com/muruhq/muru/issues/635))
- `muructl run --toolbar`, or `toolbar = true` in the run table or
  `muru.local.toml`, puts a debug toolbar on the application's HTML pages:
  a badge with the request's status, times, worker and its log and error
  counts, opening to the panels of its record. Muru inserts the toolbar's
  tag itself, honouring the page's content security policy, and answers
  its files and each record's JSON and panels under `/_muru/` on the
  application's own address. ([#636](https://github.com/muruhq/muru/issues/636))
- The debug toolbar has a "This page" tab: every request the page made,
  from the browser's own timings, as a waterfall with each request's queue
  time, worker, log and error counts and connection from its record.
  Clicking a row opens that request's record in the toolbar, and
  `/_muru/requests?ids=` gives the same figures for several requests at
  once. ([#637](https://github.com/muruhq/muru/issues/637))
- A development run's record of a request says what held it up while the
  worker had it: the wait for an application thread, the waits for the
  GIL, the garbage collections that ran meanwhile and the longest stretch
  the event loop was held. The Timing panel marks them on the request's
  timeline and lists them under "During the request". ([#638](https://github.com/muruhq/muru/issues/638))
- With tracing on, the development toolbar shows three more panels for each
  request from what wrapture recorded: Trace, the request's tree of calls,
  queries and template renders on its clock; SQL, its queries grouped by
  statement, which shows an N+1 pattern as one statement run many times;
  and Exceptions, the exceptions that escaped or were handled. ([#640](https://github.com/muruhq/muru/issues/640))
- Added the `tracing` setting, which traces an application with wrapture in
  every mode, applying its configuration before the application is imported
  and starting its outputs in each worker, and `tracing_middleware`, which
  wraps the entrypoint or a mount in wrapture's request middleware. A
  developer's `muru.local.toml` can set `tracing` for their own runs. ([#674](https://github.com/muruhq/muru/issues/674))
- Added `access_log_query`, in the `[logs]` table and on a virtual host,
  which keeps (the default), masks or drops the query string of the access
  log's targets and redirects in either format: `mask` writes the values
  of secret parameters such as `token` as `***`, and `drop` writes the
  path alone. `muructl run` and `muructl serve` take it as
  `--access-log-query` or `access_log_query` in their tables. ([#675](https://github.com/muruhq/muru/issues/675))
- The development request record can hold panels added in the worker, as
  values, tables, spans on the request's clock or text, drawn after the
  built-in panels in the toolbar, on the dashboard and by `muructl debug
  request`, with the entries past a panel's limits counted. ([#677](https://github.com/muruhq/muru/issues/677))
- `muru.panels` lets an application add its own panels to the development
  toolbar: values, tables, spans or text, plain or markdown, declared once
  and added to during a request, keeping nothing outside a development run. ([#681](https://github.com/muruhq/muru/issues/681))

### Changed

- The development request record, shown by the toolbar, the dashboard and
  `muructl debug request`, now masks secret query parameters such as
  `token`, `api_key` and `code` in the request's target, its internal
  redirects and the `Referer` and `Location` headers, as it already masked
  secret headers. ([#671](https://github.com/muruhq/muru/issues/671))
- The host and its workers now take their signals as they start, before the
  application is imported: SIGTERM or SIGINT while the application loads
  ends the host or the worker cleanly, running `load_finished` with the new
  `stopped` outcome, lifespan shutdown, `on_exit` and the `atexit`
  callbacks as far as they apply, and a SIGUSR1 or SIGUSR2 then no longer
  ends the process and is acted on once the worker serves. `muructl run`
  and `muructl serve` stop while the workers are coming up rather than once
  they are ready. `signal.signal()` for one of the signals Muru handles is
  refused with a warning naming the signal and where the call came from. ([#673](https://github.com/muruhq/muru/issues/673))

### Fixed

- The dashboard's pages take the window's width, so a wide screen shows
  every column of their tables. ([#649](https://github.com/muruhq/muru/issues/649))
- The development error page lets a traceback take the window's width, so
  its lines are shown whole on a wide screen. ([#650](https://github.com/muruhq/muru/issues/650))
- Under `muructl serve`, the memory guard and a worker's hard limit no
  longer stop two workers at once and leave a group with none: a worker
  being replaced for its own limits counts as the guard's one at a time,
  and a group's last worker in routing is not stopped first while another
  is away. While a group has no worker in routing, requests wait for one
  up to the queue timeout instead of being answered 503 `no_workers` at
  once. ([#662](https://github.com/muruhq/muru/issues/662))
- The preload import check names each Python thread it finds, with the
  module its code is in, and puts a thread running an instrumentation
  module's code, such as a tool's writer started on the first call it
  traces, down to that module with advice for it, rather than to the
  application module being imported with advice to use a `post_fork` hook. ([#669](https://github.com/muruhq/muru/issues/669))
- `muructl check` now fails when an instrumentation module's `configure`,
  `load_started` or other load callback raises, naming the module, the
  callback and the exception, where it passed and showed nothing before. ([#670](https://github.com/muruhq/muru/issues/670))
- What the application's Python code writes in the host, at import under
  preload or from an `on_load` or `pre_fork` hook, is tagged
  `muru.host[PID]:` for standard error and `muru.host[PID].stdout:` for
  standard output, as a worker's output is, and the host's standard output
  is line-buffered. ([#672](https://github.com/muruhq/muru/issues/672))
- The preload import check names the module whose import opened a socket
  on a descriptor number that was in use when the import began, such as
  one a file closed during the import left free, where it named no module. ([#685](https://github.com/muruhq/muru/issues/685))

### Documentation

- A new guide, "Inspecting requests in development", describes the
  `Server-Timing` and `Muru-Request-Link` headers of a development run, the
  record it keeps of each request, the dashboard's request page and
  `muructl debug request`. ([#632](https://github.com/muruhq/muru/issues/632))
- The how-to guides' index no longer says that the dashboard has actions;
  it shows what Muru is doing and changes nothing. ([#646](https://github.com/muruhq/muru/issues/646))


## 0.1.0a26 (2026-11-13)

### Added

- The node budget's `memory` and `cpu` default to the daemon's own cgroup's limits, `memory.max` less the headroom and the quota of `cpu.max`, read at each decision, when `[daemon.budget]` leaves them out, as in a container or under a systemd unit with `MemoryMax=` or `CPUQuota=`; `muructl daemon status` says which came from the cgroup. A worker of a group with a `hard_limit` counts at it in the budget. ([#384](https://github.com/muruhq/muru/issues/384))
- Under `muructl serve` in a container with a memory limit, a memory guard replaces the largest worker, one at a time, when less than the headroom (10% of `memory.max`, at least 128MB) is left, reported as `worker.recycled` with the reason `container_memory`, and holds off with a warning when replacing workers would not help. The limits are read at every memory check, so `docker update` or an in-place pod resize applies without a restart; the start lines give the limits read and warn when the workers are more than the CPUs, when a preload would not fit once each worker holds a copy of it, when hard limits add up to more than the limit, and when request bodies are spooled to memory, whose quota is then the headroom; and `muructl status`, `/status` and their JSON show the limits, what is used and left, and what the guard is doing. ([#621](https://github.com/muruhq/muru/issues/621))
- `muructl probe live`, `ready` and `startup` ask the daemon as well as `muructl serve`, over its admin socket, with `--app` and `--min-ready`, exiting 1 with the reason on standard error; the daemon answers the same as `/livez`, `/readyz` and `/startupz` on its metrics address. An application with no serving release does not hold readiness back. The daemon reads its own cgroup's limits and, with a `memory.max`, its memory guard replaces the largest worker of any release, or scales its group in when its policy allows, and `muructl status` shows the limits. The daemon guide's "In a container" section covers a container that is kept: volumes, logs, stopping, probes, the admin socket, memory limits and a Compose service. ([#622](https://github.com/muruhq/muru/issues/622))
- `muructl serve` applies a project's scaling policy, `[tool.muru.scaling]` or a group's `scaling` table, as the daemon does, with a scale-out admitted only when one more worker fits under the container's `memory.max` less the headroom, a worker counting at its group's `hard_limit` when one is set. Short of memory, the memory guard scales a group with a policy in by its largest worker rather than replacing it, never below `min_workers`. `muructl scale status` works inside the container, with the application optional; `scale pin` and `unpin` say they are not offered there, and a `--min-ready` above a group's `min_workers` is refused at start. ([#623](https://github.com/muruhq/muru/issues/623))
- On Linux each worker raises its own `oom_score_adj` to 500 as it starts, so the kernel's out-of-memory killer picks a worker, which its host replaces, before a host, the edge, the daemon or another service; `status --processes --json` gives each process's `oom_score_adj`. The systemd unit sets `OOMPolicy=continue`, since systemd's default stops the whole service when the kernel kills one worker, and carries `MemoryMax=` and `CPUQuota=` as commented-out lines; the systemd guide's new limits section says what a limit on the unit does. ([#624](https://github.com/muruhq/muru/issues/624))

### Changed

- After a daemon restart, `muructl status --processes`, its JSON and the dashboard mark a re-adopted host and leave its log relay unmarked when both have the same OS parent, rather than saying it twice and widening the WHAT column; the relay's `os_parent_pid` still gives it. ([#611](https://github.com/muruhq/muru/issues/611))
- In the second after a scale-in, `muructl status --processes` and the dashboard mark a host's or group's REQ/S with `*` when its figures count a worker that has exited and is no longer listed, with a line under the table saying so, and `--json` gives the count as `departed`. ([#613](https://github.com/muruhq/muru/issues/613))
- `muructl status --processes`, its `--json` and the dashboard's Processes section give the time a retained release is kept until in UTC with the zone, `retained until 07:40 UTC`, as `muructl release list` does, rather than in the daemon's local time without one. ([#618](https://github.com/muruhq/muru/issues/618))
- A worker replaced for memory stops before its replacement starts when less is left under the cgroup's memory limit than the worker's own size, whether or not a hard limit is set. The Kubernetes guide's Deployment sets `resizePolicy: NotRequired` for CPU and memory and its worker count with `MURU_SERVE_PROCESSES`. ([#621](https://github.com/muruhq/muru/issues/621))

### Removed

- `muructl serve` no longer sizes anything from the container's limits: `--processes auto` is gone and `--processes` defaults to 1, as under `muructl run`, and a worker has a hard memory limit only when one is set, rather than a share of `memory.max` worked out at start. ([#621](https://github.com/muruhq/muru/issues/621))

### Fixed

- `just vm-up` starts the `muru` Lima instance when it exists and is stopped, and creates it from `packaging/dev/lima.yaml` only when there is none. ([#615](https://github.com/muruhq/muru/issues/615))
- `muructl events` gives each event's time as the local clock, as other terminal clocks are, rather than a UTC clock with no zone, and the dashboard shows a release's creation, a rollout's last change, maintenance and a WebSocket's opening in the viewer's local time, with the full UTC time on hover, rather than a UTC clock. ([#625](https://github.com/muruhq/muru/issues/625))

### Documentation

- The Kubernetes and containers guides say that `muructl debug stacks` and `muructl debug profile` work in a locked-down pod, with every capability dropped, no privilege escalation and the `RuntimeDefault` seccomp profile, with no `SYS_PTRACE` added. ([#111](https://github.com/muruhq/muru/issues/111))
- The containers guide says that `/readyz` and `--min-ready` count the workers ready in each worker group that is not optional, rather than in every mount, and has a section on named worker groups and mounts under `muructl serve`. ([#620](https://github.com/muruhq/muru/issues/620))


## 0.1.0a25 (2026-11-12)

### Changed

- A worker is numbered within its group everywhere it is shown: `muructl status --processes` and its JSON, `/v1/processes` and the dashboard's worker pages, the answers of `muructl debug` and `muructl restart`, the host's log lines and events, the tags of the release log (`muru.worker[reports/1]`), the access log and the metrics, matching its process title and its socket's name. `--worker` and the dashboard's `worker=` take `N` for a worker of the default group and `GROUP/N` for one of a named group, and the debug and restart answers carry the worker's `group` beside its `index`. ([#602](https://github.com/muruhq/muru/issues/602))
- The daemon's process title is `muru daemon SCOPE` and the edge's `muru edge SCOPE`, with `muru-daemon` and `muru-edge` as their short names, SCOPE being `user` or `system`, or the daemon's state directory when it is not the default, as with `--state-dir`. In `muructl status --processes` the daemon's row says the same, as `user daemon, state ~/.local/state/muru`, and a host's row gives its release's part in routing after its name: `serving`, `canary 10%`, `held`, `draining` or `retained until 07:40`, which `--json`, `/v1/processes` and the dashboard's Processes section carry as the host's `state`. ([#604](https://github.com/muruhq/muru/issues/604))

### Fixed

- `muructl logs reopen --workers` runs a release's `on_reopen_logs` hooks only once its release log has been opened again, so what the hooks print goes to the new file rather than the renamed one. ([#598](https://github.com/muruhq/muru/issues/598))
- In the second after traffic moves, a worker that has just left the pool, scaled in or with its release taken off the route, keeps its last second's requests per second and p95 in `muructl status --processes`, so its row adds up with its host's. ([#604](https://github.com/muruhq/muru/issues/604))
- The `[build]` and `[command NAME]` lines the daemon writes into a release's log carry the full UTC time, as every other line of the file does, so `muructl debug bundle --since` keeps them and they sort with the lines around them. Under `muructl run` and `muructl serve`, a build's lines follow the same rules for times as Muru's other lines, and with `--log-format json` a build's lines and a command's are records of kind `build` and `command`, the latter with the command's name. ([#605](https://github.com/muruhq/muru/issues/605))
- A process started with a short command line, as `muructl serve` is in a container, now shows its whole title, such as `muru serve shop` rather than `muru serve sh`: a title longer than the command line takes the room of the environment strings that follow it, which the process keeps a copy of. A title that still does not fit is cut at a space rather than in the middle of a name. ([#606](https://github.com/muruhq/muru/issues/606))
- `muructl status --processes` and the dashboard's Processes section show an ASGI worker's event loop lag under GIL/LAG, and a WSGI worker's GIL wait, rather than the GIL wait whenever there is one; `--json` and `/v1/processes` keep both and carry each host's and worker's `interface`. A host's and a group's GIL/LAG keep their last figure through a second with no new report from their workers, as a worker's does, rather than going empty. ([#607](https://github.com/muruhq/muru/issues/607))
- A `muructl` command that only prints, `--follow` and `--watch` included, ends quietly with status 141 when the reader of its output closes, as `head` and `grep -q` do, rather than panicking with "Broken pipe" and status 101. ([#608](https://github.com/muruhq/muru/issues/608))
- `muructl logs reopen` returns once the edge and every release's log relay have opened their files again, rather than as soon as they were told, so a logrotate `postrotate` that runs it can compress the renamed files at once without losing lines. ([#609](https://github.com/muruhq/muru/issues/609))

### Documentation

- The examples of `muructl status --processes` in the daemon guide and the architecture page are now what the command prints, with its column alignment and its ordering of applications and groups. ([#601](https://github.com/muruhq/muru/issues/601))


## 0.1.0a24 (2026-11-12)

### Added

- Every process of Muru sets a title, so `ps`, `top` and `htop` tell them apart: `muru daemon SCOPE` for the daemon, `muru edge SCOPE` for the edge, `muru run APP` or `muru serve APP`, `muru host APP@RELEASE`, `muru relay APP@RELEASE` and `muru worker APP@RELEASE GROUP/INDEX`.

  The edge counts body bytes received from clients and sent to them, as `muru_request_bytes_total` and `muru_response_bytes_total` by application, release and listener.

  `muructl status --processes` shows the instance's processes as the tree Muru supervises, under the daemon, `muructl run` and `muructl serve`: the edge, each release's host, log relay and workers, managed server instances and running commands, with each one's user, uptime, CPU and memory, each worker's requests per second, busy slots, p95 and GIL wait or loop lag over the last second, and the instance's figures. `--app` narrows it, `--all` adds the processes Muru did not start, `--watch` keeps it live and `--json` prints it. The dashboard has the same view as a Processes section, and `/v1/processes`; it is also the MCP tool `processes`, and `live/processes.json` in a debug bundle. ([#595](https://github.com/muruhq/muru/issues/595))

### Removed

- Removed the dashboard's actions: its maintenance, promote, roll back, drain, scale and restart buttons, the `/actions/` paths, `muructl dashboard login --actions`, the `actions` key of the daemon's `[dashboard]` table and the `dashboard.action` event. The dashboard shows and never changes, in every mode, and answers every request but GET with 405; each change is a `muructl` command, which the dashboard guide lists. A daemon file that still sets `actions` is refused. ([#547](https://github.com/muruhq/muru/issues/547))

### Fixed

- A command run from the directory `muructl run DIR` was started in reaches that run, ahead of the user's daemon, and a command that the daemon answers while a development run is listening says so on standard error, naming the run and how to reach it. `muructl run` prints the directories its commands are reached from. ([#592](https://github.com/muruhq/muru/issues/592))

### Documentation

- The debugging guide gives the 256 MiB limit on a debug reply under "How
  it reaches the worker", where it applies to every `muructl debug`
  command, rather than under "Logger levels". ([#588](https://github.com/muruhq/muru/issues/588))


## 0.1.0a23 (2026-11-11)

### Added

- Added `[logs] reopen_on_rename`, true by default: the daemon notices
  within a few seconds, and at start, that logrotate or anything else has
  renamed one of its log files away, and has every writer open its file
  again by name. One logrotate entry with `delaycompress`, and no
  `postrotate` or `copytruncate`, now covers every log the daemon writes. ([#166](https://github.com/muruhq/muru/issues/166))
- Each release now has a log relay, a small process beside its host that
  reads the output of the host and its workers and writes it to the
  release log, or to muructl's output under `muructl run` and `muructl
  serve`. A log that stalls or cannot be written no longer holds up the
  host or the requests it serves. ([#167](https://github.com/muruhq/muru/issues/167))
- Added a `[logging.python]` table to the daemon's configuration file, which
  sets Python logging defaults for every application, merged key by key
  under the application's and the release's own, and a `warnings` key at
  every layer: warnings filters in `-W` syntax, applied before the
  application is imported. `muructl config show --effective` names the
  layer of each logging key. ([#169](https://github.com/muruhq/muru/issues/169))
- `muructl logging level APP` with no level and no `--reset` lists the
  logger levels each worker has changed, with the level each replaced and
  when it reverts, and `muructl debug bundle` now collects them in
  `config/logger-levels.json`. ([#558](https://github.com/muruhq/muru/issues/558))
- Added `--archives` to `muructl logs list`, which lists each archive under
  its log with its size and when it was last written, and a target (an
  application, `APP@RELEASE`, `--access` or `--host HOST`) that narrows the
  list to those logs. The JSON output gives each log's `modified_unix_ms`. ([#565](https://github.com/muruhq/muru/issues/565))
- Added `muructl logs --edge` and `muructl logs --daemon`, which show or
  follow `edge.log` and `daemon.log` and read them from the log directory
  when no daemon is running. `muructl daemon status` names the daemon's
  configuration file and its log and cache directories beside the state
  and run directories and the socket, and with no daemon running says where
  they would be and exits with status 3. ([#566](https://github.com/muruhq/muru/issues/566))
- `muructl logs APP[@RELEASE]` and `muructl logs --access` work with no
  daemon running, reading the file in the log directory as `--edge` and
  `--daemon` do. An application named alone and `--access --host HOST` read
  the state store to find the current release and the host's records. ([#569](https://github.com/muruhq/muru/issues/569))
- Added `muructl debug logging`, which shows the logging and warnings setup
  each worker of a release has in force: every logger with its level,
  effective level, handlers and where its level came from, the logging
  module's own switches and the warnings filters. `muructl debug bundle`
  keeps each running release's in `config/logging-setup.json`. ([#576](https://github.com/muruhq/muru/issues/576))

### Changed

- The edge opens `edge.log` again by name on SIGUSR1, as the other writers
  open theirs, so built-in rotation and `muructl logs truncate` rename and
  reopen it with no lines lost, rather than copying and truncating it in
  place. ([#166](https://github.com/muruhq/muru/issues/166))
- Output a release's log cannot keep up with now waits in a queue for
  each worker, 1 MB by default and set with `[logs] output_queue`. With
  `[logs] on_overflow = "drop_oldest"`, the default, a full queue drops
  its oldest lines and a line says how many went where they were; with
  `"block"` only the worker whose queue is full waits. Lines dropped are
  counted in `muru_app_output_dropped_total`, and `output.dropping`,
  `output.held`, `output.failing` and `output.caught_up` events report
  each stall. ([#167](https://github.com/muruhq/muru/issues/167))
- An exception the application does not catch, and one a hook raises, is
  logged on the `muru` logger at `ERROR` with its traceback and the
  request's id, so it reaches the application's own handlers and joins its
  access log line under `--log-format json`. When the application's
  logging would not show it, the traceback is written to standard error as
  before. ([#290](https://github.com/muruhq/muru/issues/290))

### Fixed

- `muructl daemon start` reports a daemon that exits before it answers at
  once, with its exit status and the last lines it wrote to `daemon.log`,
  instead of waiting 30 seconds and saying it did not answer. ([#567](https://github.com/muruhq/muru/issues/567))
- Every line Muru writes to `daemon.log` and `edge.log` starts with the
  full UTC time: the locations the daemon prints at start, the edge's lines
  about draining and the error a daemon exits with, which is written as one
  line. Output to a terminal is unchanged, with no time unless
  `--timestamps` is given. ([#568](https://github.com/muruhq/muru/issues/568))
- A panic in muructl, the daemon or the edge is reported as `muru: panic:`
  lines, with the full UTC time in front in `daemon.log` and `edge.log` as
  every other line there has, and one line for each frame of its
  backtrace when `RUST_BACKTRACE` is set. Under `--log-format json` it is a
  single record of kind `panic`. ([#571](https://github.com/muruhq/muru/issues/571))
- A release's host no longer stops when it cannot write a worker's output,
  for example when the disk holding the log directory is full. It drops
  the lines it cannot write, keeps serving, and writes a line saying how
  many it dropped once it can write again. ([#572](https://github.com/muruhq/muru/issues/572))
- Under `muructl run` and `muructl serve`, a terminal or container runtime
  that stops reading muructl's output no longer holds up the threads that
  serve requests, the admin socket and the probes: the output is written
  by a thread of its own. ([#573](https://github.com/muruhq/muru/issues/573))
- A development run's access log file, set with `--access-log-file`, is
  opened again by name on `muructl logs reopen` and on SIGUSR1 to the run,
  so it can be rotated. SIGUSR1 to a run no longer ends it, and without a
  file `muructl logs reopen` says that no access log file is set. ([#574](https://github.com/muruhq/muru/issues/574))
- `muructl run` checks its flags and settings before it builds the project
  or provisions the runtime library, so a wrong value, such as an
  `--access-log` destination or a `--reload-include` pattern that does not
  parse, is reported as itself rather than as a runtime library that
  cannot be fetched while offline. A bad reload pattern no longer starts
  the application first. ([#578](https://github.com/muruhq/muru/issues/578))
- `muructl command run` against a project with nothing serving it checks
  the command's name and inputs before it provisions the runtime library,
  so a mistake in them is reported as itself rather than as a runtime
  library that cannot be fetched while offline. ([#584](https://github.com/muruhq/muru/issues/584))

### Documentation

- The process models page no longer says that ASGI WebSockets have a limit
  of their own: each open WebSocket holds a place of the event loop's
  `concurrency`, and only an ASGI mount that sets `max_connections` counts
  its open sockets apart. ([#575](https://github.com/muruhq/muru/issues/575))


## 0.1.0a22 (2026-11-10)

### Added

- Added `muructl cache list`, `prune` and `clear`, which show what the user cache and the daemon's re-creatable data take and remove what is stale or re-creatable, leaving what is in use. ([#364](https://github.com/muruhq/muru/issues/364))
- Added `muructl app remove`, `muructl release prune` and `muructl release remove`, which remove an application or old releases with their environments, bytecode and logs, keeping the newest you name beside the serving, rollback and running releases. `muructl release list` shows the disk each release takes, and `muructl apply --prune` removes logs with the release. ([#526](https://github.com/muruhq/muru/issues/526))
- Added `muructl logs list`, `truncate`, `rotate` and `prune`, which show what each log takes, cut a live log down to its newest content, rotate on demand and remove archives and the logs of releases and hosts that no longer exist, working on the files themselves when no daemon is running. ([#527](https://github.com/muruhq/muru/issues/527))
- Added `muructl debug report`, a short summary of an installation to attach to a bug report, as text, Markdown (`--format markdown`) or JSON. It is safe to post: it holds no logs, request data, environment or secrets, and replaces application names, host names, paths and addresses with placeholders. It works with no daemon running, and against `muructl run` and `muructl serve`, where `muructl config show --effective` now lists the settings in force too. ([#540](https://github.com/muruhq/muru/issues/540))
- Added `muructl debug bundle`, which writes one archive of a whole system for a time window (`--since`), for the people who own it to triage with: its logs and events, the configuration in force and what the workers are doing. It works with the daemon stopped, records what it could not collect in its manifest, writes to a file only its owner can read or to standard output (`--output -`), and with `--dry-run` says what it would hold. ([#541](https://github.com/muruhq/muru/issues/541))

### Removed

- Removed the lookup for a managed copy of uv under the daemon's state directory, which nothing installed. uv is found through `tools.uv`, `MURU_UV`, beside `muructl` or on `PATH`. ([#538](https://github.com/muruhq/muru/issues/538))

### Fixed

- Fixed a daemon that started while one instance of a managed HTTP server had exited starting the whole release afresh beside the instances still running, which were left with nothing supervising or stopping them. The daemon now takes over each instance that is still running and starts the others again. ([#389](https://github.com/muruhq/muru/issues/389))
- Fixed stopping a managed HTTP server killing only the process its command started. An instance still running after `shutdown_timeout` is now killed together with every process it started, and processes left behind by an instance that exited in time are stopped as well. ([#390](https://github.com/muruhq/muru/issues/390))
- Fixed a daemon that takes over a managed HTTP server trusting any running process that had a recorded pid, which it would later stop as if it were the instance. The record now holds the start time of each instance's process, and a pid that has passed to another process is not taken over and is never signalled. ([#391](https://github.com/muruhq/muru/issues/391))
- Fixed log rotation by period being lost across a daemon restart: the daemon now records the period each log was last seen in, so a period that ends while it is stopped rotates the file once when it next runs, and an empty file is not rotated. ([#525](https://github.com/muruhq/muru/issues/525))
- Fixed rotation of the edge's own log, which left the edge writing to the archive so that its later lines were lost once the archive was compressed: `edge.log` is now rotated in place. ([#529](https://github.com/muruhq/muru/issues/529))
- Fixed commands failing with `transport error` when a socket file was left behind by a daemon or development run that had gone. A left-behind socket no longer counts as a running instance, even when its process ID has been reused by another process, and a command with nothing to connect to says that nothing is listening at that path. ([#534](https://github.com/muruhq/muru/issues/534))
- Fixed a managed HTTP server instance that was waiting to be started again when the daemon stopped never being started by the next daemon, which, when the release was later stopped, sent the stop signal to its own process group. ([#552](https://github.com/muruhq/muru/issues/552))
- Fixed a managed HTTP server release that failed to start one of its instances leaving the instances it had already started running. They are now stopped. ([#553](https://github.com/muruhq/muru/issues/553))
- Fixed two instances of a managed HTTP server with `bind = 'port'` being able to be given the same port. ([#554](https://github.com/muruhq/muru/issues/554))
- Fixed a managed HTTP server instance being started again beside processes the previous one left running, such as workers whose master was killed. They are now sent the stop signal when the instance exits and killed if they are still running when it is due to start. ([#555](https://github.com/muruhq/muru/issues/555))

### Documentation

- The logging and managed HTTP server guides now say that a managed server's lines are in the release's log file as the server wrote them, with no time or instance tag added, and that the lines of its instances are interleaved. ([#392](https://github.com/muruhq/muru/issues/392))


## 0.1.0a21 (2026-11-09)

### Added

- Added the event `request.past_deadline`, which the host raises once for each request still running in its worker after the edge has answered it 504 at its deadline. The coding agents skill now says that with the default timeouts a hung request is not ended, and sends the agent to `requests` and `debug stacks` when a test fails. ([#463](https://github.com/muruhq/muru/issues/463))
- A preview naming a release the route does not have, a retained release among them, now answers with the response header `muru-preview: ignored`. ([#464](https://github.com/muruhq/muru/issues/464))
- `muructl serve` logs a line at SIGTERM and when the listener closes,
  with `serve.stopping` and `serve.draining` as their `kind` in JSON logs. ([#465](https://github.com/muruhq/muru/issues/465))
- A development run (`muructl run`) and `muructl serve` now answer `muructl events`, with `--after` and `--follow`, from the last 256 events their hosts raised, kept in memory across reloads, so the MCP `events` tool works against a run too. ([#470](https://github.com/muruhq/muru/issues/470))
- Added the `exit_grace` setting in `timeouts`, 2 seconds by default and set for a whole release. A worker told to stop now has this long for its shutdown work once its requests have had `websocket_drain_grace` and `shutdown_timeout`, so a request that outlasts the drain no longer cuts off lifespan shutdown and the `on_exit` hook. ([#497](https://github.com/muruhq/muru/issues/497))
- Added `muructl run --env-file FILE` and `env_file` in the run settings, which give a development run the variables of a `.env` file over `[tool.muru.env]`. A file is only read when one of them names it. ([#506](https://github.com/muruhq/muru/issues/506))

### Changed

- `muructl mcp skill status` now tells a copy of the skill with local changes (`edited`) from one an older `muructl` wrote (`out_of_date`), and `muructl mcp skill install` refuses to overwrite local changes unless given `--force`, saying what it replaced. ([#463](https://github.com/muruhq/muru/issues/463))
- The `WORKERS` column of `muructl release list` shows the workers running now beside the shape the release asks for, such as `2 (2x4)`, `0 (1x4)` at zero and `- (1x4)` when no host runs. ([#464](https://github.com/muruhq/muru/issues/464))
- `muructl run` and `muructl serve` name the application after `[project]
  name` in `pyproject.toml` when there is one, else the entrypoint's
  top-level module as before, and `--name` (with `MURU_SERVE_NAME` under
  serve) sets it. ([#465](https://github.com/muruhq/muru/issues/465))
- A worker replaced for memory while less is left under the container's
  limit than one worker's hard limit stops before its replacement is
  forked, so two large workers are not alive at once. ([#465](https://github.com/muruhq/muru/issues/465))
- Muru no longer guesses which application takes the requests when no hosts are declared. One application serving takes every request. An action that would make a second application serve with no hosts is refused, with a host and a route for each application to paste, and `--hold` still works. If several applications serve with no hosts anyway, every request is answered 421 with the reason `no_host`, with a `routing.no_host` event and a line in `muructl status`. The stored default application is gone. ([#469](https://github.com/muruhq/muru/issues/469))
- Under the daemon, a release's host, workers, commands and managed servers now start from a clean environment: what Muru sets, a small base from the daemon's own environment, the variables `[daemon] pass_env` names, and what the release declares. A release relying on a variable it inherited from the daemon's environment must now declare it or have the daemon's file pass it through. `muructl run` and `muructl serve` keep the environment they were started with. ([#475](https://github.com/muruhq/muru/issues/475))
- A worker told to stop now gives up on a request stuck on a WSGI thread at the end of `shutdown_timeout`, as it does on the event loop, so its shutdown work still runs. ([#497](https://github.com/muruhq/muru/issues/497))

### Fixed

- The node's workers limit no longer holds back a wake from zero. A
  release whose host was kept used to be refused its one worker when the
  node was full, while one whose host had stopped was started over the
  limit. Both wakes now go ahead, a wake that takes the node over the limit
  stops retained releases, oldest first, to make room, and the memory limit
  applies to both, including the cold wake that skipped it before. ([#461](https://github.com/muruhq/muru/issues/461))
- The access log now records the time a request waited for a worker on a
  503 `queue_full` or `no_workers`, as `queue_ms` and `queue=`, where it
  used to log a queue time of 0. ([#461](https://github.com/muruhq/muru/issues/461))
- A request held for a group with no workers, scaled to zero, starting its
  host or waiting for an optional group's workers, is now answered 503
  `cold_start_timeout` when its queue timeout passes, with a body saying no
  worker had started. It used to be `queue_full`, which says every worker
  stayed busy, and read as overload in the access log. ([#461](https://github.com/muruhq/muru/issues/461))
- `muructl mcp serve` no longer writes the MCP library's start-up and session messages to standard error. It writes one line of its own when it starts, naming what it serves and how many tools it offers, and a plain warning for each tool call it refuses. ([#463](https://github.com/muruhq/muru/issues/463))
- `muructl deploy --dry-run` now lists the environment variables and secrets the release would get, by name and never by value, each with where it comes from, including `(passed from the daemon)`. ([#464](https://github.com/muruhq/muru/issues/464))
- Release objects from the admin API, `muructl release list`, `release show`, `deploy --json` and the MCP tools now carry the release's live `workers`, `host_running`, `retained_until_unix_ms` and `detected_interface`, which were empty or zero before. ([#464](https://github.com/muruhq/muru/issues/464))
- A deploy that fails because the host could not load the application now says why, in the deploy's error, its `--json`, the `release.failed` event and the release's note in `muructl release list`, instead of leaving the reason to `muructl logs`. ([#464](https://github.com/muruhq/muru/issues/464))
- `muructl serve` creates its admin socket, `serve.json` and `release`
  directory group-writable, as documented, so another user ID in the same
  group can use `muructl` in the container. A permission error on the admin
  socket names the socket and its owner instead of reading "transport error". ([#465](https://github.com/muruhq/muru/issues/465))
- Workers the kernel kills for memory together are each reported as
  `worker.oom_killed` and counted once in `muru_worker_exits_total`, as is
  a worker killed while being replaced, scaled in or starting. ([#465](https://github.com/muruhq/muru/issues/465))
- The scaling diagnosis and figures are more accurate. A decision made
  before the workers first report their CPU says it is waiting for that
  report, instead of calling a CPU-bound release I/O bound. Garbage
  collection of short-lived reference cycles gets its own diagnosis and
  advice. A 95th percentile reads as the bucket it fell in (`under 250 ms`,
  `over 5 s`). Idle workers are shown to two decimal places, and a worker's
  CPU share is shown as at most 100%. ([#466](https://github.com/muruhq/muru/issues/466))
- A rollout's candidate that a failing gate or `muructl rollout abort`
  takes out of traffic is now kept for 10 minutes beside the retained
  release, noted as kept for inspection and not a rollback target. It used
  to take the retained release's place for 30 minutes, labelled as a
  rollback target, so the release a rollback goes to was stopped and had
  to start from cold. ([#467](https://github.com/muruhq/muru/issues/467))
- A retained release's note now says what a rollback to it costs, from
  what it keeps: `a rollback to it is instant` while it keeps workers, `a
  rollback to it forks a worker` with its host alone, and `a rollback to it
  waits for its import` when its host had stopped while idle. It used to
  say instant whatever was kept. By default a group whose `min_workers` is
  0 now retains no worker, so it holds none of the node's budget; an
  explicit `--retain-workers` still applies to every group. ([#467](https://github.com/muruhq/muru/issues/467))
- A worker replaced by the hard timeout counts against a rollout's canary
  when the host decides to replace it: `worker.timeout_killed` is raised
  then, no longer when the old worker exits after its drain grace, whose
  exit is a line in the log. ([#468](https://github.com/muruhq/muru/issues/468))
- An apply whose `muructl` is interrupted while its releases start is now
  still finished by the daemon. A release that then failed to start used to
  stay recorded and held, with no `config.apply_failed` event, because the
  undo stopped with the client. ([#471](https://github.com/muruhq/muru/issues/471))
- A daemon started from a shell with `PYTHONDONTWRITEBYTECODE` set no longer
  turns off the bytecode of releases set to `redirect` or `source`, which
  used to write none while `muructl release show` reported the cache. A
  release that sets the variable in its own environment still writes none. ([#473](https://github.com/muruhq/muru/issues/473))
- A release run as another user under a root daemon now has that user's `HOME`, `USER` and `LOGNAME`, in its host and workers, commands, managed servers and environment builds, rather than root's. `muructl deploy --dry-run` lists them as set by Muru. ([#495](https://github.com/muruhq/muru/issues/495))
- Fixed callbacks registered with `atexit` never running in a worker. They now run in each worker as it stops, after the `on_exit` hook, and in a worker that fails to start, so a library that flushes on exit no longer loses its last batch. ([#496](https://github.com/muruhq/muru/issues/496))
- Fixed a whole shutdown leaving workers no time for their shutdown work: the edge now stops waiting for requests `exit_grace` plus one second before the end of the budget, and each worker is told how long it has, so lifespan shutdown and the `on_exit` hook still run in a container with a stuck request. An application whose lifespan shutdown is too slow is now reported in the log instead of ending with no message. ([#497](https://github.com/muruhq/muru/issues/497))
- Fixed `muructl debug profile`, `trace` and `memory --trace` holding up the worker's control thread for their whole period: the worker now goes on answering `debug status` and `debug stacks`, and giving up requests past the hard timeout, while one runs. A worker runs one such operation at a time and refuses a second with a message saying another is running. ([#498](https://github.com/muruhq/muru/issues/498))
- A `muructl debug` reply larger than 4 MiB arrives; past 256 MiB the
  command says the reply was too large and what to narrow. ([#499](https://github.com/muruhq/muru/issues/499))
- `muructl check --env-file` now reads `export`, single quotes, and comments after a value correctly, through the parser `muructl run` uses, and refuses a line it cannot read by its number. ([#506](https://github.com/muruhq/muru/issues/506))
- A command that cannot enter a muructl serve's run directory now says permission was denied on its socket, rather than that nothing is listening at another path, when it finds no development run or daemon of the user's own. ([#520](https://github.com/muruhq/muru/issues/520))
- Fixed `muructl debug exec` holding up the worker's control thread for as long as its code ran: the worker now goes on answering `debug status` and giving up requests past the hard timeout meanwhile. It runs one such operation at a time, alongside `profile`, `trace` and `memory --trace`. ([#523](https://github.com/muruhq/muru/issues/523))

### Security

- `muructl debug inspect`, and the MCP `debug` tool with `inspect`, now list every environment variable's name but give values only for the variables Muru sets, the interpreter's and the release's own (a secret store's value excepted). `muructl debug inspect --env` shows every value, masked where it looks like a secret as before; the MCP tool never passes it. ([#462](https://github.com/muruhq/muru/issues/462))

### Documentation

- The Kubernetes guide's Deployment sets `failureThreshold: 1` on the
  readiness probe and states how `MURU_SERVE_SHUTDOWN_DELAY` relates to it,
  which keeps a container restarted in place from losing connections. ([#465](https://github.com/muruhq/muru/issues/465))


## 0.1.0a20 (2026-11-07)

### Added

- Added the `serving` key to an application's table in files given to
  `muructl apply`, naming the release that serves. The other releases the
  apply adds are started held, so a release declared beside the serving
  one no longer takes the application's traffic for a moment. Naming a
  release the daemon has promotes it, and `config export` writes the key.
  `--prune` now refuses files that leave out the release that serves. ([#420](https://github.com/muruhq/muru/issues/420))
- Removing a release now records a `release.removed` event saying why:
  `muructl apply --prune` removed it because the applied files do not
  declare it, or a failed apply undid it, naming the release that did not
  start. The event log had shown a release created, ready and stopped, but
  never removed. ([#454](https://github.com/muruhq/muru/issues/454))
- A TLS listener of the daemon now gives a connection the certificate of a
  host that answers on that listener, and a client connecting by IP
  address, which asks for no name, the certificate of the host whose
  `names` include the address it connected to. A host's certificate was
  offered on every listener, and by address only the default host's or
  the first host's. ([#458](https://github.com/muruhq/muru/issues/458))

### Changed

- `muructl apply` without a `serving` key now starts every release it
  adds to an application held except the last in id order, which serves.
  Each took the application's traffic in turn, and the ones before the
  last were drained as soon as they had served. ([#447](https://github.com/muruhq/muru/issues/447))
- `muructl apply` now records and leaves stopped a release it adds that
  neither serves nor is named by a route's traffic or an overlay in the
  same files, and the plan says `stopped` of it. Such a release was
  started held at full size and left running. A rollout, a promotion,
  `serving` naming it, or a route split added later starts it; `--hold`
  still starts every release the apply adds held. ([#449](https://github.com/muruhq/muru/issues/449))

### Removed

- Removed `muructl config export --all-releases`. An export writes the
  release that serves each application and the releases its routes'
  traffic names, which is what applying it elsewhere needs. ([#451](https://github.com/muruhq/muru/issues/451))

### Fixed

- `muructl apply` is now atomic, as the specification says. It starts the
  releases it adds, held, before it writes anything that points at them,
  and a release that does not start stops the apply: the releases and
  applications it added are removed, nothing else changes, and the report
  and a new `config.apply_failed` event name the release. The hosts,
  routes, overlays, client classes, rate limits, access logs and
  promotions are then written in one transaction, and the edge gets them
  in one snapshot. Changes had been made one at a time, a failure left the
  earlier ones in place, and a promotion pushed a snapshot of its own.
  `--no-wait` returns once the releases are recorded, and the daemon
  finishes the apply. ([#439](https://github.com/muruhq/muru/issues/439))
- `muructl config export` now writes the releases its routes' traffic
  splits and client classes name, beside the release that serves. An
  export taken during a split was refused on another node, since its
  routes named releases the file did not declare. ([#440](https://github.com/muruhq/muru/issues/440))
- `muructl apply` now exits 1 when the edge does not take the snapshot
  that carries the applied changes, renewed certificates included, and
  says so in place of a warning; `--json` gives the reason as
  `snapshot_error`. It exited 0, and a renewal the edge refused was
  reported as one it had. ([#441](https://github.com/muruhq/muru/issues/441))
- `muructl apply --prune` now refuses files that leave out a release a
  route they keep names in its traffic, or the application such a route
  sends requests to, naming the route. It removed them, and the route
  lost its share or its application. ([#442](https://github.com/muruhq/muru/issues/442))
- A promotion by hand, by `muructl rollout bluegreen`, the dashboard or the
  API, is now refused while a rollout of the application is under way,
  naming `muructl rollout promote` and `muructl rollout abort`. It went
  ahead and left the rollout judging a candidate against a release that no
  longer served. ([#446](https://github.com/muruhq/muru/issues/446))
- `muructl apply` now refuses to promote, by an application's `serving`
  key, a release whose latest rollout rolled back, by its gates or by an
  abort, and names the rollout's reason. It promoted the release past its
  gates. `muructl rollout bluegreen` still promotes such a release by hand. ([#448](https://github.com/muruhq/muru/issues/448))
- `muructl apply` runs one apply at a time. An apply given while another
  is under way, including a `--no-wait` one the daemon is still finishing,
  waits for it to end and is then planned against what it left, and its
  report says it waited. Two applies had been able to interleave, the
  second planned against desired state the first had yet to commit. A dry
  run does not wait. ([#453](https://github.com/muruhq/muru/issues/453))
- A TLS listener of the daemon now gives a client that asks for no name,
  as every client connecting by IP address does, the default host's
  certificate. The handshake failed, so `https://` to an address never
  connected. ([#456](https://github.com/muruhq/muru/issues/456))
- On Alpine and other musl-based systems, `muructl` now finds the musllinux
  runtime library for a Python installed by uv as well. It read musl's
  version from the interpreter only when the loader's name sat near the
  start of the executable, which in uv's Python it does not, and then found
  no wheel. ([#457](https://github.com/muruhq/muru/issues/457))

### Documentation

- The daemon guide says what id order is when an apply picks the release
  that serves: `rN` ids first, by number, then every other id, by name. ([#443](https://github.com/muruhq/muru/issues/443))


## 0.1.0a19 (2026-11-07)

### Added

- A virtual host and a route each take a `compression` table with the keys
  of the daemon's `[compression]` table. A key the route sets is used,
  else its host's, else the daemon's, so one site or one path can turn
  compression off, name its own content types or compress harder. ([#152](https://github.com/muruhq/muru/issues/152))
- A `[[listener]]` entry takes a `limits` table for the connections it
  accepts: `max_connections`, `max_connections_per_client`, the keep-alive
  timeouts, `max_requests_per_connection`, `http2.max_concurrent_streams`,
  and the limits on a request's head, `max_header_bytes`, `max_headers`
  and `header_read_timeout`. A key it leaves out is the `[limits]`
  table's, and `muructl daemon reload` applies a change. ([#155](https://github.com/muruhq/muru/issues/155))
- A virtual host sets limits for all of its routes: `max_body_size` and a
  `timeouts` table with `queue_timeout`, `request_deadline`,
  `body_idle_timeout` and `response_idle_timeout`. A route takes the same
  `timeouts` table, and each key is the route's, else the host's, else the
  daemon's `[limits]`. A host also chooses which of its requests the
  access log writes, with `access_log`, `slow` and `access_log_exclude`,
  and `canonical_redirect` sends requests for its other names to its
  `canonical` name. `muructl config show --effective` lists each route's
  limits with the level each came from. ([#171](https://github.com/muruhq/muru/issues/171))
- The wait for a thread of requests handed from ASGI to WSGI is measured:
  `muru_handoff_queue_wait_seconds` for each worker, the 95th percentile
  as `handoff wait p95` in `muructl scale status` and the dashboard's
  scaling table, and a diagnosis that names the wait once it reaches
  100 ms. ([#277](https://github.com/muruhq/muru/issues/277))
- Declared commands and `muructl exec` run for the project in the current
  directory when no application is named: `muructl command run migrate`,
  `muructl command list` and `muructl exec -- COMMAND`. With a `muructl
  run` of the project up, or `muructl serve` in the container, the command
  runs through it and its output joins that process's. With nothing
  serving, `muructl` runs the command itself and exits with its status,
  which is how a Kubernetes Job, an init container or a Helm hook runs a
  migration. `--chdir`, `--config`, `--python` and `--runtime-dir` find
  the project, its settings, the interpreter and the runtime library as
  `muructl serve` does. A named application still runs its release's
  command under the daemon. ([#292](https://github.com/muruhq/muru/issues/292))
- A `[[listener]]` entry takes a `proxy` table with the keys of `[proxy]`,
  used in place of it for the connections that listener accepts. A node
  can trust a load balancer's headers on an internal listener and nothing
  on a public one, and `muructl daemon reload` applies a change. ([#316](https://github.com/muruhq/muru/issues/316))
- A virtual host and a route each take a `request_headers` table, with
  `remove` and `set`, and a `response_headers` table, with `remove`, `set`
  and `add`. Request rules are applied before an application, an upstream
  or an authentication handler sees the request. Response rules are
  applied to every response, the edge's own error pages included, so
  security headers can be set for a whole site in one place. An overlay
  can replace a route's tables. ([#325](https://github.com/muruhq/muru/issues/325))
- `muructl debug status` shows an ASGI worker's pool for synchronous code
  as SYNC, the threads running a `sync_to_async` or `asyncio.to_thread`
  call of its `sync_threads`, with SYNC-OLDEST, and `muructl debug stacks`
  names the request on each of its threads. The busy threads are exported
  as `muru_worker_sync_threads_busy` beside `muru_worker_sync_threads`,
  and the dashboard's workers table shows the same. ([#380](https://github.com/muruhq/muru/issues/380))
- `muructl maintenance on --host NAME` puts a virtual host in maintenance
  mode: the edge answers 503 `maintenance` for every route of the host,
  static and upstream routes included, until `muructl maintenance off
  --host NAME`. The host's `maintenance` table names the paths, addresses
  and bypass cookie let through, as a release's does. ([#402](https://github.com/muruhq/muru/issues/402))
- The daemon's access log can be written in the combined log format of
  Apache and nginx, with `access_log_format = "combined"` in `[logs]` or
  on a virtual host. A virtual host's `access_log_file` names a file in
  the log directory that takes its records in place of `access.log`,
  rotated with it. Every JSON record names its virtual host as
  `virtual_host`, and `muructl logs --access --host NAME` shows one
  host's records. ([#403](https://github.com/muruhq/muru/issues/403))
- An application ships the limits its requests need. A release's table,
  and so `[tool.muru]`, takes `max_body_size` and the request timeouts
  `queue_timeout`, `request_deadline`, `body_idle_timeout` and
  `response_idle_timeout` in `timeouts`. A worker group takes the same for
  the requests it serves, and a mount takes `max_body_size`. They stand
  over a virtual host's and the daemon's limits, and a route's own stand
  over them. `muructl run` and `muructl serve` read them beneath their
  flags. ([#404](https://github.com/muruhq/muru/issues/404))
- Added `muructl render APP [SOURCE]`, which writes the release a command
  line describes as a file in the daemon's format, for `muructl apply` or
  a record kept in version control. It takes the settings `muructl deploy`
  takes for a release and needs no daemon. A setting left at its default
  is not written, and `--full` writes every setting with a comment saying
  where it came from.

  - `muructl apply` takes `--hold`, `--no-wait`, `--retain` and
    `--retain-workers`, which act on every release the apply adds as they
    do on a deploy. Its plan and its report say `held` of each release
    started that way.
  - `muructl deploy --dry-run` reports what a deploy would do and changes
    nothing: the id the release would take, each setting with the layer
    it would come from, what becomes of the release that serves, and what
    would refuse the deploy.
  - `muructl run --print-config` names the interpreter the run would use.

  ([#417](https://github.com/muruhq/muru/issues/417))

### Changed

- A worker that serves both WSGI and ASGI now counts each request against
  the side that runs it: WSGI requests against `threads` and ASGI requests
  and open WebSockets against `concurrency`, whichever the release's own
  entrypoint is. An ASGI mount beside a WSGI application no longer shares
  its thread slots, and a WSGI mount beside an ASGI application waits at
  the edge for a thread. A mount's `concurrency` and `max_connections` no
  longer need `interface = "asgi"`. `muru_slots_busy` and
  `muru_slots_total` carry a `side` label, `threads` or `loop`, which
  replaces `muru_async_slots_busy`, and `muru_capacity_utilisation` and
  the autoscaler follow the busier side. ([#362](https://github.com/muruhq/muru/issues/362))
- The dashboards show a worker's and a release's busy slots of its slots
  by side, in a Threads and a Loop column, each shown when a worker has
  that side, where one figure added the two together. ([#395](https://github.com/muruhq/muru/issues/395))
- `sync_threads` now bounds the synchronous code Starlette and FastAPI
  run for `def` endpoints: Muru sets anyio's thread limit to it, where
  anyio's own 40 applied. `muructl debug status` counts anyio's threads
  and asgiref's shared thread for thread-sensitive calls in SYNC, which
  shows the fullest pool, and `muru_worker_sync_threads_busy` and
  `muru_worker_sync_threads` carry a `pool` label: `loop`, `anyio` or
  `asgiref`. ([#396](https://github.com/muruhq/muru/issues/396))
- The callbacks of `muru.asgi.websocket.Handler` run on the event loop's
  pool for synchronous code, sized by `sync_threads`, in a WSGI worker as
  they did in an ASGI one. They took the application threads, which the
  edge counts WSGI requests against, so a slow callback could leave a
  WSGI request waiting inside the worker. `muructl debug status` counts
  the threads running callbacks under SYNC. ([#397](https://github.com/muruhq/muru/issues/397))
- `muructl run`, `muructl serve`, `muructl check` and `muructl deploy` say
  so when a project has both a `muru.toml` and a `[tool.muru]` table in its
  `pyproject.toml`: the `muru.toml` is used and the table is not read. The
  configuration reference now states that the two are never merged. ([#409](https://github.com/muruhq/muru/issues/409))
- The flags and variables that name a configuration file now say whose
  file they mean.

  - `muructl serve --config FILE`, and `MURU_SERVE_CONFIG`, name a project
    settings file read in place of the `pyproject.toml` or `muru.toml`
    beside the code, in the form of a `muru.toml` with serve's settings
    under `[serve]`. The file of serve's keys at its top level is no
    longer read.
  - `--config`, `--state-dir`, `--log-dir` and `--cache-dir` are taken
    only by the daemon's own commands: the `muructl daemon` commands,
    `muructl up`, `muructl mcp serve --up` and `muructl secret`. Every
    other command takes `--socket`, `--run-dir` and `--system`.
  - `MURU_CONFIG` is now `MURU_DAEMON_CONFIG`. A daemon started with the
    old variable set refuses to start and names the new one.
  - `muructl run --print-config` prints the settings the run would use,
    each with where it came from, in the shape of the project's file, and
    `muructl serve --print-config` prints serve's the same way. `muructl
    run --print-config` no longer writes a file in the daemon's format,
    which `muructl render` now does from the settings a deploy takes.

  ([#416](https://github.com/muruhq/muru/issues/416))

### Fixed

- The autoscaler sizes a release whose interface is detected as ASGI by
  its event loop's concurrency, where it was sized by its threads until a
  worker was ready, which could scale a slow-starting application out
  further than its queue needed. ([#377](https://github.com/muruhq/muru/issues/377))
- A release whose application is imported in each worker, or made by a
  factory there, is now listed with the interface its workers detected,
  and its autoscaler is sized by it, where the interface stayed as
  configured. ([#394](https://github.com/muruhq/muru/issues/394))
- On Linux, where a worker's stacks are read from outside, `muructl debug
  stacks` and `muructl debug profile` now name the worker's event loop
  thread, a gRPC mount's threads and the threads an application starts by
  the names Python gives them, cut to 15 bytes where the runtime does not
  know the whole name. They were shown as `thread-N`. ([#405](https://github.com/muruhq/muru/issues/405))
- A file in the daemon's format kept beside a project's code is now named
  `muru.daemon.toml` in the guides, the agent skill and the MCP server's
  description. They called it `muru.toml`, which there is the project's
  settings file, so the example in the coding agents guide could not be
  applied. A `muru.toml` refused for a key of the daemon's format now says
  that it was read as the project's settings and names `muru.daemon.toml`. ([#408](https://github.com/muruhq/muru/issues/408))
- A release's table in a file given to `muructl apply` now gives the
  release its `handoff`, `build.source_builds` and `build.compile_bytecode`
  before the source's own settings, as its other keys do. The table's
  values were ignored and the source's used. A declared release refused
  because its build or bytecode settings differ from the recorded
  release's now names each key that differs, where the list of
  differences was empty. ([#421](https://github.com/muruhq/muru/issues/421))
- A relative `cwd` of a managed server's release in an applied file is now
  taken from the file's directory, as a release's `source` is. It was sent
  to the daemon as written. ([#422](https://github.com/muruhq/muru/issues/422))
- `muructl command run`, when nothing serves the project, now waits after
  Ctrl-C or SIGTERM for the command to end, giving it the ten seconds to
  stop that a timeout gives, and says that it was stopped and why. It
  exited at once, so the command was killed without that time and anything
  it had started could be left running. A second signal kills the command
  at once. ([#426](https://github.com/muruhq/muru/issues/426))
- A command running through `muructl run`, `muructl serve` or the daemon
  is now stopped when that shuts down, as at its timeout: it gets SIGTERM,
  and SIGKILL at the end of its ten seconds or of the shutdown's budget,
  and the `muructl command run` or `muructl exec` that started it says it
  was stopped and why. It was killed without SIGTERM, anything it had
  started was left running, and its caller failed with a protocol error. ([#428](https://github.com/muruhq/muru/issues/428))
- `muructl command run` and `muructl exec`, when nothing serves the
  project, now stop the command when their terminal is closed, as they do
  on Ctrl-C or SIGTERM: they wait for the command to end and exit with
  129. They died at once on SIGHUP and left the command running. ([#429](https://github.com/muruhq/muru/issues/429))
- A command stopped at its timeout, or because its caller went away, now
  has its whole session killed at the end of the ten seconds it is given.
  Only the command's own process was killed, and only when it was still
  running, so a process it had started that ignored SIGTERM was left
  running, and kept the run from ending while it held the command's
  output open. ([#430](https://github.com/muruhq/muru/issues/430))
- `muructl command run` and `muructl exec` now say how a command stopped at
  its timeout ended, and exit with 1, when the command exits with 0 once
  stopped. They printed nothing and exited 0, as if it had succeeded, and
  the MCP server's `run_command` tool reported it as a success. The last
  line of `--json` output now carries `ok`, which is true only for a
  command that exited with 0 and was not stopped. ([#431](https://github.com/muruhq/muru/issues/431))
- `muructl command run` and `muructl exec`, when nothing serves the
  project, now stop the command and wait for it to end when their output
  can no longer be written, as when piped to `head`, and then exit with
  the error. They exited at once, so the command was killed without the
  ten seconds a stopped command is given, and anything it had started was
  left running. ([#433](https://github.com/muruhq/muru/issues/433))
- A second Ctrl-C or SIGTERM to a development `muructl run` that is
  shutting down now kills the commands still running through it at once,
  and the run exits. It waited out each command's ten seconds to stop. ([#434](https://github.com/muruhq/muru/issues/434))


## 0.1.0a18 (2026-11-05)

### Added

- `muructl logs` with no application, against a development run, shows the
  run's application's output, as the `debug` commands take the run's
  application when none is named. The daemon still needs the application
  named unless `--access` is given, and says so. ([#375](https://github.com/muruhq/muru/issues/375))
- `muructl debug inspect` hides a password carried in a URL, whatever the
  variable's name: `DATABASE_URL=postgres://shop:hunter2@db/shop` is shown
  as `postgres://shop:***@db/shop`, and the rest of the URL is kept. A
  name ending in `_DSN` is hidden whole, as those with SECRET, TOKEN,
  PASSWORD, KEY, CREDENTIAL or AUTH in them are. ([#376](https://github.com/muruhq/muru/issues/376))
- `muructl requests` shows the requests in flight now as `muructl websockets`
  shows open sockets: counted by worker group, since the edge queues per
  group, as QUEUED and QUEUED-OLDEST, THREADS (busy of the group's threads)
  and THREAD-OLDEST, and LOOP and LOOP-OLDEST, the columns of the sides the
  release has; and with `--list` each request, the oldest first, with its age,
  state (queued or running), kind (`wsgi`, `wsgi streaming`, `asgi`, `asgi
  streaming`, `grpc`, `handoff` or `upstream`), worker, method and target,
  client and request id. Served by the daemon, a development run and `muructl
  serve`, with `--json` and an MCP tool beside `websockets`. The edge keeps
  the listing beside each request's access log record, spread over several
  maps so that a request's arrival and end never queue on one lock, and a busy
  worker's throughput measured the same with it. ([#379](https://github.com/muruhq/muru/issues/379))

### Changed

- `muructl debug status` shows what each side of a worker holds as of the
  moment it answers: THREADS and THREAD-OLDEST for the application threads,
  counting a request held at `breakpoint()` or streaming its response, and
  LOOP and LOOP-OLDEST for the event loop, open WebSockets left out, in place
  of one IN-FLIGHT count and an OLDEST age that could be a second old and left
  exempt requests out. A worker that does not answer within a second is shown
  from its last report, marked with a star. STATE is `starting`, `ready`,
  `debugging`, `replacing` or `retiring`, ROUTED says whether the edge sends
  it requests, and `--json` carries `state`, `routed`, `threads`, `loop` and
  `stale` in place of `replaced`, `in_flight` and `oldest_ms`. The dashboard's
  workers page shows the same. Every header of a `muructl` table is one word
  now: `QUEUE-P95` in `scale status` and `REQUEST-ID` in `websockets --list`. ([#369](https://github.com/muruhq/muru/issues/369))

### Fixed

- When the edge discards the rest of a worker's response, after an
  internal redirect, an error page in its place or a client that went
  away, it no longer reads each body frame whole into memory first. A
  drained 16 MiB response no longer costs the edge a 16 MiB allocation. ([#346](https://github.com/muruhq/muru/issues/346))
- The note muructl prints when it provides the runtime library now says where
  the wheel came from: `unpacked the runtime library FILE from DIR` for a
  wheel directory, and `fetched the runtime library FILE from PyPI` for a
  download. Before, both said "fetched". `muructl runtime install` and
  `muructl build --runtime-dir` say the same. ([#354](https://github.com/muruhq/muru/issues/354))
- `muructl daemon stop --shutdown` no longer leaves host and edge records,
  empty release directories and the rate limits' buckets in the runtime
  directory. A daemon started in the background now writes `daemon.pid`
  itself and removes it when it exits, so the file no longer names a
  daemon that has gone. ([#355](https://github.com/muruhq/muru/issues/355))
- The errors for a key muru.local.toml does not take now read as sentences:
  `processes is not a key of muru.local.toml, which takes only the [run]
  table and the when key of [build]`, and for `[build]`, `whose [build] table
  takes only the when key`. A scaling table with another key beside
  `mode = 'static'` is now refused with `mode = 'static', the default, takes
  no other key but advisory`, which also names the one key it does take. ([#359](https://github.com/muruhq/muru/issues/359))
- A request whose response ended before its body had been read no longer
  leaves the client connection stuck. On HTTP/1.1 the edge now reads and
  discards the rest of the body, up to 1 MiB, before the end of the response
  goes out, and closes the connection after the response when the remainder
  is larger or slow to arrive; a remainder declared over 1 MiB is given up at
  once. Ending the response first had left the connection waiting on both
  sides with clients such as oha. An ASGI worker whose application answered
  without receiving a body larger than it buffers now drains the rest of the
  body once the response is complete, where it had stopped reading from the
  edge and held up the request and the connection. ([#360](https://github.com/muruhq/muru/issues/360))
- A worker under `muructl debug trace` keeps serving while the trace runs,
  so the trace counts the requests it was run to look at. The host had
  taken the traced worker out of routing, which left the trace with only
  the requests already in flight and reported nothing for an idle worker. ([#361](https://github.com/muruhq/muru/issues/361))
- The `pre_fork` hook now runs in the host before the preload import check,
  so a socket or pipe the import left open and `pre_fork` closes is no
  longer reported, as the check's advice to close it in `pre_fork` says.
  `muructl check` runs `on_load` and `pre_fork` in the same places, so it
  reports what the host would. The hook had run only at the first fork,
  after the check, so following that advice never passed it. ([#365](https://github.com/muruhq/muru/issues/365))
- The preload import check names the module whose import left a socket,
  pipe or thread behind when that module was imported with `from package
  import module` or `from . import module`. It had named the module doing
  the importing instead, since importlib loads such a submodule without
  the check seeing it as an import of its own. ([#366](https://github.com/muruhq/muru/issues/366))
- A request the application failed, or that ran past the soft timeout or
  the request deadline, is written to the access log with the time the
  application ran, where it had shown `app=0.0ms` however long it took.
  The JSON access log's `app_ms` and the application time metric get the
  same figure, for worker, gRPC and managed server requests alike. ([#367](https://github.com/muruhq/muru/issues/367))
- An event a worker raises, such as a request past the soft timeout, an
  event loop stall or a recycle, is one line in a development run's
  terminal and one in a release's log under the daemon: the host's line,
  which now starts with the event's kind, as in `request.soft_timeout:
  worker 0 (pid 5121): ...`. The worker had printed its own line as well,
  and `muructl run` printed the event a third time. The start-up lines
  `worker 0 started as pid ...` and `... is ready` are unchanged. ([#368](https://github.com/muruhq/muru/issues/368))
- `muructl debug memory` writes every size with a unit, as `debug status`
  does: `rss 47.4MB  pss 29.8MB  uss 28.5MB`, and the tracemalloc sizes of
  `--snapshot` likewise. pss, uss and the tracemalloc sizes were bare
  numbers of bytes, since they are seldom a whole number of kilobytes. ([#370](https://github.com/muruhq/muru/issues/370))
- `muructl debug inspect` names a free-threaded build once. For a WSGI
  worker the process model is `free-threaded` already, so the build was
  named twice: `(group default, free-threaded, free-threaded)`. An ASGI
  worker's model is `async`, and its line still ends `async,
  free-threaded` on such a build. ([#371](https://github.com/muruhq/muru/issues/371))

### Security

- Secret files (`as = 'file'`) no longer stay on disk after the release
  that needed them: a release's files are removed when its host stops, and
  a command run with the release gets files of its own, removed when it
  ends. ([#357](https://github.com/muruhq/muru/issues/357))

### Documentation

- The daemon guide says how a daemon run as a container's main process is told
  that its image was built ahead of time: `offline = true` and
  `python_downloads = "never"` in `[tools]`, and `never` as the build setting.
  The daemon does not detect a container, since a development container wants
  the builds and downloads a node does. ([#285](https://github.com/muruhq/muru/issues/285))
- The tutorials show the start-up output `muructl run` prints now: the
  runtime library line, the worker's ready line, the current development
  mode line, the admin socket and the directory watched for changes, and a
  reload as it is printed. ([#372](https://github.com/muruhq/muru/issues/372))
- The debugging guide's pdb sample stops on the `breakpoint()` line, as a
  session does on Python 3.13 and later, and the guide says that an IDE
  stops at the line after it. ([#373](https://github.com/muruhq/muru/issues/373))
- The debugging guide and the specification say what `muructl debug profile`
  costs a busy worker, measured in each way the samples are taken: nothing
  measurable at the default interval, read from outside or in the worker with
  or without the GIL, and a few percent at a 1 ms interval. ([#374](https://github.com/muruhq/muru/issues/374))


## 0.1.0a17 (2026-11-04)

### Added

- Added `access_log`, `access_log_exclude` and `slow` to the daemon's
  `[logs]` table and to an application's table, so the daemon's access log
  can write only errors and slow requests, or nothing, for every
  application or for one. `muructl daemon reload` and `muructl apply` change
  what the running edge writes without a restart, and the reload reports
  log rotation as `[logs] rotation` beside `[logs] access_log`. ([#331](https://github.com/muruhq/muru/issues/331))
- Added each instance of a managed HTTP server to `muructl release show`,
  with its pid and address, and to its JSON as `server_instances`, with
  `index`, `pid`, `address` and `started_unix_ms`, so the server's
  processes can be found without walking the daemon's process tree. ([#333](https://github.com/muruhq/muru/issues/333))
- Added `muructl logging access`, which changes which requests the access
  log writes (`on`, `errors` or `off`) for a period, for one application
  or every one and for some paths or all, and goes back on its own; it
  lists the changes in force and `--reset` puts them back. It works
  against the daemon, a development run and `muructl serve`, and the MCP
  server offers it as the `access_log` tool. ([#334](https://github.com/muruhq/muru/issues/334))

### Changed

- Changed `muructl run`'s and `muructl serve-static`'s `--access-log` to
  mean what it means for `muructl serve` and the daemon: which requests
  the access log writes, `on` (the default), `errors` or `off`. A file is
  now named with `--access-log-file PATH`, which writes JSON lines there
  in place of the terminal and can be combined with `--access-log errors`
  to keep only errors and slow requests in a file. The run table's
  `access_log` takes the same values, and `access_log_file` names the file
  relative to the project. `terminal` and a file path are no longer values
  of `--access-log`. ([#343](https://github.com/muruhq/muru/issues/343))

### Fixed

- Fixed `muructl debug stacks` and whole-worker profiles on Linux with
  Python 3.14 showing only each thread's innermost frames: 3.14's reader
  from outside stops where C code called into Python, so a request stopped
  at `breakpoint()`, or in a callback from C, lost the application's
  frames. On 3.14 the worker is now asked, as on macOS, and read from
  outside only when it does not answer in time. ([#306](https://github.com/muruhq/muru/issues/306))
- Fixed requests to an upstream or a managed HTTP server failing with 502
  `upstream_failed` when the server closed a kept connection just as the
  request went out on it, which servers such as Apache do routinely. A
  GET, HEAD, OPTIONS, TRACE, PUT or DELETE request whose body is empty or
  held whole is now sent once more on a new connection, and is marked as a
  retry. Kept connections are also used for no longer than the server's
  `Keep-Alive: timeout` allows. ([#329](https://github.com/muruhq/muru/issues/329))
- Fixed two things a script reading `muructl --json` tripped over:
  `muructl status` gave the number of applications and releases as `apps`
  and `releases`, the names other commands use for lists, which are now
  `app_count` and `release_count`; and `muructl apply` reported a release
  that failed to start with the outcome `failed` alone, which now carries
  the reason, as `release show` gives it. ([#332](https://github.com/muruhq/muru/issues/332))
- Fixed the access log holding up requests: each line was written by the
  request's own task, so a slow disk or a reader of standard error that
  had stopped, such as a full pipe to a container's log collector, stalled
  serving. Lines now go to a writer thread of their own in batches, and
  when it falls far behind they are dropped and counted in the new
  `muru_access_log_dropped_total` metric instead. ([#335](https://github.com/muruhq/muru/issues/335))
- Fixed a worker's thread staying taken for good when a client went away
  while the edge was sending a file the application had handed over with
  `wsgi.file_wrapper` or the ASGI `pathsend` and `zerocopysend`
  extensions: enough such clients made the release answer every request
  with 503 `queue_full` until it was replaced. ([#336](https://github.com/muruhq/muru/issues/336))
- Fixed static files costing the edge more than they should. Each request
  handed work to the blocking pool three or more times (to find the file,
  once per precompressed variant looked for, to open it and once per 64 KiB
  read, through a second copy), so a small file cost the edge more than an
  application serving it, and a route with a fallback application sent
  large files more slowly. A file is now found, with its variants, in one
  call and opened and read in another, in chunks of 256 KiB, and a file no
  larger than a chunk is sent whole: 1 MiB files cost the edge half the CPU
  and small ones about a third less. ([#337](https://github.com/muruhq/muru/issues/337))
- Fixed offloaded uploads holding up every connection through the edge when
  the spool's disk was slow: each piece of a body was handed to the blocking
  pool on its own, and the spool directory was checked and each request's
  files closed and removed on the threads that serve connections. A file is
  now written in blocks of 256 KiB, each added to its digests with its write
  on the blocking pool, and the rest of the file system work goes there too. ([#338](https://github.com/muruhq/muru/issues/338))
- Fixed large bodies crossing the worker link slowly on macOS, where a Unix
  socket's send buffer starts at 8 KiB, so a response was carried in 8 KiB
  steps with a wakeup on both sides for each. Both ends of the link now ask
  for a 256 KiB send buffer, which on macOS about doubles the requests per
  second for bodies of 64 KiB and up and halves the worker's CPU per
  request. ([#340](https://github.com/muruhq/muru/issues/340))
- Fixed both ends of the worker link filling every frame's buffer with
  zeros before reading the frame into it, a second pass over every byte of
  a large body. ([#341](https://github.com/muruhq/muru/issues/341))
- Fixed the edge holding a large piece of a response body until all of it
  had arrived from the worker before sending any of it to the client. A
  piece of more than 64 KiB is now passed on as it arrives, so the edge
  writes to the client while the worker is still sending. ([#342](https://github.com/muruhq/muru/issues/342))
- Fixed the daemon ignoring `MURU_WHEEL_DIR`: with no `wheel_dir` in its
  `[tools]` table it now takes the runtime library's wheels from the
  directory the variable names, as `muructl run` does, so a prepared
  environment such as a container image or a devcontainer needs no daemon
  configuration file for it. `wheel_dir` in the file wins over the
  variable. ([#344](https://github.com/muruhq/muru/issues/344))
- Fixed static routes reading the whole listing of every directory on a
  request's path to check that each name matches the request's case. The
  cost grew with the directory, so a file in a directory of 5,000 entries
  was served at about a fortieth of the rate of one in a small directory.
  Each name is now checked on its own: macOS reports the name an entry is
  stored under, and on Linux the file systems that keep names as given
  need no further check, a directory that folds case and other file
  systems still being read. ([#347](https://github.com/muruhq/muru/issues/347))
- Fixed files sent with `wsgi.file_wrapper` (and so Django's
  `FileResponse`) costing the edge more than static files. The edge read
  them in 64 KiB pieces, each a separate hand-off and copied twice; it now
  reads them as it reads static files, in 256 KiB pieces, so a 1 MiB file
  costs it half the CPU and is served nearly twice as fast. ([#348](https://github.com/muruhq/muru/issues/348))

### Documentation

- Corrected the daemon's `[tools]` reference and the interpreters guide,
  which said that with `offline = true` builds take their wheels from
  `wheel_dir`. An offline build installs only what the daemon's uv cache
  already holds, and `wheel_dir` is for the runtime library. ([#350](https://github.com/muruhq/muru/issues/350))


## 0.1.0a16 (2026-11-03)

### Added

- Added a `uwsgi` profile for managed HTTP server releases: uWSGI binds
  with `--http-socket` and is given `--master` and a hook that makes TERM
  a graceful stop, which in uWSGI 2.0 would otherwise reload and drop the
  requests in flight. ([#95](https://github.com/muruhq/muru/issues/95))
- Added `max_requests` and `max_lifetime` to a worker group's table, so a
  group's workers can be recycled on a count or a lifetime of their own;
  a group that sets neither takes the release's. ([#150](https://github.com/muruhq/muru/issues/150))
- Added a configuration reference listing every key, with its type and
  default, of the daemon's configuration, applied files, `[tool.muru]`,
  `muru.local.toml` and the `muructl serve` file, and a JSON Schema for each
  file for editors, both generated from the definitions `muructl` parses
  them with. ([#262](https://github.com/muruhq/muru/issues/262))

### Changed

- A zero or an empty value that used to be quietly replaced by the default
  is now refused with a message naming the key: `[compression]`'s
  `min_size = "0"`, `encodings = []` and `types = []`, a route's
  `max_body_size = "0"`, and a maintenance `retry_after` under one second. ([#323](https://github.com/muruhq/muru/issues/323))

### Fixed

- A relative `MURU_STATE_DIR`, `MURU_CACHE_DIR`, `MURU_LOG_DIR` or `MURU_CONFIG`, or the matching `--state-dir`, `--cache-dir`, `--log-dir` or `--config`, is now taken from the directory the command runs in. Before, the runtime library unpacked under it went on the host's `PYTHONPATH` as the relative path, so under the daemon, or `muructl run --chdir`, the host could not import `muru` and exited before its workers were ready. ([#308](https://github.com/muruhq/muru/issues/308))
- On Alpine and other musl-based systems, the runtime library `muructl` fetches or unpacks is now the musllinux wheel. Before, Python 3.11 to 3.13 were taken for glibc and given the manylinux wheel, whose extension cannot load on musl, and Python 3.14 and later found no wheel at all, because `platform.libc_ver()` reports musl's version as `1`. ([#313](https://github.com/muruhq/muru/issues/313))
- When `muructl serve` cannot create its run directory because its user may not, the error now names that user and the Dockerfile line that makes the directory for it, `RUN install -d -o UID -g 0 -m 0770 /run/muru`. Before, it gave the advice for a read-only root filesystem, which did not apply. ([#314](https://github.com/muruhq/muru/issues/314))
- A proxy named with `muructl serve --trusted-proxy` now has the same
  forwarding header types applied as the loopback trust serve has without
  one, `X-Forwarded-Prefix` and `X-Forwarded-Port` included, rather than
  only the four default types of `[proxy]`. ([#324](https://github.com/muruhq/muru/issues/324))

### Documentation

- The container guide installs `muructl` in the build stage with `uv tool install`, which needs no pip, and shows what `muructl build` runs, how `[tool.uv]` settings and `UV_` variables reach it, and the same build with uv alone and `muructl runtime install`. ([#247](https://github.com/muruhq/muru/issues/247))
- The container guide's image makes `/run/muru` for its non-root user, without which `muructl serve` could not start under a plain `docker run`. ([#314](https://github.com/muruhq/muru/issues/314))
- The documentation uses more of a wide screen: its content column grows
  with the window, up to 76em, so wide tables such as the configuration
  reference fit.
- The documentation's home page says what Muru is, why it exists and how it works, including what it offers AI coding agents, with a short start and a guide to the rest of the documentation; the README is a short introduction that points to it.
- The how-to guides are grouped by task, each with a line saying what it covers, and the documentation's sidebar separates using Muru from the project and its design.
- The user guide's pages no longer open with a note of what is built and what is still to come: each describes what Muru does, with any limit stated where it applies, and work still to come is in the roadmap and the issue tracker. The error reference lists the reasons `no_route`, `not_found`, `misdirected`, `sendfile_missing`, `sendfile_refused` and `edge_overloaded`, which it left out.


## 0.1.0a15 (2026-11-02)

### Added

- Added `muructl serve`, which runs one application as a container's main
  process: the edge, controller, host and workers in one process tree,
  production defaults, listening on `0.0.0.0:8080`, with settings from
  `[tool.muru]`, its `[tool.muru.serve]` table, a file named by
  `MURU_SERVE_CONFIG`, one `MURU_SERVE_*` environment variable per flag, and
  the flags, in that order. `--print-config` shows where each setting came
  from. Everything goes to standard output, as text or, with `--log-format
  json`, as JSON objects, and `muructl` commands run inside the container
  reach it through its run directory. ([#102](https://github.com/muruhq/muru/issues/102))
- Added the admin port of `muructl serve`, on `0.0.0.0:9090` by default:
  `/livez`, `/readyz`, `/startupz` and `/metrics` for liveness, readiness
  and startup probes and Prometheus, `/status` with `--admin-status`, and
  `muructl probe ready` (or `live`, `startup`) for a health check in an image
  with no curl. ([#103](https://github.com/muruhq/muru/issues/103))
- Added `--shutdown-delay` and `--shutdown-budget` to `muructl serve`
  (`MURU_SERVE_SHUTDOWN_DELAY`, `MURU_SERVE_SHUTDOWN_BUDGET`). On SIGTERM,
  readiness fails at once. For the delay the listener keeps accepting, with
  every connection closing after its response. The whole stop fits inside
  the budget, so a Kubernetes rolling update loses no requests and needs no
  `preStop` hook. A serve table can now also set `runtime_dir`. ([#104](https://github.com/muruhq/muru/issues/104))
- `muructl serve` now sizes itself from the container's cgroup v2 limits.
  `--processes auto`, the default, is the CPU limit rounded up, not the
  node's cores. With a memory limit, each worker gets a hard limit unless
  one is set: the limit, less headroom and what the host holds after
  preload, divided between the workers. A worker the kernel kills for
  memory anyway is reported as `worker.oom_killed` and counted in
  `muru_worker_exits_total` with the reason `oom_killed`, which `muructl
  run` and `muructl serve` now serve on `/metrics`, beside
  `muru_worker_recycles_total`. ([#105](https://github.com/muruhq/muru/issues/105))
- `muructl serve` runs under an arbitrary user ID with group 0 and a
  read-only root filesystem: everything it writes goes under one run
  directory, `/run/muru` by default, it stops at once naming the volume it
  needs when that cannot be written, and uploads spooled to disk are held to
  `--spool-quota`. ([#106](https://github.com/muruhq/muru/issues/106))
- Under `muructl serve --log-format json`, Python logging writes JSON
  records too. A record that is already a JSON object becomes the line's
  object rather than a string inside another, and a traceback is gathered
  into one record. Every JSON line carries the pod's name, namespace and
  node, and the OpenTelemetry service and resource attributes, when they
  are set. A log collector that splits records at newlines therefore keeps
  each record and each traceback whole. ([#107](https://github.com/muruhq/muru/issues/107))
- Added `muru_capacity_utilisation`: the share of each group's worker
  slots in use, sampled every second and averaged over 30 seconds, for an
  autoscaler such as a Kubernetes HorizontalPodAutoscaler or KEDA. The
  metrics guide shows how to scale on it and on the time requests wait for
  a slot. ([#108](https://github.com/muruhq/muru/issues/108))
- `muructl serve` never builds an environment, installs an interpreter or
  fetches the runtime library: it finds the interpreter in the image and the
  runtime library in the environment or `--runtime-dir` (`/opt/muru` by
  default), and stops naming the build step that should have provided what
  is missing. ([#110](https://github.com/muruhq/muru/issues/110))
- Every Python log record now carries the request it was logged in and
  where it was logged, as `muru_request_id`, `muru_app`, `muru_release`,
  `muru_group` and `muru_worker`, for an application's own format. The
  `json` log format writes the request id as `request_id`. ([#168](https://github.com/muruhq/muru/issues/168))

### Changed

- Log lines now carry a time where it is wanted: every line in the daemon's
  log files, and in output redirected to a file, starts with the full UTC
  time (`2026-11-02T05:42:22.836Z`); `muructl logs` shows it, with
  `--no-timestamps` to leave it off; and `muructl run --timestamps`,
  `muructl daemon run --timestamps`, `timestamps = true` in the run table or
  `[logs] timestamps = true` put it in front of every terminal line. The
  access log's terminal line shows the local clock, the dashboard shows
  times on the browser's clock with the full time on hover, and the daemon's
  own messages read like Muru's other lines, `muru: warning: ...` with the
  event's details in brackets. ([#93](https://github.com/muruhq/muru/issues/93))
- `muructl debug`, `muructl restart` and `muructl logging level` no longer
  need an application against `muructl run` or `muructl serve`, which
  serve only one, so `kubectl exec deploy/shop -- muructl debug stacks`
  works as it is. ([#291](https://github.com/muruhq/muru/issues/291))

### Documentation

- Added a guide to running `muructl serve` as a Kubernetes Deployment:
  probes, a rolling update that loses no requests, a restricted security
  context, sizing from resource limits and resizing, logs for a collector, autoscaling
  with an HPA or KEDA, and migrations as a Job. The container guide gained
  a Compose service. ([#119](https://github.com/muruhq/muru/issues/119))


## 0.1.0a14 (2026-11-01)

### Added

- Added handing a request from a WSGI application to an ASGI one in the
  same worker, enabled with `handoff = "asgi"`: `environ["muru.wsgi_to_asgi"]`
  continues an HTTP request, or a WebSocket upgrade, as an ASGI application,
  and raises `muru.HandoffNotEnabled` without the setting. ([#91](https://github.com/muruhq/muru/issues/91))
- Added commands an application declares in `[tool.muru.commands]`, such as a migration, a backup or creating an account, each a program or a Python callable with checked inputs, including secret ones taken from a secret store. `muructl command list` shows them with each one's last run, `muructl command run` runs one with a release, and coding agents get `commands` and `run_command` MCP tools. ([#96](https://github.com/muruhq/muru/issues/96))
- Added `muructl exec`, which runs a one-off command, such as a database migration, with a release's interpreter, environment, secrets, user and source directory, streaming its output and exiting with its status. A new how-to guide covers database migrations while two releases share a database. ([#122](https://github.com/muruhq/muru/issues/122))
- Added `muructl mcp serve`, a Model Context Protocol server that gives a coding agent the daemon's operations as tools: status, lists, releases, events, logs, worker stacks and the other debug views, metrics, deploy, promote, rollback, drain, rollouts, scaling, restarts, overlays, maintenance, apply and log levels, plus the user guide. Each tool runs the matching `muructl` command with `--json`; `--read-only` and `--allow` limit what the agent may change, and `--up` starts the daemon when none answers. The coding agents guide describes the development loop. ([#197](https://github.com/muruhq/muru/issues/197))
- Added `--json` to every `muructl` command that reports something: status, the lists, releases, rollouts, overlays, scaling, events, logs, metrics, WebSockets, and what deploy, rollback, drain, restart, maintenance and the other changes did. The output is the admin API's answer with its field names, streams print JSON lines, and a failure prints `{"error": ...}` with the same exit status; the JSON output reference lists each command's shape. ([#254](https://github.com/muruhq/muru/issues/254))
- Added `muructl mcp skill`, which prints, installs or checks a skill for coding agents that teaches the development loop under Muru: what releases and traffic are, what deploy, promote, rollback, drain and rollouts do, and what to check after each. The skill is embedded in `muructl` and versioned with it; `install` writes it to `.claude/skills/muru/SKILL.md` (or another directory with `--dir`), `status` says whether the project's copy is current, and the MCP server tells the agent when it is out of date. ([#255](https://github.com/muruhq/muru/issues/255))
- Added handing a request from an ASGI application to a WSGI callable on
  the worker's threads, enabled with `handoff = "wsgi"`, which also lets an
  ASGI mount have `threads` of its own for it. The access log marks a
  request handed across, and `muru_handoffs_total` counts them. ([#273](https://github.com/muruhq/muru/issues/273))
- Added `muru.asgi.register()`, which runs the lifespan of an ASGI
  application that requests are handed to, `muru.loop()`, the worker's
  event loop for WSGI code, and `muru.request_id()`, the id of the request
  being served. ([#274](https://github.com/muruhq/muru/issues/274))
- Added `muru.asgi.websocket.Handler`, an ASGI application that runs a
  WebSocket's connect, message and disconnect events as calls on an object,
  on application threads, so a WSGI application handles WebSockets in
  synchronous code. ([#275](https://github.com/muruhq/muru/issues/275))

### Changed

- Client class and rate limit names follow the same rule as every other name: lowercase letters, digits and hyphens, up to 63 characters, with no hyphen at either end. Names with underscores, such as `ai_crawler`, are refused; rename them, for example to `ai-crawler`. ([#281](https://github.com/muruhq/muru/issues/281))

### Fixed

- Fixed a race in which a request accepted just as the edge began to drain, on Ctrl-C, `docker stop` or an edge replacement, could reach a worker that was already stopping and be answered 502; the drain now waits until the edge has stopped accepting. ([#241](https://github.com/muruhq/muru/issues/241))
- `muructl run` and `muructl check` now refuse the mount, worker group and environment variable names the daemon refuses, and check a group's `match` the same way, so a project that runs in development no longer fails its first deploy over a name such as `async_plain`, and a group named `default` is refused when the project is read rather than when the host starts. ([#280](https://github.com/muruhq/muru/issues/280))
- `muructl run` and `muructl check` now make the daemon's checks of a project's worker groups, mounts, scaling tables, `max_requests` and file hint keys: a group without paths or match, groups asking the same of one path, a group naming a missing mount, a mount path not below `/`, an entrypoint that is not `module:callable`, two mounts at one path or a scaling table that does not resolve fails there as it would fail a deploy. ([#282](https://github.com/muruhq/muru/issues/282))

### Documentation

- Added explanation pages on releases and traffic policies and on how scaling decides, a how-to guide for upgrading Muru, and a reference page for the supported platforms and Python versions. ([#259](https://github.com/muruhq/muru/issues/259))


## 0.1.0a13 (2026-10-31)

### Added

- Added `muructl check`, which loads an application in a throwaway interpreter and reports what a run would fail on: the project's tables, the interpreter against `requires-python`, the runtime library, the entrypoint and its interface, the hooks module and the mounts, and what the import check finds, with `--strict` turning findings into failures and `--env-file` supplying settings the import reads. Nothing is built or served. ([#114](https://github.com/muruhq/muru/issues/114))
- Added version requests for the interpreter: `--python 3.13`, `python = "3.13"` in `[tool.muru]`, a `.python-version` file or `requires-python` name a Python that `muructl run` and `muructl deploy` resolve with uv, and every interpreter is probed before the host starts, so an unsupported one or one outside `requires-python` fails with a message naming both versions. `muructl release show` prints the resolved version and tag, and the daemon's `[tools]` table names uv, where managed interpreters go and whether they may be downloaded. ([#124](https://github.com/muruhq/muru/issues/124))
- The daemon builds a release's environment from `uv.lock` before it starts: a source with a lock and no `.venv` gets one of its own under the state directory, built as the release's user with uv's output in the release log, and the release is `building` meanwhile. `--build`, `--build-extra` and `--build-group` on `muructl deploy`, or the `build` table of a project or a declared release, say when and how; a Python the node lacks is downloaded first when the `[tools]` table allows it. ([#125](https://github.com/muruhq/muru/issues/125))
- Daemon-managed releases write their bytecode to a directory of their own under the state directory instead of the source tree, so an immutable or read-only release directory still gets a cache and cold starts stay fast; a source that already holds compiled bytecode for the interpreter is used as it is. The `bytecode` setting, `redirect`, `source` or `off`, is in the project's `[tool.muru]` table, a declared release or `--bytecode` on `muructl deploy`. ([#126](https://github.com/muruhq/muru/issues/126))
- The `muru` runtime library is provided by `muructl` itself and no longer has to be a dependency of the application: `muructl run` and the daemon put the copy matching their own version on the host's `PYTHONPATH`, fetching the wheel for the interpreter once into the user cache or the state directory. An environment that already has the matching `muru` is used as it is, so offline machines need no flag; `MURU_WHEEL_DIR` and `MURU_OFFLINE`, or `wheel_dir` and `offline` in the daemon's `[tools]` table, cover machines without network. `muructl runtime install` unpacks the library for an image. ([#127](https://github.com/muruhq/muru/issues/127))
- Added the metrics the design named and the daemon did not yet export: `muru_gil_wait_seconds` and `muru_loop_lag_seconds` histograms for each worker, `muru_worker_recycles_total` by reason and `muru_worker_exits_total` by reason, `muru_async_slots_busy` for requests held on ASGI event loops, and `muru_tls_handshakes_total` by listener and result. The metrics guide now lists every family served, including the autoscaler's `muru_workers_desired`, `muru_scaling_decisions_total` and `muru_churn_reaps_total`, and a test keeps the guide and the exposition in step. ([#138](https://github.com/muruhq/muru/issues/138))
- Each worker now times its garbage collections, by generation and by whether requests were in flight, and reports them with its CPU time and GIL waits: `muru_gc_collections_total`, `muru_gc_seconds_total`, `muru_gc_collected_objects_total` and the `muru_gc_pause_seconds` histogram in the metrics, a line per generation in `muructl debug memory` and the dashboard's worker view, a `gc` share in `muructl scale status`, and a diagnosis of "paused by garbage collection" when collection takes a tenth of the workers' time or more. ([#189](https://github.com/muruhq/muru/issues/189))
- Added `muructl build`, which builds a project's environment from `uv.lock`, probes the interpreter and provides the runtime library, and made `muructl run` a build then a serve: a project with a lock and no `.venv` is built on the first run, an existing environment is used as it is and said to be behind the lock when it is, and a change to `uv.lock`, `.python-version` or `requires-python` under reload builds before the new release starts. The build mode is `when` in `[tool.muru.build]` or `muru.local.toml`, or `--build` on the command line. ([#235](https://github.com/muruhq/muru/issues/235))


## 0.1.0a12 (2026-10-31)

### Added

- When `muructl` is a container's PID 1 it starts as an init of its own, forwarding signals to the command, collecting every process that exits so none stays a zombie, and exiting with the command's status; `MURU_NO_INIT=1` leaves that to `tini` or `docker run --init`. ([#99](https://github.com/muruhq/muru/issues/99))
- Added the daemon file's `[shutdown]` table: `on_sigterm` says whether SIGTERM detaches the daemon or shuts everything down, which it does by default as a container's main process so `docker stop` drains; `delay` keeps the edge accepting while connections close after their response, and `budget` bounds the whole shutdown, which `muructl daemon stop --shutdown` now runs as the same sequence, stopping every host at once and the edge last. ([#100](https://github.com/muruhq/muru/issues/100))

### Changed

- `muructl run` reloads on change by default in development mode, as `runserver` and `flask run` do: `--no-reload` turns it off for one run and `reload = false` in the project's run table or `muru.local.toml` for good. A `[tool.muru.run]` table in pyproject.toml (`[run]` in muru.toml) holds the settings only `muructl run` has, such as the port, HTTPS and its certificate, the extra names, the reload patterns, the access log and the dashboard, and `muru.local.toml` beside the project holds the same table for one machine; a flag wins over the local file, which wins over the project's table.\n ([#85](https://github.com/muruhq/muru/issues/85))
- `[dashboard] actions` is re-read by `muructl daemon reload`, which names it in what it reloaded, and a session that has the actions is refused when it tries one while the switch is off, rather than the switch being read once at start and sessions issued earlier acting on. ([#89](https://github.com/muruhq/muru/issues/89))
- `muructl daemon reload` and SIGHUP now apply changes to the `[[listener]]` entries (a changed set takes a new edge, as an upgrade does, with no request lost), the `[limits]` table (sent to the edge in the snapshot, for connections accepted from then on) and the `[[events.sink]]` entries (started, stopped or restarted on their cursors), and the reload names what changed and what was done about it, what is unchanged and what is still read only at start. ([#158](https://github.com/muruhq/muru/issues/158))
- The edge keeps its connections to the workers a snapshot leaves unchanged and connects only to the workers new to it, so an apply no longer reconnects every worker of every application on the node, and a worker that is busy or stopped at that moment is no longer reported as unreachable and replaced by a change that did not touch it. ([#207](https://github.com/muruhq/muru/issues/207))
- `muructl daemon reload`, SIGHUP and an apply of a file that declares the host, changed or not, read every TLS host's certificate and key files again and send the edge those that changed, so a renewal hook needs one command; files that cannot be read, or do not go together, leave the host on the certificate it had rather than serving without TLS, and the reload or apply says so. ([#222](https://github.com/muruhq/muru/issues/222))
- `muructl daemon reload` and SIGHUP now apply the `[secrets.store.NAME]` tables, for the next release to start, and the `[logs]` rotation policy, and the secrets and logging guides say so; before, both were read only at daemon start and neither guide said it. ([#223](https://github.com/muruhq/muru/issues/223))

### Fixed

- Fixed one stopped or frozen worker failing every snapshot apply, so that no routing change landed for any application until the worker was replaced. A worker that does not answer the edge within its 5 s is left out of its pool and the snapshot is applied without it; the daemon records a `worker.unreachable` event naming the worker and the reason, and replaces the worker at once. ([#88](https://github.com/muruhq/muru/issues/88))
- The host is now a subreaper on Linux, as specified: a process a worker started and left behind when a hard timeout or a memory policy killed it reparents to the host, is given the shutdown timeout to finish, stopped and collected, so no zombie or stray process remains, and what the workers leave running is stopped before the host exits rather than holding its pipes open. ([#101](https://github.com/muruhq/muru/issues/101))
- Fixed `muructl apply -f FILE` leaving a release's `sendfile_roots`, and any other path it resolves from the file's directory, relative when `FILE` was given as a relative path, which the daemon then refused as not absolute. The file's directory is made absolute before its paths are resolved. ([#201](https://github.com/muruhq/muru/issues/201))
- The help of `muructl debug exec` and `muructl debug attach` says they are allowed as they are under `muructl run`, and under the daemon when its `[daemon]` table sets `debug_exec`, rather than naming the daemon's table alone. ([#202](https://github.com/muruhq/muru/issues/202))
- Fixed a worker condemned by the hard timeout and then found stalled, by the GIL stall or loop stall timeout, keeping its other requests for the hard drain grace and the shutdown timeout, which a stalled worker can never use: a stall on a worker already being replaced gives up the requests it still holds for the edge to answer and kills it a moment later. ([#203](https://github.com/muruhq/muru/issues/203))
- The daemon no longer pushes a second snapshot for the host's first announcement after a deploy, which repeated the sockets it already routed by: every deploy cost an edge apply it did not need, and a worker that was busy at that moment was left out and replaced for nothing. ([#206](https://github.com/muruhq/muru/issues/206))
- A connection accepted by the edge just before it was replaced, by `muructl daemon upgrade`, whose first request had not yet arrived, was closed without an answer. The replaced edge now waits for that request and answers it before closing the connection. ([#220](https://github.com/muruhq/muru/issues/220))

### Documentation

- The daemon guide lists, in one place, the tables `muructl daemon reload` applies and those read only at daemon start, the systemd guide links to it instead of repeating it, and the reload's message names the same tables. ([#221](https://github.com/muruhq/muru/issues/221))


## 0.1.0a11 (2026-10-30)

### Added

- `muructl run` serves the admin protocol on a socket of its own, in the
  user runtime directory, so `muructl debug` (exec and attach included,
  with no `debug_exec` needed), `metrics`, `logs --access`, `logs APP`,
  `logging`, `websockets`, `status` and `restart` work against a
  development run unchanged, and its dashboard has the workers' status,
  stacks, tasks and memory pages. A command run from the project directory
  finds the run's socket without a flag, `muructl status` says which socket
  it found, and the commands that manage releases, configuration or the
  daemon say they need the daemon. ([#68](https://github.com/muruhq/muru/issues/68))
- Added `SERVER_SOFTWARE` to the WSGI environ: `muru/` and the version, such
  as `muru/0.1.0a11`. ([#79](https://github.com/muruhq/muru/issues/79))
- An application's own static files are served by the edge in development
  and production alike: `[[tool.muru.static]]` entries in the project, or
  `--static /static/=DIR` on `muructl run` and `muructl deploy`, name a path
  prefix and a directory under the source, which the edge serves with the
  cache headers, conditional requests, ranges and precompressed variants
  of a static route, the application taking what no file answers. Under
  the daemon the release the request was routed to serves its own files,
  so a canary's pages get its own assets. ([#86](https://github.com/muruhq/muru/issues/86))

### Changed

- `muructl run` now trusts loopback peers for the forwarding headers, with
  X-Forwarded-Prefix among them, so an application behind a development
  proxy that mounts it under a path (jupyter-server-proxy, code-server) gets
  `SCRIPT_NAME` or `root_path` set with nothing to configure. Only their headers
  are trusted: a loopback peer keeps a client's connection share and
  keep-alive timeout rather than a proxy's. ([#66](https://github.com/muruhq/muru/issues/66))
- The line `muructl run` prints on macOS about reading workers from outside
  no longer reads as an error: it says stacks and profiles come from inside
  the workers, and that this is usual on macOS. ([#76](https://github.com/muruhq/muru/issues/76))
- A reload that fails under `muructl run` is reported as `release r3 failed
  to start: ...; release r2 keeps serving`, naming the attempt, which keeps
  its number as a failed deploy does under the daemon, so the fix after it
  is `r4`. ([#78](https://github.com/muruhq/muru/issues/78))
- A factory named without `factory = true` (or `--factory`) is refused when
  the application loads, rather than failing every request: a callable that
  takes no required arguments cannot be a WSGI or ASGI application, and the
  message names the setting. The same check refuses a callable that does not
  take the arguments its interface passes, two for WSGI and three for ASGI,
  naming the interface to declare when it fits the other one. ([#80](https://github.com/muruhq/muru/issues/80))
- `muructl run --reload-include` adds patterns to the default `**/*.py`
  rather than replacing it, so `--reload-include '**/*.html'` alone still
  reloads on a changed module; an exclude wins over an include, so
  `--reload-exclude '**/*.py'` watches the included patterns alone. The
  start-up line names the directories and patterns watched. ([#83](https://github.com/muruhq/muru/issues/83))
- A deploy carries every setting a flag can set forward from the previous
  release when neither its flags nor the source's `[tool.muru]` table give
  it: timeouts, the memory policy, environment variables and secrets by
  name, hooks, preload and the rest, as the entrypoint, interpreter,
  processes and threads already were, so a `--timeout soft=3s` given once
  no longer vanishes on the next plain `muructl deploy`. Tables come from
  the source alone, and `muructl deploy --fresh` ignores the previous
  release. ([#84](https://github.com/muruhq/muru/issues/84))
- A request that condemns its worker is answered at once rather than after
  the drain grace and the shutdown timeout: the hard timeout answers the
  stuck request `504 hard_timeout` when it replaces the worker, and a loop
  or GIL stall, or a worker gone silent, answers every request the worker
  held `502 worker_stalled`, while the worker's other requests still get
  `hard_drain_grace` to finish. A worker is silent once its next report is
  the GIL stall timeout late, rather than the moment a report is late, and
  a worker condemned by the silence check and its own stall event is
  replaced once. ([#87](https://github.com/muruhq/muru/issues/87))

### Fixed

- Fixed relative paths in an applied file being taken from the daemon's
  working directory rather than the file's: a route's or an overlay's
  `static` directory, `sendfile_roots`, a host's and a route's error page
  files, an upstream's `tls.ca` and a client class's lists are now
  resolved from the file's directory, as `source` and a host's TLS files
  already were. `muructl run` reads `--tls-cert`, `--tls-key`, `--python`
  and `--reload-dir` relative to the project (`--chdir` or the directory
  given) rather than the current directory, and `--print-config` writes an
  interpreter inside the project, such as its `.venv`, as a relative path.
  A host's or route's error page file that does not exist is refused by the
  apply, rather than by the edge once the snapshot reaches it. ([#64](https://github.com/muruhq/muru/issues/64))
- Fixed a worker's `print()` output being lost. The worker's standard output
  is now line-buffered, so each line reaches the terminal or the release log
  as it is written, and whatever is still buffered is flushed when the worker
  exits. ([#65](https://github.com/muruhq/muru/issues/65))
- Fixed the hard timeout not firing for a request stuck in C code holding
  the GIL once a second request reached the same worker: the second
  request's arrival blocked a link thread on the interpreter, which stalled
  the worker's reports to the host. A request's lookup of its mount no
  longer touches the interpreter, and the reports come from a thread of
  their own. ([#67](https://github.com/muruhq/muru/issues/67))
- `breakpoint()` under `muructl run` names a command that works: the line
  reads `muructl debug attach APP --worker N` with the application as the
  run calls it, and the attach opens a pdb session in the request through
  the run's admin socket, with no `debug_exec` to set. ([#69](https://github.com/muruhq/muru/issues/69))
- Fixed a held release of the default application, with no host declared,
  not answering a `Muru-Preview` header or cookie: the request went to the
  serving release. The `release.ready` event also says "1 worker" rather
  than "1 workers". ([#70](https://github.com/muruhq/muru/issues/70))
- Fixed a WebSocket that had sent nothing since it connected being killed
  with 1011 when its worker stopped, after `shutdown_timeout`, rather than
  closed with 1001 at once as a socket that had exchanged a message was. ([#71](https://github.com/muruhq/muru/issues/71))
- The development dashboard's In flight tile counts requests not yet
  answered, as `muru_requests_in_flight` does, rather than staying at 0
  while WebSockets are open, and the workers table's column is now Busy:
  slots handling a request or holding an open WebSocket. ([#75](https://github.com/muruhq/muru/issues/75))
- WSGI application threads carry the runtime's names, `muru-app-0` and so
  on, in Python too, so logs and thread listings no longer call them
  `Dummy-1`. ([#77](https://github.com/muruhq/muru/issues/77))
- `muru.context().release` under `muructl run` is the release the terminal
  names, `r1` and then `r2` after a reload, rather than `dev` every time. ([#81](https://github.com/muruhq/muru/issues/81))
- Fixed a run directory too deep for the workers' socket paths, or given as
  a relative path, failing only once a release started, or after a 30 s wait
  for a daemon that never answered. `muructl daemon start` and the daemon
  refuse it at start, saying how much room an application's name has, and a
  release's host says so too when its socket directory is too long. ([#82](https://github.com/muruhq/muru/issues/82))
- Fixed a profile of workers read from outside, on Linux, dropping a worker
  after one failed read, which could leave it with no samples while requests
  were starting and ending: a failed read is now skipped and the worker
  sampled again, and a stacks read is tried again. Such a profile also names
  each function by the line it starts on, as a profile read from inside
  does, rather than by the line that was running, so a function's samples
  are counted together.
- Fixed `muructl debug attach` detaching with the session reported as still
  open when pdb wrote once more before the debugged code went on: the
  detach now waits for the session to end.

### Documentation

- Added eight tutorials: an ASGI application with WebSockets, deploying with the daemon and rolling back, a first canary, moving from gunicorn to Muru, a first Django site, scaling under load, finding a slow request, and two sites on one node. The Flask and Django guide now says how to serve Django's static files under `muructl run`, which `DEBUG` alone does not do.
- Corrected the status notes of the mounts, secrets, metrics and worker recycling guides, which still listed as coming the groups `mounts` subset, per-application users, the worker CPU and scaling metrics and per-group memory and timeout settings.


## 0.1.0a10 (2026-10-28)

### Added

- Added `concurrency` and `max_connections` on an ASGI mount: the requests
  it runs at once on each worker, as slots of its own at the edge, and the
  open WebSockets it holds apart from them, so sockets on a `/ws` mount no
  longer take the WSGI application's threads.
- Added `host` and `method` lists to a worker group's `match` table: a
  group takes a request when its path is under one of the group's paths
  and every list given names the request's client class, host or method.
  A group asking more of a request comes before one asking less, and two
  groups asking the same of the same path are refused.
- Added `muructl restart APP[@RELEASE] --worker N`, which replaces one worker
  with a fresh one the way a recycle does, with `--pid` to name it by process
  id, `--all` for every worker in turn, `--force` to take it out of routing
  and kill it at once with its stacks in the log, and `--no-wait`. The event
  is `worker.restarted`. A restart resets the worker's state but loads no new
  code; new code is a new release.
- Added a worker group's `mounts` list, the named mounts its workers serve
  beside the default mount: the host still imports every mount, a worker of
  the group realises and declares only its own, and a group's paths must lie
  within the mounts it serves.
- Added optional worker groups: a group with `optional = true` is one the
  release is ready without. Its workers join as each listens, its requests
  wait for one until the queue timeout rather than going to the default
  group, and a worker of it that cannot start is given up instead of
  stopping the release.
- Added per-group timeouts and memory policy: a worker group's `timeouts`
  table may set the soft, hard, hard drain grace, loop stall and GIL stall
  timeouts, and its `memory` table any memory limit, each key the release's
  when absent. `shutdown_timeout` and `websocket_drain_grace` stay with the
  release.
- Added the GIL stall timeout: every worker, WSGI or ASGI, now has a native
  thread that attaches to the interpreter every half second, and a worker in
  which no thread has run Python for `gil_stall_timeout` (30 s by default,
  `--timeout gil_stall=`) is replaced as for the hard timeout, with a
  `worker.gil_stalled` event and its stacks in the log. The host also
  replaces a worker whose reports have stopped for that long, such as one
  stopped by a signal.
- Added the dashboard actions beside maintenance mode: a session that may
  act can promote a ready release, roll an application back, drain a
  release, pin a worker group's count or unpin it, and restart a worker,
  each a form on the page or a POST to `/actions/NAME` for a script, and
  each recorded as a `dashboard.action` event.
- Added the edge's retry of a request no worker has read: when the worker
  chosen cannot be connected to, or closes its connection before the
  request head reaches it, as a worker that is stopping does, the request
  goes to another worker. Retries are counted in `muru_request_retries_total`
  and marked `retried` in the access log; a second failure is 502
  `worker_unavailable`. A request a worker has read is never sent again.
- Added worker inspection to the daemon's dashboard: each running release
  links to a page of its workers, with their status refreshed every two
  seconds and their stacks merged across workers, and each worker to a page
  of its own with its status, stacks, asyncio tasks and, on request, its
  memory, as `muructl debug` shows them; the same answers are served as JSON
  at `/v1/debug/OP?release=APP@RELEASE`.

### Fixed

- Fixed Ctrl-C on `muructl run` answering requests in the stopping window
  with 502 `worker_crashed`, and the host logging its stop twice: the edge
  now stops accepting and finishes the requests it holds before the host is
  told to stop, and only `muructl` tells it, since the host and its workers
  no longer share the terminal's process group.


## 0.1.0a9 (2026-10-27)

### Added

- Added `muructl release show`, which prints one release's state, source,
  interpreter, entrypoint and sizes, with its worker groups and mounts, and the
  interface each entrypoint was detected as when it is declared `auto`.
- Open WebSockets are now visible: the `muru_websocket_connections` gauge,
  `muru_websockets_closed_total` by who closed and how, and the
  `muru_websocket_duration_seconds` histogram; `muructl websockets`, which
  counts open sockets by endpoint with identifiers in paths folded together,
  or lists them with `--list`; the count in `muructl status` and
  `muructl release show`; and the dashboards' WebSockets table, tile, chart
  and `/v1/websockets`.

### Changed

- A WebSocket's request now ends when the application accepts it: its
  access log line is written then, with the handshake's time, and a second
  line with the same request id is written when it closes. Its lifetime no
  longer goes into `muru_request_duration_seconds`, the latency charts or
  the rollout gates, and it no longer counts in `muru_requests_in_flight`
  once accepted.
- `muructl run` now prints a line for each worker group and each mount when it
  starts, the host says what each mount's entrypoint is served as (also when
  the workers import the application themselves), the serving line names the
  event loop a WSGI release has beside its threads when a mount is ASGI, and
  counts of one are singular: "1 worker of 4 threads".

### Fixed

- A worker told to stop no longer leaves its open WebSockets to be cut off:
  after the new `websocket_drain_grace` timeout (none by default) it closes
  each with 1001, which the application sees as `websocket.disconnect` and
  the client as a close it can reconnect after, where before the client got
  1011 once the worker was killed or gave up 30 seconds later. Workers are
  now killed `websocket_drain_grace` plus `shutdown_timeout` after being
  told to stop, as the timeouts guide says, and a drained release's workers
  no longer outlive the release being reported stopped.

### Documentation

- The Flask and Django guide no longer says a Flask client sees Muru's error
  page for an exception: Flask answers with its own page unless
  `PROPAGATE_EXCEPTIONS` is set, and Django unless `DEBUG_PROPAGATE_EXCEPTIONS`
  is set, as the guide now shows.


## 0.1.0a8 (2026-10-27)

### Changed

- Both dashboards may now be shown in a frame by a page of the same origin,
  such as a JupyterLab pane through jupyter-server-proxy; other sites still
  may not frame them.

### Documentation

- The README and the documentation now describe what the daemon does today,
  with canaries, traffic policies, scaling and the other features added in
  0.1.0a5 and 0.1.0a6, instead of describing development mode as the only
  part that works.


## 0.1.0a7 (2026-10-27)

### Added

- Added `muructl dashboard login --token`, a bearer token for scripts that read the dashboard's JSON gateway or act through it, and `--url` (or `MURU_DASHBOARD_URL`) to print the login link under the address a tunnel or proxy serves the dashboard at. The dashboards' pages now use relative addresses, so they work behind a proxy that serves them under a path, such as jupyter-server-proxy.

### Changed

- CLI help, messages and warnings no longer refer to the sections of the design specification or to implementation phases, and the `muructl run` warnings that said the daemon was still to come now point to `muructl daemon start`.
- The daemon's dashboard and JSON gateway now need a signed-in session for every page, not only for the actions: `muructl dashboard login` gives a link for a session that may look, `--actions` one that may act, which `actions = true` in the `[dashboard]` table must still allow, and `/metrics` needs none. Scripts that read the gateway need a token from `muructl dashboard login --token`.


## 0.1.0a6 (2026-10-27)

### Added

- Added CORS for gRPC-Web: a release's `grpc_web_origins` has the edge answer preflights and add the CORS headers to calls from the origins it names.
- Added TLS fingerprints: the edge computes the JA4 of each TLS connection's ClientHello, client class rules match it with `ja4` and `ja4_list`, and applications find it in `muru.tls`.
- Added `h2c` on a listener, naming the clients that may speak HTTP/2 in cleartext on it; another client opening with HTTP/2 is answered 505, and its HTTP/1.1 requests are served.
- Added `muru.deadline` to the WSGI environ and `deadline` to every ASGI scope's `extensions["muru"]`: when the edge gives up on the request, in seconds since the epoch.
- Added `muructl config export --resolve-rollouts`, which writes a rollout under way as where it stands: the candidate declared beside the serving release, and the application's routes splitting traffic between them at the candidate's current share.
- Added `muructl debug attach --dap`, which carries the Debug Adapter Protocol between an IDE and debugpy in a worker, through muructl, a waiting `breakpoint()` stopping at its next line once the IDE has attached.
- Added `muructl debug memory --snapshot`, `--diff` and `--drop`, to compare a worker's allocations between two chosen moments, and a traced worker taking no new requests while another worker of its group can.
- Added `muructl debug profile --path` and `--requests` to sample only the requests chosen, and `--format pstats` to write the samples as Python's pstats.
- Added `muructl debug profile`, which samples every thread running Python in a release's workers for a period and writes collapsed stacks for a flame graph, `debug trace`, which counts calls and time with sys.monitoring (Python 3.12 and later), `debug memory`, which reports sizes, gc state and the commonest objects and traces allocations with tracemalloc over a period, and `debug exec`, which runs a snippet in the workers when the daemon's `[daemon] debug_exec` allows it. A request past the soft timeout is now the event `request.soft_timeout` with where it was, and the `worker.timeout_killed` and memory `worker.recycled` events say where the stuck request was and what the worker held most of.
- Added client class routes to overlays: `routes.NAME.client_routes` gives a client class a route of its own at the route's host and path while the overlay is active, changing the route for that class alone or adding a copy of the route, and `muructl overlay preview`, `promote` and `config show --effective` cover them.
- Added client classes and rate limits in applied files: `[[client_class]]` and `[rate_limit.NAME]` tables that `muructl apply` reads are recorded and reach the edge, after the daemon file's, and `muructl config export` writes them out.
- Added client classes and rate limits: `[[client_class]]` rules in the daemon's configuration file classify each request by user agent (substrings, regular expressions or a list file read again when it changes), address, headers and cookies, with claimed crawlers confirmed by DNS, and the class reaches the access log, the `client_class` label of `muru_requests_total` and the application as `muru.client_class`; `[rate_limit.NAME]` token buckets, keyed by address prefix, class, header or cookie and named by hosts and routes, reject with 429 and Retry-After, delay or only log, counted in `muru_rate_limited_total`; and a route's `methods` refuses methods with 503 `read_only` or 405, while its `mode` reaches the application as `muru.mode`.
- Added debugger attach: `breakpoint()` in a worker waits for `muructl debug attach`, out of the request timeouts, and `debug attach` opens a pdb session there, carried line by line through the daemon, or on a thread of its own when no breakpoint waits; it is allowed where the daemon's `[daemon] debug_exec` allows exec.
- Added draining and pinning of a debugged worker: while a `muructl debug attach` session is open the worker takes no new requests and is not recycled, killed or scaled in, and `muructl debug status` shows it as `debugging`.
- Added error page selections to overlays: `routes.NAME.error_pages` chooses the route's page for a status or `status:reason` while the overlay is active, each key in place of the route's own, and `muructl overlay preview` and `config show --effective` show the pages chosen.
- Added gRPC mounts: a mount or a release with `interface = 'grpc'` serves the services a registration function adds with grpcio-generated code, synchronous handlers on threads and asynchronous ones on the event loop, all four kinds of call over h2 and h2c, each call balanced across the workers, with grpc-timeout deadlines, request decompression, the standard health service answered by the edge, server reflection with `reflection = true`, and gRPC-Web translated at the edge. grpcio has no free-threaded wheels, so gRPC mounts need a regular build.
- Added overlays: `[overlay.NAME]` tables in applied files change named routes (site mode, method restrictions, a traffic pin or split, the target and rate limits) and applications' maintenance mode while active, without changing the base configuration, activated by hand with `muructl overlay activate` (for a time or until one) or by a one-off or recurring (cron and duration) schedule in a named time zone, advisory schedules that only report, latched ones that stay active until ended, warm-up that starts a release ahead of each window, with preconditions on a release being ready, conflicts between overlays refused unless priorities settle them, and `muructl overlay list`, `end`, `preview` and `promote`. Routes take a `name` by which overlays reach them. A signed webhook, served from the daemon's `[overlay_webhook]` table, activates and ends overlays declared with `trigger.external = true`; `muructl config show --effective` shows the configuration with the active overlays applied and what each sets; and the daemon warns when the system clock that schedules follow is not synchronised.
- Added reading workers from outside with PEP 768 on Linux and Python 3.14 or later: `muructl debug stacks`, the stacks captured before a hard-timeout kill, and `muructl debug profile` read the worker without its cooperation, so a worker holding the interpreter still shows its stacks.
- Added rollouts for an application reached as the default on a daemon with no host declared: the canary's share and previews apply to its requests as a route's policy would.
- Added rollouts, scaling and maintenance mode to the daemon's dashboard: the rollouts under way and the latest that ended, each worker group's workers, policy, CPU, GIL wait, loop lag, diagnosis and last decision, and when an application went into maintenance, on the page and as `/v1/rollouts` and `/v1/scaling`.
- Added routing on a client class: a route's `match = { client_class = [...] }` makes it a route for those classes, so routes for different classes may share a path; a traffic policy's `classes` gives a class a release, or an upstream, of its own; and a worker group's `match` takes those classes' requests ahead of the other groups. `muructl apply` refuses classes the daemon's file does not define.
- Added scale to zero: a spare or target group with `min_workers = 0` drains its last worker once idle and the next request waits at the edge while one forks, `host_idle_timeout` stops an idle release's host too until the next request starts it, and a retained release keeps one worker per group (`muructl deploy --retain-workers`), dropping to its host alone and then stopping when the node is over its memory budget.
- Added scheduled capacity and deploy freezes: `[[app.NAME.schedule]]` entries, one-off or recurring, raise a worker group's floor and ceiling for their windows, with warm-up, `scale_in = 'hold'` and the floor shared by traffic during canaries; overlays set the same under `apps.NAME`; `muructl scale --min N --until TIME` sets a floor for a while; and `freeze_deploys` refuses deploys, applies that deploy, rollouts and promotions unless `--override-freeze` is given, which is recorded as an event.
- Added shared rate limit buckets: under the daemon the buckets are in shared memory, so a replaced or restarted edge draws from the buckets its predecessor left.
- Added the application-level site mode: an overlay's `apps.NAME.mode`, with `deny` and `answer`, sets the mode and refused methods on every route of the application while the overlay is active.
- Added the dashboard's first action: with `actions = true` in the `[dashboard]` table, a browser signed in through a single-use link from `muructl dashboard login` turns an application's maintenance mode on and off from the page, each action CSRF-protected and recorded as a `dashboard.action` event.
- Added the loop stall timeout: an ASGI worker whose event loop has not run for `loop_stall_timeout` (10 s by default, `--timeout loop_stall=`) is replaced as for the hard timeout, with the event `worker.loop_stalled`.
- Added the node's budget: the `[daemon.budget]` table caps the workers, memory and CPU the releases on the node hold between them, scale-outs are admitted against it with the highest `[app.NAME] priority` first, a release whose memory does not fit is not started once retained releases have made way, schedules are checked against it when applied and ahead of each window, and `muructl daemon status` shows what is held.
- Added the release settings' layers to `muructl config show --effective`: each serving release's entrypoint, interpreter, sizes, recycling limits, timeouts, memory policy and redirect settings, with whether each came from the release table or deploy flags, `[tool.muru]`, the source's `.venv`, the previous release or the default.
- Added the workers' own scaling signals: CPU time, GIL wait and event loop lag, reported every memory check interval, shown by `muructl scale status` with a diagnosis of each group's bottleneck and the tuning it suggests, which every `scaling.decision` event carries too, and `muru_worker_cpu_seconds_total` in the metrics.
- Added threads of a mount's own: a WSGI mount's `threads` is a pool only it uses, or `{ reserved, max }` to reserve some and borrow the shared threads beyond them, and a gRPC mount's `threads` sizes its handlers' pool.
- Added two canary gates: `--max-p99` on the candidate's 99th percentile request time, and `--max-worker-faults` (0 by default) on its worker crashes and timeout kills, which rolls back at once, before the step has the requests the other gates need.
- Added two canary gates: `--max-queue-wait`, the candidate's 95th percentile wait for a worker thread, and `--probe URL`, repeatable, a URL requested through the edge from the candidate and the baseline every 5 seconds by preview, which rolls back when it fails on the candidate alone.
- Added upload offloading: a route with `upload = 'multipart'` or `'raw'` makes the edge receive the body and store each file before the application sees the request, hashing it as it arrives, and pass the files to the worker by descriptor; a multipart form arrives with each file field replaced by `FIELD.name`, `content_type`, `size`, `sha256` and `ref` fields, a raw upload with an empty body, and `muru.uploads.files()` and `get()` give upload objects with `open()`, `save()`, which links the file into place where it can, and `path`. A route's `max_body_size`, `max_file_size`, `max_files`, `hash` and `spool_quota`, and the daemon's `[limits] spool_quota`, are answered at the edge with 413 `upload_too_large` or `too_many_files` and 507 `upload_spool_full`, and `precheck = true` asks the application with the headers alone before the body is read.

### Changed

- A static worker group left above its count when a pin is lifted now returns to its count one worker a minute, instead of keeping the pinned count until the next deploy.

### Fixed

- A release is now `ready` only once the edge has been given it, so a request made as soon as `muructl release wait` returns reaches the new release; before, the wait could return a moment before the edge routed to it, and the request was answered 503.
- Fixed a client class rule whose `user_agent_list` or `address_list` held no entries matching every request: an input from an empty list now matches nothing.
- Fixed a native deploy after a managed server release failing to start: it took the server release's worker count of zero as its own.
- Fixed a worker whose default mount is WSGI running on a single thread when it also had an ASGI or gRPC mount: it now has its `threads`.
- `Upload.save()` on Linux with Python 3.13 and earlier now links an upload without a spool path into place, as it does on 3.14, instead of copying it.
- Fixed the daemon freezing when the routing changed while a worker was stopped or frozen: the edge now gives up on a worker that has not answered HELLO within 5 s and keeps its routing, the change fails naming the worker, and the daemon waits at most 30 s for an edge to apply a snapshot.

### Security

- Updated the zstd library the edge and the daemon use to 0.14.3, for RUSTSEC-2026-0391, RUSTSEC-2026-0398 and RUSTSEC-2026-0403.

### Documentation

- Documented A/B cohorts by header or cookie, a client class given a release by a traffic policy's `classes`, and routes of one application on different releases, in the traffic guide.
- The PROXY protocol is no longer listed as coming: it moved to the specification's future ideas (ADR 0029), and the trusted proxy settings remain the way a proxy passes on the client's address.


## 0.1.0a5 (2026-10-25)

### Added

- Added HTTP upstreams: an `[upstream.NAME]` table names an unmanaged HTTP server, by `host:port` or `unix:/path` addresses and `http1`, `h2c` or `h2` with TLS, that a route, a static route's `fallback`, a traffic share named `upstream:NAME` or an authentication sub-request can target; requests are re-serialised with forwarding headers and re-framed bodies, addresses take requests in turn, one whose requests fail is ejected and tried again gradually, a `health` table probes a path, `muru_upstream_health` reports each address, `trust_muru_headers` lets an upstream redirect internally, and `muructl upstream list` shows what is applied.
- Added authentication sub-requests: a route's `auth` table names an application path the edge asks, with a bodiless GET carrying the client's headers, before it serves the route, whether an application, a static directory or a WebSocket upgrade; 2xx allows the request and adds the answer's `copy_headers` to it as trusted headers, 401, 403 and redirects go back to the client as the handler answered them, and anything else is 503 `auth_unavailable`; the handler sees `muru.auth_request`, `muru.original_method`, `muru.original_uri` and `muru.original_host`, allowing decisions can be cached with `cache = { ttl, key }`, and `muru_auth_requests_total` counts decisions by result.
- Added custom error pages and maintenance mode: `error_pages` by status or `status:reason` on a route, a release (or `[tool.muru]`), a host or in the daemon's file, each a `file`, a `template` with `{status}`, `{title}`, `{reason}`, `{description}`, `{request_id}`, `{retry_after}`, `{host}` and `{path}`, or an application `path` the edge asks for the page as an internal sub-request that sees `REDIRECT_STATUS` and `muru.error_reason`; `error_override` to replace an application's own error responses (`when` = `all`, `empty_body`, `not_json` or `html_only`, opt out per response with `X-Muru-Error-Override: off`); and `muructl maintenance on|off APP`, which serves 503 `maintenance` at the edge with exemptions by path, address and bypass cookie from the release's `[maintenance]` table.
- Added file hints: a `wsgi.file_wrapper` object returned as the response iterable, and the ASGI `http.response.pathsend` and `http.response.zerocopysend` extensions, pass a duplicate of the file's descriptor to the edge on a FILE frame, which sends the range itself while the application's file is closed; an `X-Muru-Sendfile` response header, or the second header `sendfile_header` names such as `X-Sendfile`, makes the edge serve a file inside the release's, mount's or trusted upstream's `sendfile_roots` with static-file behaviour, and `muructl deploy --sendfile-root DIR` and `--sendfile-header NAME` set the keys.
- Added internal redirects: an application answers with `X-Muru-Redirect: /path` (or `X-Accel-Redirect` and the CGI local redirect where a release or mount opts in) and the edge serves the request from there, a protected file from a static route marked `internal = true` or another application path, with the client's headers kept, the application's `Content-Disposition` and cache headers carried over, `REDIRECT_URL`, `REDIRECT_QUERY_STRING` and `REDIRECT_STATUS` for the target, and `muru.is_internal()` to tell such a request. Routes and mounts can be `internal` and name the applications whose redirects may reach them in `accept_redirects_from`; a client's own `X-Muru-*` request headers never reach an application.
- Added managed HTTP server releases: a release with `kind = 'http'` runs a `command` such as gunicorn, uvicorn, Granian or mod_wsgi-express (or any server with the `generic` profile), as instances the daemon binds to Unix sockets or loopback ports, probes for readiness, restarts when they exit and stops with the profile's signal; the edge routes to it as an upstream named after the release, so traffic policies, canaries, drains and rollbacks work between it and native workers of the same application, and `muructl deploy --server`, `apply`, `config export` and `release list` know it.
- Added rollouts: `muructl deploy --hold` starts a release without traffic, `muructl rollout canary` gives it a growing share of the application's requests step by step with gates on its 5xx rate and p95 judged against the release that serves, rolling back on a failing gate and promoting when every step passes, `muructl rollout bluegreen` moves all traffic at once, and `rollout status`, `pause`, `resume`, `promote` and `abort` follow and control a rollout. Each change is a `rollout.*` event.
- Added the autoscaler: a `scaling` table on a release or a worker group with the spare and target modes, bounds, windows and a churn budget sizes the group from the edge's slot and queue signals, every decision an event with its reasons; `muructl scale status` shows the policy, workers, signals and churn, `muructl scale --processes N` pins a group's count and `--unpin` hands it back, and `muru_workers_desired`, `muru_scaling_decisions_total` and `muru_churn_reaps_total` join the metrics.
- Added the soft timeout: `soft_timeout` in a release's `timeouts` table, or `--timeout soft=30s`, interrupts a request that runs past it by raising `muru.RequestTimeout` in its thread (waking one that waits for the request body) or cancelling its ASGI task, logs where it was, and answers 504 `soft_timeout` unless the application catches the exception and answers for itself. The hard timeout must exceed the soft timeout by at least 5 seconds.
- Added traffic policies: a route's `traffic` table shares requests between an application's releases by percentage, with clients hashed to stable buckets by an anonymous id cookie the edge issues, a header, a cookie or their address; `sticky = true` keeps a client on its release through a cookie, with a grace period before a superseded release drains; and the `Muru-Preview` header or `muru_preview` cookie pins a release, including one with no share. Releases a policy names are kept running. `muru.context().release` now reports the release id.

### Fixed

- A client whose WebSocket message was over the limit, or whose frame was malformed, could see the connection reset instead of the 1009 or 1002 close frame: the edge now reads away what the client is still sending before it drops the socket.
- Streaming responses (`text/event-stream` or `X-Accel-Buffering: no`) and accepted WebSockets no longer count toward the hard timeout, which replaced the worker of a long-lived WebSocket as if its request were stuck.
- The daemon's once-a-second work (host and edge checks, retention, log rotation, rollout gates and the autoscaler) no longer stalls while admin requests arrive more often than once a second.
- `muructl daemon stop` and `muructl daemon upgrade` bound every exchange with the daemon, so a daemon that accepts a connection and never answers cannot hold the command past its `--timeout`; the daemon also closes its API connections once the shutdown grace period ends.


## 0.1.0a4 (2026-10-25)

### Added

- Added `muructl daemon upgrade`, which re-executes the daemon from the
  installed binary without interrupting traffic: the daemon keeps its pid,
  takes its hosts and edge over again, and replaces the edge with one from
  the new version, the old edge finishing its connections first.
- Added `muructl debug status`, `stacks`, `tasks` and `inspect`, which ask a
  release's workers what they are doing through the daemon and the host,
  and `muructl logging level`, which changes logger levels in the workers
  for a period.
- Added built-in log rotation: the daemon rotates the access log, the
  edge's and each release's log and its own daily or at a size, compresses
  the archives and keeps the newest, from the `[logs]` table; `rotate =
  'external'` leaves rotation to logrotate.
- Added charts over time to the dashboards (requests, errors and latency
  over the last hour or day), served as JSON on `/v1/history` and streamed
  with Server-Sent Events, and the daemon's events stream on
  `/v1/events/stream`, which the page uses to show events as they happen.
- Added connection limits: `max_connections` per listener with a fast 503
  when full, `max_connections_per_client`, keep-alive timeouts (longer for
  trusted proxies), `max_requests_per_connection` and the HTTP/2 stream
  limit, in the daemon's `[limits]` table or as `muructl run` flags, with
  the open and refused connections on `/metrics`.
- Added memory limits for workers: `[tool.muru.memory]` or `--memory
  KEY=VALUE` set a soft limit, over which a worker reclaims and is then
  recycled, and a hard limit, over which it is replaced at once, measured
  as USS, PSS or RSS; each worker's memory and requests are served on
  `/metrics`.
- Added per-application users: `[app.NAME]` takes `user`, `group` and
  `umask`, which a daemon running as root applies to the application's
  hosts and workers, and a daemon that is not root reports as not applied.
- Added response compression at the edge: responses the client accepts are
  compressed with br, zstd or gzip, for the configured content types and
  sizes, from the daemon's `[compression]` table or by default under
  `muructl run` (off with `--no-compression`).
- Added secrets: stores of the file, env and exec kinds in the daemon's
  configuration, secret references in a release's env table or with
  `deploy --secret`, delivered as variables or files when the release
  starts and never recorded or shown, and `muructl secret` for file stores.
- Added static routes, which serve a directory from the edge with index
  files, conditional requests, ranges, precompressed variants, cache
  headers and a fallback to an application or a file, and `muructl
  serve-static DIR` for serving a directory in development.
- Added worker recycling and the hard timeout: `max_requests` and
  `max_lifetime` replace a worker with a fresh one on a new socket with no
  request failed, and a request past `--timeout hard=DURATION` has its
  worker taken out of routing, its stacks written to the log and the worker
  replaced, with `worker.recycled` and `worker.timeout_killed` events.

### Changed

- Changed a daemon that runs as root to start the edge, and every
  application that names no `user`, as a service user (`muru`, or the one
  `--user` or the `[daemon]` table names) and never as root; it refuses to
  start when the account does not exist, and `user = 'root'` on an
  application is recorded as an `app.user_is_root` warning each time a
  release starts.

### Fixed

- Fixed `muructl run` and `muructl serve-static` being killed by a Ctrl-C or
  SIGTERM that arrived while the workers were still starting; the run now stops
  in order, the workers running their drain and exit hooks, whenever the signal
  comes.
- Fixed a relative `--python` for `muructl deploy`, or a relative `python`
  in a file for `muructl apply`, being resolved where the daemon starts
  the host rather than where the command ran or the file is; a bare
  command name is still looked up on the PATH.
- Fixed the dashboard's history and events streams delivering only their
  first message after the page loaded, so the charts and the events table
  stood still until a reload.


## 0.1.0a3 (2026-10-25)

### Added

- Event webhooks: `[[events.sink]]` entries in the daemon's configuration file deliver events as signed CloudEvents requests, filtered by type patterns and levels, in order and at least once from a cursor that survives receiver outages and daemon restarts.
- Logs under the daemon: `muructl logs APP[@RELEASE]` shows or follows a release's output and `muructl logs --access` the access log, whose records now name the application, release, host, group, mount and snapshot; `muructl logs reopen [--workers]` (or SIGUSR1 to the daemon) reopens every log file after logrotate has renamed them.
- Mounts: `[mounts.NAME]` tables in `[tool.muru]` or under a declared release serve other entrypoints at path prefixes from the same workers, any mix of WSGI and ASGI, with the mount's path as `SCRIPT_NAME` or `root_path`.
- Prometheus metrics: the daemon serves request counters, timing histograms, in-flight, queue depth and slot gauges and the workers ready at `/metrics` on the address `--metrics` or the `[metrics]` table names, `muructl metrics` prints the same text, and a development run serves it from the dashboard.
- Python logging defaults: a `[tool.muru.logging.python]` table (or a declared release's `logging.python`) sets the root logger's level, the format of loggers without handlers (`standard`, `json` or a format string), warning capture and named loggers' levels before the application is imported, published as `MURU_LOG_LEVEL` and `MURU_LOG_FORMAT`, with `muru.logging.default_config()` giving the same defaults as a `dictConfig` dictionary.
- Running under systemd: the shipped unit starts the daemon as Type=notify and the daemon reports readiness with sd_notify; SIGTERM detaches it as `muructl daemon stop` does, `muructl daemon reload` (or SIGHUP) re-reads the `[proxy]` table, and `muructl daemon stop --timeout` bounds the wait for the daemon to exit.
- The daemon serves a read-only dashboard and JSON gateway on a loopback address given with `--dashboard` or a `[dashboard]` table: the node, every application's releases with their workers and slots, hosts and routes, recent requests, events and each serving release's log tail, with `/metrics` beside them.
- The daemon: `muructl daemon start` (or `muructl up`) runs a daemon with
  its own state store, runtime and log directories, and `muructl deploy APP
  SOURCE` creates a release from a source directory, starts it, moves
  traffic to it when every worker is ready and drains the release that
  served before, so no request is refused during a deploy; the replaced
  release stays warm for 30 minutes (`--retain`) so a rollback within that
  window is instant. `muructl release
  list` and `wait`, `rollback`, `drain`, `events` and `status` manage and
  watch it; a release whose host dies is started again. The edge runs as a
  process of its own on a socket the daemon binds and hands to it, and is
  started again on the same socket if it dies. `daemon stop` detaches,
  leaving the edge and the hosts serving for the next daemon to take over,
  so a daemon restart costs no request; `daemon stop --shutdown` drains
  and stops everything.
- Trusted proxies: a `[proxy]` table in the daemon's configuration file names the peers whose Forwarded, X-Forwarded-For, -Proto, -Host, -Port, -Prefix and X-Real-IP headers are believed; forwarding headers from anyone else are removed, and the resolved client, scheme, host, port and prefix reach the application, with the proxy in `muru.proxy_addr`.
- Virtual hosts and TLS in the daemon: `[host.NAME]` and `[[route]]` tables applied with `muructl apply`, listeners with `tls = true` serving each host's certificate by SNI, a default host and 421 for unknown names, path-prefix routes, HTTPS redirects, `muructl host list` and `muructl route list`, and SERVER_NAME from the matched name.
- Worker groups: `[groups.NAME]` tables in `[tool.muru]` or under a declared release give a release named groups with their own process and thread counts, selected by path prefix at the edge, with the group in `muru.context()` and `MURU_GROUP`.
- `muructl apply -f FILE or DIR` deploys the applications and releases a declarative file declares, with `--dry-run`, `--prune` and `--json`; `muructl config export` writes desired state as such a file and `muructl config diff -f` compares one with it. Release tables take a `source` key, which `muructl run --print-config` now writes.
- `muructl run` now serves ASGI applications: an entrypoint whose callable is
  a coroutine function, or one declared with `--interface asgi`, runs on one
  event loop per worker with the lifespan protocol (startup before the worker
  is ready, shutdown on stop, and the lifespan state copied into every
  request's scope), request bodies as `http.request` messages,
  `http.disconnect` when the client goes away or the response completes, a
  sync thread pool for `asyncio.to_thread` and `sync_to_async`
  (`--sync-threads`, default 8) and `--concurrency` (default 1000) requests
  in flight per worker. WebSockets, trailers and the file extensions follow.
- `muructl run` serves WebSockets to ASGI applications: the edge completes
  the handshake once the application accepts (with its subprotocol and
  headers), relays whole text and binary messages in both directions, carries
  close codes each way, closes a socket with 1009 for a message over 1 MiB,
  pings idle clients and closes a silent socket after five minutes. Closing
  before accepting answers 403, and the `websocket.http.response` extension
  lets the application decline with a full response. HTTP/2 extended CONNECT
  is accepted as well.

### Fixed

- An application that fails after starting its response but before any of it
  has reached the edge now gets the 500 error page, with the traceback in
  development mode, instead of a dropped connection.
- The edge binds its HTTPS listener together with the HTTP one, before it connects to the workers, so a client that finds one port open during start-up finds both.
- `muructl run` now stops in order on SIGTERM as it does on Ctrl-C, and a host
  whose parent has gone away still stops its workers; before, both could
  leave worker processes running.

### Documentation

- Starlette, FastAPI and Django's ASGI handler now run through the test
  suite under `muructl run`, including WebSockets and lifespan state, an
  ASGI conformance suite pins the scope, message, lifespan and WebSocket
  rules, the Autobahn test suite checks the WebSocket wire protocol, and a
  how-to page covers the frameworks.


## 0.1.0a2 (2026-10-24)

### Added

- A first pre-release that serves requests. `muructl run` is development
  mode for one WSGI application: install `muructl` with `uv tool install
  muructl` and `muru` in the application's virtualenv, then `muructl run
  app:application`. The daemon, releases, traffic management and ASGI are
  still to come; the roadmap says when.
- Added HTTPS to `muructl run`: `--https` serves TLS on port 8443 (`--https-port`)
  next to HTTP, `--https-only` redirects HTTP to it, `--tls-cert` and
  `--tls-key` serve your own certificate, and otherwise a development
  certificate for localhost, 127.0.0.1, ::1 and any `--host` names is issued
  by your mkcert authority when one is installed or self-signed when not, kept
  in the user cache directory. HTTP/2 is negotiated over TLS, and the
  application sees `wsgi.url_scheme`, `HTTPS` and `muru.tls`.
- Added `--port` to `muructl run`, with `--port auto` picking free ports and
  printing them, and `--bind` now takes an address alone. A port already in
  use is reported with the process holding it, found through lsof or ss.
- Added `--print-config` to `muructl run`, which writes the declarative
  equivalent of the run (listeners, limits and the release) as the TOML that
  `muructl apply` will read, instead of running.
- Added `muructl run`, which serves one WSGI application behind a preloaded, forked worker pool over the framed worker link, on a fixed pool of long-lived application threads (the phase 0 spike).
- Added the WSGI conformance suite under `tests/conformance/wsgi`, run by `just conformance`, with cases taken from the mod_wsgi integration tests, and brought the bridge up to it: start_response validation and latin-1 header encoding, reason phrases, Content-Length enforcement, `wsgi.file_wrapper`, request headers with underscores dropped, and application exceptions that no longer end the worker.
- Each worker's stdout and stderr are pipes the host relays to the terminal, every line tagged with the worker's index (and the stream for stdout), so output from different workers can be told apart.
- Error responses the edge generates are content negotiated (HTML, an RFC 9457 problem document or plain text) and name their status, reason and request id; in development mode an application error's page includes the traceback. Every response carries X-Request-ID, a time-ordered identifier that is also muru.request_id in the environ.
- Flask and Django fixture applications (`tests/fixtures/apps`, installed from the `fixtures` dependency group) run through `muructl run` in the integration suite: forms and uploads, cookies and sessions, redirects, streaming, file responses, framework error pages and application errors.
- Preload modes for the host: auto runs the import check after preloading and falls back to per-worker imports when the import left behind a connected socket, pipe, thread or child process, naming the module responsible; true fails instead and false imports in every worker. Lifecycle hooks (on_load, pre_fork, post_fork, on_ready, on_drain, on_exit and on_reopen_logs on SIGUSR1) come from the module named by `muructl run --hooks`, and `muru.context()` reports the application, worker and process model.
- Request bodies without a Content-Length are read in full at the edge so the application sees CONTENT_LENGTH, bodies over the body size limit are refused with 413, hop-by-hop headers never reach the application, and a client sending Expect: 100-continue is told to continue only once the application starts reading, so a request it rejects first never carries its body across the link.
- The conformance suite sends malformed and ambiguous HTTP/1.1 requests, from conflicting framing headers to oversized heads, and checks that none reaches the application.
- The edge enforces the timeouts of section 7.6 with their defaults: a request waiting more than 5 s for a worker gets 503 queue_full, one without a response head after 300 s gets 504 deadline and its worker connection is dropped, a client that stops sending its body for 60 s gets 408, a worker that stops mid-response for 60 s is cut off, and request heads are limited to 64 KiB and 100 headers with 30 s to arrive. `muructl run --timeout NAME=DURATION` adjusts them.
- The edge serves HTTP/2 over cleartext by prior knowledge on the same listener as HTTP/1.1, with HTTP_HOST taken from the :authority pseudo-header. HTTP/2 over TLS follows with TLS support. `just bootstrap-conformance` fetches h2spec and the conformance suite runs it.
- `muructl run --reload` watches the project for changed Python files (with --reload-dir, --reload-include and --reload-exclude to adjust what), starts a new release from the same source when they change, switches the edge to it once its workers are ready and stops the previous release, which finishes the requests it is serving. A release whose import fails is reported and the previous one keeps serving. The watcher polls for now; inotify and FSEvents come with the daemon.
- `muructl run --single` serves in the host process with one thread and no fork, so a debugger attached to it sees the application. The hooks run there too, except pre_fork, which has no fork to precede.
- `muructl run` now takes a project directory, or nothing, as well as
  `module:callable`, reading the entrypoint and settings from the project's
  `[tool.muru]` table in pyproject.toml or from muru.toml; flags override the
  table. Added `--factory` (the entrypoint builds the application, per worker
  after post_fork, or in the host with `factory_phase = "host"`) and
  `--interface`, and renamed `--workers` to `--processes`. An ASGI entrypoint
  is refused with a message saying ASGI arrives in phase 2, and a worker that
  keeps failing at start stops the run instead of being forked forever.
- `muructl run` serves a read-only dashboard on loopback (http://127.0.0.1:8081/ by default, `--dashboard` to move or switch it off): workers and their in-flight requests, requests per second and latency percentiles over the last minute, recent requests and the host and worker output, refreshed by the embedded htmx.
- `muructl run` writes a compact access log line per request to the terminal, with the status, bytes, timings for queue, application and total, the worker and the request id. `--access-log` switches it off, limits it to errors and requests slower than `--slow`, or sends JSON lines to a file, and `--access-log-exclude` hides matching paths.

### Changed

- Added Python version classifiers to the muru distribution, so PyPI and the README badge show the supported versions, and moved both distributions from the Planning to the Alpha development status.
- `muructl run` now defaults to one process, reports `wsgi.multiprocess` as
  False for a single-process run, accepts request bodies up to 100 MB
  (`--max-body-size` changes it, and `muru.max_body_size` in the environ
  shows the limit in force) and warns once when the application sends a
  Strict-Transport-Security header, which browsers would apply to every
  server on localhost.
- `muructl run` now says at start-up and on the dashboard that it is
  development mode, refuses to bind an address outside loopback, and offers
  `--allow-public` to serve one anyway with the development behaviours off
  (no tracebacks in error pages, the 10 MB body limit, no dashboard unless
  asked for).

### Fixed

- A request's end of output is now signalled explicitly by the WSGI bridge. It was inferred from the drop of the start_response object, which Flask and Django keep alive in an exception's reference cycle after an error response, so the worker connection stayed busy until a later garbage collection and the next request on it hung.
- Fixed the dashboard's requests per second and error count under load: they
  were derived from the in-memory access log, which keeps the last 1000
  requests, so the rate could not rise past what that ring covered. The access
  log now keeps per-second counters for the last minute, which are exact at
  any rate.

### Documentation

- The documentation is also published as a PDF on Read the Docs. Mermaid diagrams appear there as source listings.


## 0.1.0a1 (2026-10-23)

### Added

- First pre-release, published to claim the muru and muructl names on PyPI and to exercise the release pipeline. Nothing runs yet: `muructl` reports that it is not implemented.
