# Metrics

Muru counts what the edge does with each request and what the daemon
knows about the workers, and serves the figures in the Prometheus text
format at `/metrics`.

## Serving them

Under the daemon, a `[metrics]` table in the daemon's configuration file
names the address, or `--metrics` on `muructl daemon start` does:

```toml
[metrics]
listen = "127.0.0.1:9464"
```

Nothing is served unless one of them says so, and the address is meant to
be an internal one: the exposition is never on the application's
listeners. `muructl status` shows the address, and `muructl metrics`
prints the same text for a look without a scraper. A Prometheus scrape
configuration for it:

```yaml
scrape_configs:
  - job_name: muru
    static_configs:
      - targets: ["127.0.0.1:9464"]
```

The [dashboard](dashboard.md) serves `/metrics` beside its pages too: in
development mode at `http://127.0.0.1:8081/metrics` unless `--dashboard`
says otherwise, and under the daemon on the dashboard's address.

## What is reported

Names start with `muru_`. Where they apply, labels name the application
(`app`), the release (`release`), the worker group (`group`, which is
`default` or a named [worker group](worker-groups.md)) and the mount
(`mount`, `default` or a named [mount](mounts.md)).

| Metric | Kind | Labels | Holds |
| --- | --- | --- | --- |
| `muru_requests_total` | counter | app, release, group, mount, status, reason, client_class | requests completed; `status` is the class (`2xx`), `reason` is present when Muru generated the response, with the values the [error responses](../reference/errors.md) page lists, or the client left before the response began, which is `4xx` with the reason [`client_gone`](logging.md#clients-that-leave-before-the-response), and `client_class` is the request's [class](client-classes.md) |
| `muru_request_duration_seconds` | histogram | app, release, group, phase | time in the `queue` (waiting for a worker slot) and in the `application` (until the response head arrived), both for requests a worker took; the whole time of a request a worker or an [upstream](upstreams.md) took, as [`served`](#the-time-of-the-requests-that-were-served), and of every request, as `total`; in buckets from 1 ms to 300 s |
| `muru_request_phase_seconds` | histogram | app, release, group, phase | [where a request's time went](#where-a-requests-time-goes), phase by phase: `edge`, `queue`, `connect`, `transit`, `pickup`, `gil`, `prepare`, `loop`, `handler`, `return` and `body`, in buckets from 1 µs to 300 s; a phase a group's requests never have, as `loop` for WSGI, has no series |
| `muru_request_gil_wait_seconds` | histogram | app, release, group | how long each request [waited for the GIL](#what-a-request-waited-for) as its worker first handed it to Python: a sign of contention, not the time lost to it; in buckets from 1 µs to 10 s; absent for workers without a GIL |
| `muru_request_gc_pause_seconds` | histogram | app, release, group | the time of the garbage collections that ran in the worker while each request was in flight, in buckets from 1 µs to 10 s |
| `muru_request_loop_held_seconds` | histogram | app, release, group | how long each ASGI request waited for its worker's event loop to run it, in buckets from 1 µs to 10 s; absent for WSGI |
| `muru_request_cpu_seconds` | histogram | app, release, group | the [CPU time](#the-cpu-time-of-requests), user and system, each finished request used on its application thread until the end of its response, in buckets from 1 µs to 300 s; absent for a group none of whose requests ran on a thread |
| `muru_request_wait_seconds` | histogram | app, release, group | how long each request a worker served [waited in all](#all-of-a-requests-waiting): for a worker, for a thread, for the GIL and for the event loop, in buckets from 1 µs to 300 s |
| `muru_request_retries_total` | counter | app, release, group | requests sent to a second worker after the first could not be connected to or closed its connection before reading them, as a worker that is stopping does; such a request is marked `retried` in the [access log](logging.md) |
| `muru_request_read_seconds` | histogram | app, release, group | how long each request took to arrive: from its first byte on the connection to its head being read, with the time receiving an [upload](uploads.md), in buckets from 10 µs to 10 s; see [the client's part](#the-clients-part) |
| `muru_response_send_blocked_seconds` | histogram | app, release, group | how long, over each response sent in more than one piece, the next piece waited for the client to take the one before, in the buckets of `muru_request_read_seconds` |
| `muru_link_connects_total` | counter | app, release, group, outcome | connections the edge opened to the group's workers: `ok`, `refused` when the worker's socket could not be connected to, `timeout` when the worker did not answer within 5 seconds or within what was left of the request's queue timeout, and `error` for a worker that closed the connection or answered anything else |
| `muru_link_connect_seconds` | histogram | app, release, group | how long opening a connection took, from starting it to the worker's answer, for those that were opened; buckets from 10 microseconds |
| `muru_request_bytes_total` | counter | app, release, listener | body bytes received from clients, by the address of the listener they arrived on; a WebSocket's messages are counted when it closes |
| `muru_response_bytes_total` | counter | app, release, listener | body bytes sent to clients, counted the same way |
| `muru_access_log_dropped_total` | counter | none | access log lines dropped because the destination, a file or the output stream, had fallen behind; the requests are still counted in the other families and kept for the dashboard |
| `muru_app_output_dropped_total` | counter | app, release | lines of an application's output dropped because its log did not keep up or could not be written ([what happens then](logging.md#when-the-output-cannot-keep-up)) |
| `muru_requests_in_flight` | gauge | app, release | requests taken and not yet answered; a WebSocket counts until the application accepts it |
| `muru_websocket_connections` | gauge | app, release, group, mount | WebSockets open |
| `muru_websockets_closed_total` | counter | app, release, group, mount, by, close | WebSockets closed: `by` is the side that closed first (`client`, `application`, or `edge` for Muru itself) and `close` how, one of `normal`, `going_away`, `idle_timeout`, `drained` (its worker was stopping), `abnormal` (gone without a close frame), `too_large`, `protocol_error`, `server_error` or `other` |
| `muru_websocket_duration_seconds` | histogram | app, release, group | how long WebSockets stayed open, in buckets from a second to a day |
| `muru_rate_limited_total` | counter | limit, client_class, action | requests a [rate limit](client-classes.md) refused (`rejected`), held (`delayed`) or only counted (`logged`) |
| `muru_upload_spool_bytes` | gauge | app | bytes the edge holds for each application's [uploads](uploads.md) in progress |
| `muru_handoffs_total` | counter | app, release, group, to | requests the worker [handed](handoff.md) from WSGI to ASGI (`to` is `asgi`) or from ASGI to WSGI (`wsgi`); such a request is marked `handoff` in the [access log](logging.md) |
| `muru_auth_requests_total` | counter | result | [authentication sub-requests](auth-subrequests.md) by result: `allowed`, `cached`, `denied` or `unavailable` |
| `muru_queue_behind` | gauge | app, release, group | 1 while the group's workers are [so far behind](timeouts.md#when-the-workers-are-behind) that a request may wait for less than its queue timeout, else 0 |
| `muru_queue_depth` | gauge | app, release, group | requests waiting for a slot |
| `muru_queue_limit` | gauge | app, release, group, limit | [how many may wait](timeouts.md#how-many-requests-may-wait) at once, by `limit`: `edge` for the whole edge, `app` for an application and `group` for a worker group, each with the labels that apply to it; a limit that is not set has no series |
| `muru_queue_refused_total` | counter | app, release, group, limit | requests that were not let wait, or not for their whole queue timeout, by the `limit` that was reached: `wait` for those answered 503 `queue_too_slow`, and `group`, `app` or `edge` for those answered `queue_full` |
| `muru_queue_waiting_seconds_total` | counter | app, release, group, side | the [time requests have waited](#how-busy-the-workers-are) for a slot, added up over the requests as it passes, by the side their mount runs on: `threads` or the event `loop`; the wait for a group [scaled to zero](scaling.md) that has not run since the edge started has no `side` |
| `muru_request_oldest_seconds` | gauge | app, release, group, state | the age of the [oldest request](#how-busy-the-workers-are) in flight, for those `queued` for a slot and those `running`; an open WebSocket is not among them; 0 when there is none |
| `muru_slots_busy` | gauge | app, release, group, side | requests and open WebSockets held on the workers' `threads` or their event `loop`; above `muru_slots_total` while requests [handed across](handoff.md#how-handoffs-are-counted) are over the side's bound |
| `muru_slots_held_open` | gauge | app, release, group, side | of the busy slots of the event `loop`, those held by connections that stay open: accepted WebSockets and event streams; the [autoscaler](scaling.md#scaling-an-asgi-group) in spare mode leaves them out until the slots are nearly all taken |
| `muru_slots_total` | gauge | app, release, group, side | slots across the workers: `threads`, or the event `loop`'s concurrency |
| `muru_capacity_utilization` | gauge | app, release, group | busy slots over slots, or the share of a core each worker with an event loop uses when that is larger, averaged over the last 30 seconds: how saturated the group is, the signal to [autoscale](#saturation-for-an-autoscaler) on |
| `muru_edge_loop_lag_seconds` | histogram | | how much later than due a task on the edge's runtime woke, measured ten times a second, in buckets from 100 microseconds: whether the edge keeps up |
| `muru_edge_cpu_seconds_total` | counter | | the CPU time, user and system, of the process the edge runs in |
| `muru_upstream_health` | gauge | upstream, address | 1 for an [upstream](upstreams.md) address in service, 0 for one its probes found unhealthy or that was ejected after failed requests |
| `muru_workers_ready` | gauge | app, release, group | workers listening for requests |
| `muru_workers_desired` | gauge | app, release, group | workers the [autoscaler](scaling.md) is bringing the group to; under the daemon and `muructl serve` |
| `muru_scaling_decisions_total` | counter | app, release, group, direction | autoscaler decisions, `out` or `in`; under the daemon and `muructl serve` |
| `muru_churn_reaps_total` | counter | app, release, group | workers the autoscaler reaped in the last hour, against its churn budget; under the daemon and `muructl serve` |
| `muru_worker_requests_total` | counter | app, release, group, worker | requests a worker has served, as it last reported |
| `muru_worker_requests_in_flight` | gauge | app, release, group, worker | requests a worker was serving when it last reported |
| `muru_worker_modules_loaded_total` | counter | app, release, group, worker | modules a worker has loaded for the first time since the fork, as it last reported: a worker still loading code long after it started stands out |
| `muru_worker_module_load_seconds_total` | counter | app, release, group, worker | the time those loads took, the outermost loads summed, so a module's own imports are not counted twice; [`preload_modules`](../how-it-works/preload.md#modules-loaded-on-first-use) moves such loads before the fork |
| `muru_worker_load_seconds` | gauge | app, release, group, worker | how long a worker took to import the application itself, with per-worker imports (`preload = false`, or after the fallback from preload), its `on_load` hook not counted; absent for a worker forked from a host that loaded it |
| `muru_release_load_seconds` | gauge | app, release | how long a release's host took to import the application before the fork: its instrumentation modules, the application, its mounts, its `preload_modules` and the `on_load` hook |
| `muru_worker_sync_threads_busy` | gauge | app, release, group, worker, pool | threads running synchronous code for an [ASGI](asgi.md) worker's event loop when it last reported, by the [pool they belong to](asgi.md#one-event-loop-per-worker): `loop`, `anyio` or `asgiref`; absent for a worker without an event loop |
| `muru_worker_sync_threads` | gauge | app, release, group, worker, pool | threads in that pool, so `muru_worker_sync_threads_busy` equal to it means every new call there waits for one |
| `muru_worker_cpu_seconds_total` | counter | app, release, group, worker | CPU time a worker has used, user and system, as it last reported; a worker reports each second |
| `muru_worker_threads_held_seconds_total` | counter | app, release, group, worker | the time requests have [held the worker's application threads](#how-busy-the-workers-are), added up over the threads as it passes, as it last reported; 0 for a worker with no application threads |
| `muru_worker_request_cpu_seconds_total` | counter | app, release, group, worker | the part of that time [used by requests](#the-cpu-time-of-requests) on the worker's application threads, as it last reported; 0 for a worker with no application threads |
| `muru_worker_memory_bytes` | gauge | app, release, group, worker, measure | a worker's memory as `rss`, `pss` or `uss`, measured every `check_interval` of its [memory policy](memory.md) |
| `muru_gil_wait_seconds` | histogram | app, release, group, worker | how long a worker's threads waited for the GIL when they had work to run, in buckets from 0.1 ms to 5 s, cumulative since the worker started and reported with its memory; absent until the worker has waited at all, so a free-threaded worker never reports it |
| `muru_loop_lag_seconds` | histogram | app, release, group, worker | how much later than due an ASGI worker's event loop heartbeat ran, which beats twice a second, in the same buckets; absent for a worker without a loop |
| `muru_worker_loop_waiting` | gauge | app, release, group, worker | requests an ASGI worker has scheduled on its event loop whose tasks had not started, as of its last report, which it makes each second; absent for a worker without a loop |
| `muru_worker_loop_waiting_max` | gauge | app, release, group, worker | the most requests the worker had waiting for its event loop over its last five reports, which is the last five seconds |
| `muru_handoff_queue_wait_seconds` | histogram | app, release, group, worker | how long requests an ASGI application [handed to WSGI](handoff.md#from-asgi-to-wsgi) waited for a thread, in the same buckets; absent until the worker has handed one over |
| `muru_gc_collections_total` | counter | app, release, group, worker, generation | garbage collections a worker has run since it started, by generation: `0`, `1` or `2`, or `full` on a free-threaded interpreter, whose collector takes the whole heap each time |
| `muru_gc_seconds_total` | counter | app, release, group, worker, generation | time the worker spent collecting, during which it served nothing |
| `muru_gc_collected_objects_total` | counter | app, release, group, worker, generation | objects the collections freed |
| `muru_gc_pause_seconds` | histogram | app, release, group, worker, generation, requests | how long each collection paused the worker, in buckets from 0.1 ms to 5 s; `requests` is `in_flight` for pauses that landed on requests being served and `none` for pauses that cost no request anything |
| `muru_worker_swaps_waiting` | gauge | app, release, group | replacements of the group's workers waiting their turn under its [`max_surge` and `max_unavailable`](recycling.md#how-many-at-once-and-in-which-order) |
| `muru_worker_recycles_total` | counter | app, release, group, reason | workers their host replaced since the release started: `max_requests`, `max_lifetime`, `memory` ([recycling](recycling.md) and the [memory policy](memory.md)), `container_memory` (the [memory guard](containers.md#the-memory-guard), when the container is short of memory), `hard_timeout`, `loop_stalled` or `gil_stalled` ([timeouts](timeouts.md)) |
| `muru_worker_exits_total` | counter | app, release, group, reason | workers that exited since the release started: `scaled_in` by the autoscaler, `crashed` (exited on their own and were restarted), `oom_killed` (killed by the kernel for memory, under [`muructl serve`](containers.md#container-limits)) or `start_failed` (a replacement or a worker of an optional group that never became ready, or a worker that did not report ready within the start timeout) |
| `muru_server_exits_total` | counter | app, release, outcome | instances of a managed HTTP server release that exited since the daemon started or took the release over: `clean` (a status the release's `restart.success_exit_codes` names) or `failed` (any other status, or killed by a signal); under the daemon |
| `muru_server_memory_bytes` | gauge | app, release, instance, measure | what the process group of a managed HTTP server's instance holds, measured every five seconds: `pss` on Linux, `rss` elsewhere; under the daemon |
| `muru_server_memory_stops_total` | counter | app, release, reason | instances of a managed HTTP server release stopped for their memory since the daemon started or took the release over: `hard_limit`, `soft_limit` or `container_memory` (the memory guard's choice); under the daemon |
| `muru_service_instances` | gauge | service, state | instances of a [service](services.md) in each state: `stopped`, `starting`, `running`, `backoff`, `stopping`, `exited` or `failed` |
| `muru_service_up` | gauge | service | 1 when every instance of the service is `running`, else 0 |
| `muru_service_restarts_total` | counter | service | starts of the service's instances that followed an exit the program made, since the daemon started or took the service over, or since the `muructl run` or `muructl serve` started |
| `muru_service_exits_total` | counter | service, outcome | exits the service's instances made themselves: `clean` (a status its `restart.success_exit_codes` names) or `failed` |
| `muru_service_memory_bytes` | gauge | service, instance, measure | what the process group of a service's instance holds, measured every five seconds: `pss` on Linux, `rss` elsewhere |
| `muru_service_memory_stops_total` | counter | service, reason | instances of a service stopped for their memory since the daemon, the `muructl run` or the `muructl serve` started: `hard_limit`, `soft_limit` or `container_memory` (the memory guard's choice) |
| `muru_service_start_time_seconds` | gauge | service, instance | when the process of the instance was started, in seconds since the epoch |
| `muru_connections_open` | gauge | listener | connections open on a listener, those that became WebSockets included, and not those that are closing to make room for others |
| `muru_connections_refused_total` | counter | listener, reason | connections a listener refused: `client_limit`, `overloaded` (answered 503) or `paused` (closed), both only when [every connection is in use](connections.md#when-connections-run-short) |
| `muru_connections_closed_idle_total` | counter | listener | connections a listener closed because they had no request in progress for their [keep-alive timeout](connections.md), or for the [shorter time](connections.md#when-connections-run-short) there is above 80% of `max_connections` |
| `muru_connections_evicted_total` | counter | listener | idle connections a listener closed to [make room for new ones](connections.md#when-connections-run-short), with `max_connections` open |
| `muru_responses_stalled_total` | counter | listener | responses a listener cut off because the client [took nothing of them](timeouts.md#clients-that-stop-reading) for the `response_idle` timeout |
| `muru_accept_failures_total` | counter | listener, reason | connections a listener could not accept: `resources` (the process or the system was out of open files, socket buffers or memory) or `connection` (the client had gone before it was accepted), see the [connections guide](connections.md#open-files) |
| `muru_tls_handshakes_total` | counter | listener, result | [TLS](https.md) handshakes a listener began: `completed`, `failed` (the client refused the certificate, or offered nothing the listener speaks) or `timed_out` (the client never finished within the header read timeout) |
| `muru_tunnel_requests_total` | counter | app, listener, status | requests that arrived through a tunnel, by application, the tunnel's listener (`tunnel` for a [run's tunnel](tunnel.md), and `cloudflared` for a [named tunnel](named-tunnel.md) with no name of its own) and status class; a run's count includes the gate's own answers |
| `muru_tunnel_gate_total` | counter | outcome | what the gate of a run's [tunnel](tunnel.md) answered itself: `refused` (no gate cookie), `entered` (an entry link used) or `entry_refused` (an entry link unknown, used or expired); under `muructl run --tunnel` |
| `muru_snapshot_version` | gauge | | the routing snapshot in force at the edge, 0 in development mode |
| `muru_filesystem_size_bytes` | gauge | device, dirs | the size of each [file system that the directories Muru writes to are on](disk-space.md#room-on-the-file-systems); `device` is the file system's device and `dirs` what of Muru's is on it, joined by commas, so each file system is one series |
| `muru_filesystem_avail_bytes` | gauge | device, dirs | the room left on it for the user Muru runs as |
| `muru_filesystem_inodes` | gauge | device, dirs | how many inodes it has; absent for a file system that counts none |
| `muru_filesystem_inodes_avail` | gauge | device, dirs | the inodes left on it for the user Muru runs as |
| `muru_cgroup_memory_max_bytes` | gauge | | the memory limit of the cgroup the daemon or `muructl serve` runs in; absent without a cgroup v2 or a limit; under the daemon and `muructl serve` |
| `muru_cgroup_memory_used_bytes` | gauge | | the memory that cgroup uses, less inactive file pages; absent without a cgroup v2; under the daemon and `muructl serve` |
| `muru_cgroup_memory_headroom_bytes` | gauge | | the memory the [memory guard](memory.md) keeps free in it; absent without a limit; under the daemon and `muructl serve` |
| `muru_cgroup_cpu_quota` | gauge | | the cgroup's CPU quota in CPUs; absent without one; under the daemon and `muructl serve` |
| `muru_cgroup_cpu_usage_seconds_total` | counter | | the CPU time that cgroup has used, from its `cpu.stat`; absent without a cgroup v2; under the daemon and `muructl serve` |
| `muru_cgroup_cpu_periods_total` | counter | | the enforcement periods of the CPU quota that have passed; absent without a quota; under the daemon and `muructl serve` |
| `muru_cgroup_cpu_throttled_periods_total` | counter | | the periods in which the cgroup used its whole quota and was stopped until the next; absent without a quota; under the daemon and `muructl serve` |
| `muru_cgroup_cpu_throttled_seconds_total` | counter | | how long the quota has stopped the cgroup for; absent without a quota; under the daemon and `muructl serve` |
| `muru_budget_memory_bytes` | gauge | | the memory that a scale-out is admitted against: the memory limit of the [node's budget](scaling.md) under the daemon, and under `muructl serve` the container's memory limit less the headroom kept under it; absent without a limit; under the daemon and `muructl serve` |

A request answered before any release serves, or refused by the routing
tables, carries no application or release labels. One the edge refuses
after routing it to an application, for a rate limit, a method
restriction or maintenance, carries that application's labels. One
answered from a static directory carries none, including one a [client
class's route](overlays.md#what-an-overlay-changes) sends to a snapshot.

A request whose client left before the response is not an error, and an
error rate made from the `5xx` class does not count it. In an overload
that is what most requests may come to, with few or no 5xx beside them,
so watch it as well:

```
sum(rate(muru_requests_total{reason="client_gone"}[5m])) / sum(rate(muru_requests_total[5m]))
```

A family is reported under the daemon, `muructl serve` and `muructl run`
alike unless its row ends by saying otherwise: "under the daemon" for
one that only the daemon reports, and "under the daemon and `muructl
serve`" for one that a development run does not report. The file system
families are for the directories that `muructl status` lists in each
case, and the cgroup families are reported in a cgroup v2.

Under the daemon the edge is a process of its own, and
`muru_edge_cpu_seconds_total` is that process's CPU time. In a
development run and under `muructl serve` the edge runs inside muructl,
so the counter is the whole muructl process's.

Some figures are read from these families rather than exported on their
own: the time requests wait for a worker is the `queue` phase of
`muru_request_duration_seconds`, a worker's CPU as a share of a core is
`rate(muru_worker_cpu_seconds_total[5m])`, and requests refused for the
size of their body are `muru_requests_total` with the `body_too_large`
reason. The worker families carry each worker by its group and its
index within the group, so a worker
replaced under [recycling](recycling.md) starts its counters and
histograms again, as `rate()` and `increase()` expect of a restarted
target.

## The time of the requests that were served

`muru_request_duration_seconds` has the whole time of a request twice:

- `served` is observed for each request a worker or an upstream took,
  whatever came of it. A request whose client left while it was running
  is in it.
- `total` is observed for every request. That includes those Muru
  answered itself, such as static files, redirects and the `503` of a
  request refused a place in the queue, and a request whose client left
  while it waited for a worker.

Read `served` for how long the application's users wait. In an overload
most requests may be refused within a millisecond, which pulls the
percentiles of `total` down while the requests that are served take
longer. The 95th percentile of an application:

```
histogram_quantile(0.95, sum by (le) (rate(muru_request_duration_seconds_bucket{app="shop",phase="served"}[5m])))
```

Read it beside the share of requests refused a wait for a worker, which
it leaves out:

```
sum(rate(muru_requests_total{app="shop",reason=~"queue_.*"}[5m]))
  / sum(rate(muru_requests_total{app="shop"}[5m]))
```

The dashboard, `muructl status --processes`, the `latency` of a
[condition](conditions.md) and the gates of a [rollout](rollouts.md) read
`served`.

## Where a request's time goes

`muru_request_duration_seconds` says how long requests took.
`muru_request_phase_seconds` says where the time went: how much was
Muru's own, how much was spent waiting, and how much was the
application. Every request a worker serves is timed through these
phases, by the edge and by the worker, which sends its figures to the
edge with each response head.

```mermaid
sequenceDiagram
  participant C as Client
  participant E as Edge
  participant W as Worker link runtime
  participant T as Worker thread
  participant L as Event loop (ASGI)
  participant A as Application
  C->>E: request head
  Note over E: edge: route, choose release, group and worker
  Note over E: queue: wait for a worker slot
  rect rgba(127, 127, 127, 0.15)
    Note over E,A: application phase of muru_request_duration_seconds
    E->>W: request head over the Unix socket
    Note over E,W: transit
    W->>T: hand the request to a thread
    Note over W,T: pickup: wait for a thread to start it
    Note over T: gil: wait for the GIL
    Note over T: prepare: build the environ or scope
    alt WSGI
      T->>A: call the application
    else ASGI
      T->>L: schedule the request's task
      Note over L: loop: wait for the event loop to run the task
      L->>A: call the application
    end
    Note over A: handler: until the response head
    A->>W: response head
    W->>E: response head over the Unix socket
    Note over W,E: return
  end
  E->>C: response head
  A->>E: body frames, then the end
  Note over E,A: body: until the edge has read the last of the body
  E->>C: rest of the body
```

| Phase | From | To | Whose time |
| --- | --- | --- | --- |
| `edge` | the request arriving at the edge | the request starting to wait for a worker slot | Muru |
| `queue` | starting to wait for a slot | a worker's connection being held for the request | waiting |
| `connect` | the edge starting to open a connection to the worker | the worker having answered on it; only for a request that found no connection idle | Muru |
| `transit` | the edge writing the request head to the worker | the worker having decoded it | Muru |
| `pickup` | the worker having the request head | a thread of the worker starting the request | waiting |
| `gil` | that thread starting | the thread holding the GIL | waiting |
| `prepare` | holding the GIL | the application being called (WSGI) or its task being scheduled on the event loop (ASGI) | Muru |
| `loop` | the task being scheduled | the task running on the event loop; ASGI, and a request a WSGI view [handed to ASGI](handoff.md), from the handoff | waiting |
| `handler` | the application being called | the application producing the response head | the application |
| `return` | the response head being produced | the edge having decoded it | Muru |
| `body` | the edge having the response head | the edge having read the last of the response body from the worker | the application, and the client |

`queue` is a phase of both families, with the same count and sum in
each: of `muru_request_duration_seconds` in its buckets from 1 ms, and
of `muru_request_phase_seconds` in buckets from 1 µs, which show the
waits under a millisecond. The others are phases of
`muru_request_phase_seconds` alone.

The edge keeps connections to each worker and gives a request one
that is idle. A request that finds none opens one, after it has its
slot, and that time is its `connect` phase. `queue` includes it: a
request's `queue` time is its wait for a slot and then, when it had to
open a connection, its `connect` time. Most requests have no `connect`
phase at all, so its count against the `handler` count says how many
requests opened a connection.

How the two families fit together:

- `transit`, `pickup`, `gil`, `prepare`, `loop`, `handler` and `return`
  add up to the `application` phase of `muru_request_duration_seconds`.
  That phase runs from the edge sending the request to the response
  head coming back, so it holds the two crossings of the link and the
  waits inside the worker as well as the application's own time.

- `edge`, `queue`, `application` and `body` cover a request from its
  arrival to its end, which is what `served` and `total` measure.

- The edge and the worker each time their own phases, on readings of
  the clock that are not the ones `application` and `served` are taken
  from. The phases' sums are therefore a little over the times they
  make up: `transit` to `return`
  come to between 0.3% and 2.3% more than `application`, and all the
  phases to at most 2% more than `served`, most for requests of a
  fraction of a millisecond and least for long ones. `connect` is
  inside `queue`, so a sum over every phase counts it twice.

- `handler` ends at the response head. For WSGI that is when the head
  goes out: at the first piece of the body the application writes or
  yields, or when its iterable ends without one. For ASGI it is the
  `http.response.start` message. What the application does to produce
  the body after that is in `body`.

- `served`, and so `body`, ends when the edge has read the last of the
  response from the worker, which for a client slower than the worker
  is before the client has the last byte.

A phase is observed only for the requests that went through it. A
response Muru makes itself, such as a static file or a 404 from the
routing tables, has none. A request that fails before any response
head, as one whose application raises an exception, has `edge` only. A
WebSocket's handshake is timed until the application accepts it, and
has no `body`. A request [handed](handoff.md) between WSGI and ASGI is
one request: `pickup`, `gil` and `prepare` are those of the interface
it started on, and `handler` runs until the response head, whichever
side produced it. A request handed to ASGI waits for the event loop
from the handoff, which is its `loop` phase, and `handler` is the view
before that wait and the ASGI application after it.

The edge and the worker time `transit` and `return` between them, each
reading the machine's monotonic clock. Where the two cannot be
compared, as for a worker in a time namespace of its own, those two
phases are not observed and the others are.

### What a request waited for

The phases end at the response head, and a request goes on waiting
after its application has started. Three more histograms hold what the
worker measured each request waiting for up to its end, which it tells
the edge with the end of the response:

| Metric | Holds |
| --- | --- |
| `muru_request_gil_wait_seconds` | the request's wait for the GIL as the worker hands it to Python, which is also its `gil` phase |
| `muru_request_gc_pause_seconds` | the time of the garbage collections that ran in the worker while the request was in flight, each of which stops every thread of the worker |
| `muru_request_loop_held_seconds` | the time an ASGI request waited for the event loop to run its task: as it started, which is also its `loop` phase, and each time the worker woke it, with more of the request body or with room to send more of the response |

These are not further phases. The waits after the application started
are inside `handler` or `body`, and are not taken out of them.

A worker measures a GIL wait where it hands the interpreter back to
application code. A thread that loses the GIL to another in the middle
of the application's own Python waits too, and that wait is the
interpreter's own doing, which the worker does not see. The
same goes for a thread that comes back from a wait inside the
application, such as a sleep, a query or a socket read, and needs the
GIL again. Beside a thread that is computing it waits about one [switch
interval](../how-it-works/process-models.md#the-gil-switch-interval)
each time, and no GIL wait metric counts that. So
`muru_request_gil_wait_seconds` and the `gil` phase are a sign of
contention for the GIL, not the amount of time lost to it. When they
rise, the cost is inside `handler`, which grows as the threads of a
worker take turns, and two figures of the worker back it up:
`muru_gil_wait_seconds` rising across its threads, and
`muru_worker_cpu_seconds_total` at one core for the worker while its
requests take longer than the CPU they use. A WSGI request is handed
the interpreter once, as its thread starts it, so its
`muru_request_gil_wait_seconds` is its `gil` phase and no more, however
long its threads contend for the GIL while the application runs. In
the same way an ASGI request the worker never wakes after its start has
a `muru_request_loop_held_seconds` equal to its `loop` phase. A request
whose response was cut short, or that Muru answered itself, has no
totals.

A request that did not wait is observed as zero, so the count of each
histogram is the count of the requests it applies to. The share of them
that waited a microsecond or less:

```
sum(rate(muru_request_gil_wait_seconds_bucket{le="0.000001"}[5m]))
  / sum(rate(muru_request_gil_wait_seconds_count[5m]))
```

`muru_gil_wait_seconds`, `muru_gc_pause_seconds` and
`muru_loop_lag_seconds` say the same of a whole worker, since it
started. These say which requests paid, and how much each.

### All of a request's waiting

`muru_request_wait_seconds` is one figure for each request a worker
served: everything it waited that Muru measures, added up. Its mean
against the mean of `served` is the share of the requests' time spent
waiting, and its percentiles say how the waiting is spread over them.

| Part | Is |
| --- | --- |
| for a worker | the request's `queue` phase, its `connect` time included |
| for a thread | its `pickup` phase |
| for the GIL | its `muru_request_gil_wait_seconds`, which takes in its `gil` phase; the `gil` phase where the worker sent no totals |
| for the event loop | its `muru_request_loop_held_seconds`, which takes in its `loop` phase; the `loop` phase where the worker sent no totals |

Garbage collections are not in it: `muru_request_gc_pause_seconds` is
the collector's time while the request was in flight, some of which is
the request's own work.

The `delay=` of the access log's compact line, which the toolbar shows
as Delay, is a part of this figure: the `pickup`, `gil` and `loop`
phases alone, which is how long the request waited inside its worker
before the application was called. A request's wait is its queue time,
its delay, and for an ASGI request what its task waited at each later
wake.

### The CPU time of requests

A handler that took two seconds may have computed for all of them or
waited for a database. `muru_request_cpu_seconds` holds the CPU time,
user and system, that each request used on its application thread, from
the thread taking it until the end of its response. The mean over the
last five minutes for each release, which can be compared as a new
release takes traffic:

```
sum by (app, release) (rate(muru_request_cpu_seconds_sum[5m]))
  / sum by (app, release) (rate(muru_request_cpu_seconds_count[5m]))
```

`muru_worker_request_cpu_seconds_total` is the same time for each
worker. It grows while a request runs, so one that never finishes is in
it, and it takes in what a response's `close()` uses after the response
has been sent. Taken from `muru_worker_cpu_seconds_total` it leaves what
the worker used outside its requests: its link to the edge, its event
loop and the application's own threads.

A request that ran on an event loop has no CPU time, since the requests
of a loop share one thread. A request [handed](handoff.md) to a thread or
from one has the time it used on threads. The CPU time of threads and
processes the application starts is in neither metric.

Measuring it takes the thread two or three microseconds for each
request, which shows only in an application that answers tens of
thousands of requests a second. A daemon does not measure it with
`request_cpu = false` in its configuration file, which a `muructl daemon
reload` puts in force:

```toml
[metrics]
request_cpu = false
```

`--no-request-cpu` does the same for `muructl run` and `muructl serve`,
as `request_cpu = false` does in their tables of the project's file. A
request then has no `cpu_ms` in the access log, in its record or while it
is in flight, and neither metric counts it.

### The client's part

Two stretches of a request are its client's, and are measured at the
edge.

`muru_request_read_seconds` is how long the request took to arrive:
from its first byte on the connection to its head having been read.
A request sent in one piece takes some tens of microseconds; one from
a slow or distant client, or a head sent in several pieces, takes
longer. On a route that [receives uploads](uploads.md), the time
receiving the body is added. This time is before the request's total
time starts, and is in no phase, except an upload's, which is in
`edge` as well. It is measured over HTTP/1.x, for a request the client
sent after it had the response to the one before. A request over
HTTP/2, and one pipelined behind another, has no figure.

`muru_response_send_blocked_seconds` is how long the client kept the
edge from sending the response. The edge sends a response body on in
pieces of at most 64 KiB and has the next piece ready as the one
before goes out. The time each next piece waited is added up over the
response. It is part of `body`, and what it leaves of `body` is the
worker producing the response. A response that went out in one piece
has no figure, and the wait to send a response's last piece is not
counted, so the figure is a little under the whole time a client held
a response. It is measured for responses from workers.

```
histogram_quantile(0.95, sum by (le, app) (rate(muru_response_send_blocked_seconds_bucket[5m])))
```

A worker thread stays with a WSGI response until its last piece is
handed to the edge, and the edge reads from the worker only as fast as
the client takes the response once what it holds is full. A high
figure here with `body` close to it means slots held by slow clients,
not by the application. A client that takes nothing at all is
[cut off](timeouts.md#clients-that-stop-reading) after the `response_idle`
timeout, which `muru_responses_stalled_total` counts.

### Reading the phases

The mean of a phase over the last five minutes:

```
sum by (phase) (rate(muru_request_phase_seconds_sum[5m]))
  / sum by (phase) (rate(muru_request_phase_seconds_count[5m]))
```

What Muru itself adds to a request is `edge` + `transit` + `prepare` +
`return`, tens of microseconds in all when the machine has CPU to
spare. A high value in one phase usually means:

| Phase | A high value means | What to change |
| --- | --- | --- |
| `edge` | the edge is short of CPU, or the request waited on something the edge does before it queues, such as an [authentication sub-request](auth-subrequests.md) or a [rate limit](client-classes.md) that delays | give the machine more CPU, or look at what the route asks of the edge |
| `queue` | every slot of the group was busy | more processes or threads, or the [autoscaler](scaling.md) |
| `connect` | the worker was slow to take a new connection, which is its link runtime being out of CPU | fewer processes than cores are being asked for, or a larger CPU quota |
| `transit`, `return` | the worker's link runtime, or the edge, was slow to read what the other wrote, which is the machine being out of CPU | fewer processes than cores are being asked for, or a larger CPU quota |
| `pickup` | the worker had the request but no thread started it at once: the thread was still waking, or the machine was out of CPU | the same |
| `gil` | other threads of the worker held the GIL when the request started | fewer [threads](run-settings.md) in each process and more processes |
| `prepare` | rarely high; a very large set of request headers | nothing |
| `loop` | the worker's event loop was busy running other requests' Python | see below |
| `handler` | the application | the application |
| `body` | a large or slowly produced body, or a client slower than the worker, which `muru_response_send_blocked_seconds` [tells apart](#the-clients-part) | the application, or nothing |

`loop` is never zero. An event loop with nothing to do sleeps, and a
request that arrives then waits for it to wake before its task runs:
some tens of microseconds when requests follow one another closely, and
a few hundred when the loop has slept between them, so the `loop` phase
of a lightly loaded group is longer than that of the same group kept
busy. A `loop` of under a millisecond is that waking and not requests
held up behind one another.

`loop` high while `queue` is near zero is the mark of ASGI workers
whose event loops are busy with Python. The edge gives an ASGI worker
as many requests at once as its event loop's concurrency allows, far
more than it has threads, so the requests it cannot run yet wait on
the worker's event loop and not at the edge. Lowering the group's
[`concurrency`](asgi.md#one-event-loop-per-worker) moves that wait
to the edge, where it is the `queue` phase, shared across the workers
and what the [autoscaler](scaling.md) reads; more processes shorten it.

Connections are opened when a worker starts, and after that when more
requests are in a worker at once than it has connections for. The edge
keeps a connection for the next request, and closes one that has been
idle for a minute, keeping four idle to each worker, so the connections
and open files of a burst are given back when it has passed. The rate
at which connections are opened is `rate(muru_link_connects_total[5m])`,
which is near zero under a steady load, and rises after a deployment,
when workers are replaced, and when a burst arrives after a quiet time. An
`outcome` of `timeout` is a worker that took the connection and did
not answer for 5 seconds, or for what was left of the queue timeout of
the request that opened it, which is a worker that is stopped or has
no CPU. That request is answered 503 with the reason `no_workers`.

`edge`, `queue`, `return` and `body` are timed by the edge, so all
four grow when the edge itself falls behind. `muru_edge_loop_lag_seconds`
says whether it has: a task on the edge's runtime wakes every 100 ms
and records how late it woke. While the edge keeps up that is a
millisecond or two, which is as finely as its timers are kept. On
macOS the system delays the timers of a process that is mostly idle to
save power, so an idle edge there reads about a millisecond on average
and up to 5 ms at the 95th percentile, and less once it is busy: read
the figure against what the same edge shows when idle. The edge's share of the machine's CPU is
`rate(muru_edge_cpu_seconds_total[5m])`, in cores. An edge that is
late with little CPU to its name is not being given the CPU, by the
machine or by a CPU quota.

Every phase high at once, `queue`, `gil`, `loop` and `handler`
together, is the mark of a CPU quota. A cgroup that has used its quota
for a period is stopped until the next, workers and edge alike, and
whatever a request was doing then takes that much longer. The share of
the periods in which that happened:

```
rate(muru_cgroup_cpu_throttled_periods_total[5m])
  / rate(muru_cgroup_cpu_periods_total[5m])
```

Above a few percent, raise the
[container's CPU limit](containers.md#a-cpu-quota-that-stops-the-container).
More workers under the same quota use it up sooner. For a container that is
below its limit they can [shorten response
times](containers.md#more-workers-than-cpus).

## How busy the workers are

`muru_slots_busy` and `muru_queue_depth` are readings of one moment, and
what happens between two scrapes is not in them. Two counters add up the
time itself, as it passes, so nothing is missed and a request that has not
finished is in them:

- The rate of `muru_worker_threads_held_seconds_total` is the average number
  of application threads that requests held. Divided by the threads there
  are, it is the share of them in use over the time asked for:

  ```
  sum by (app, release, group) (rate(muru_worker_threads_held_seconds_total[5m]))
    / sum by (app, release, group) (muru_slots_total{side="threads"})
  ```

- The rate of `muru_queue_waiting_seconds_total` is the average number of
  requests that waited for a slot:

  ```
  sum by (app, release, group) (rate(muru_queue_waiting_seconds_total[5m]))
  ```

The [CPU time of the requests](#the-cpu-time-of-requests) over the time they
held threads says what the threads were doing. Near 1, they computed, and
more processes help. Near 0, they waited, for a database or another
service, and more threads help:

```
sum by (app, release, group) (rate(muru_worker_request_cpu_seconds_total[5m]))
  / sum by (app, release, group) (rate(muru_worker_threads_held_seconds_total[5m]))
```

The requests of an event loop share one thread, so the time they are open
does not say how busy it is and is in neither figure. For a group with an
event loop, read [`muru_capacity_utilization`](#saturation-for-an-autoscaler)
and the `loop` phase.

`muru_request_oldest_seconds` shows a request that is stuck, which no
histogram does until it finishes. A Prometheus alerting rule for one that has
run for more than five minutes:

```yaml
groups:
  - name: muru
    rules:
      - alert: MuruRequestRunningTooLong
        expr: max by (app, release, group) (muru_request_oldest_seconds{state="running"}) > 300
        labels:
          severity: warning
        annotations:
          summary: "A request of {{ $labels.app }} has run for {{ $value | humanizeDuration }}"
```

[`muructl requests --list`](debugging.md) then says which request it is. The
age counts from the request's arrival, its wait for a slot included. An
event stream is a request that runs for as long as its client stays, so
give a group that serves them a rule of its own, or leave it out.

## Saturation for an autoscaler

CPU is a poor signal to scale a Python web application on: one whose
threads all wait on its database uses little CPU while requests queue.
How full the workers are, and how long requests wait, say more:

- `muru_capacity_utilization` is the share of a group in use, averaged
  over the last 30 seconds. A sustained value near 1 means requests are
  starting to wait.

  - For workers with threads, it is the share of their slots that are
    busy.
  - For workers with an event loop, it is the share of their slots taken,
    open WebSockets and event streams among them, or the share of a core
    each worker uses, whichever is larger. A loop that computes without
    pause is full with few of its slots taken.
  - For workers with both, it is the larger of the two.

  It is what Muru's own [target mode](scaling.md#scaling-an-asgi-group)
  scales on.

- The `queue` phase of `muru_request_phase_seconds` is how long requests
  waited at the edge for a slot, and its `loop` phase how long they waited
  for their worker's event loop. An ASGI application's requests wait in the
  second. The 95th percentile of each is
  `histogram_quantile(0.95, sum by (le, phase) (rate(muru_request_phase_seconds_bucket{phase=~"queue|loop"}[2m])))`.

A Kubernetes HorizontalPodAutoscaler reads the first as a pods metric
through the Prometheus adapter, with a target average such as `0.7`; a
KEDA ScaledObject's Prometheus trigger can scale on either.

```
# HELP muru_requests_total Requests completed, by status class and the reason when the edge generated the response.
# TYPE muru_requests_total counter
muru_requests_total{app="shop",release="r1",group="default",mount="default",status="2xx",client_class="default"} 1284
muru_requests_total{app="shop",release="r1",group="default",mount="default",status="5xx",reason="app_error",client_class="default"} 3
# HELP muru_request_duration_seconds Time a request spent waiting for a worker (queue), in the application, in all for a request a worker or an upstream took (served), and in all for every request (total).
# TYPE muru_request_duration_seconds histogram
muru_request_duration_seconds_bucket{app="shop",release="r1",phase="served",le="0.005"} 1180
```

A WebSocket is a request until the application accepts it: it is
counted in `muru_requests_total` with a `1xx` status, and the handshake's
time goes into `muru_request_duration_seconds`. From then on it is an
open WebSocket, counted in its own gauge, and its lifetime goes into
`muru_websocket_duration_seconds` when it closes, so long-lived sockets
never stretch the request percentiles or the [rollout](rollouts.md)
gates.

The buckets of `muru_request_duration_seconds` run from 1 ms to 300 s,
and those of `muru_request_phase_seconds` from 1 µs to 300 s. Above 10
seconds both have 30, 60, 120 and 300, so a percentile of an application
whose requests take a minute falls between 30 and 60 seconds, and a
request of more than five minutes is counted only in `+Inf`. Counters
start from zero when an edge process starts, so a daemon restart keeps
them and an edge replacement resets them, which `rate()` takes in its
stride. A release that has drained and stopped keeps its counters for as
long as the edge runs.
