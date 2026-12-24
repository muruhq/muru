# Events and webhooks

The daemon records every change of state as an event. `muructl events`
shows or follows them, and webhook sinks receive them as signed
CloudEvents requests.

## The event stream

Every change the daemon makes or notices is an event: a release created,
ready, draining or stopped, traffic switched, a host restarted, a worker
started, recycled or killed, the edge replaced, logs reopened, rotated,
truncated or pruned, a
certificate that could not be read. Each has
a node-wide sequence number, a time, a type such as `release.ready`, a
subject such as `shop@r1`, a level (`info`, `notice`, `warning` or
`error`) and a sentence.

```
$ muructl events
    41 12:20:01 info     release.created      shop@r3                  created from /srv/shop
    42 12:20:03 info     release.ready        shop@r3                  ready: 2 workers listening
    43 12:20:03 info     traffic.switched     shop                     traffic moved to shop@r3
$ muructl events --follow --after 43
```

`muructl events` shows the newest 200 events, as the tail of a log does,
and `-n COUNT` (`--lines`) shows another number of them. `--after N` lists
forward from after a sequence number instead, the first 200 after it, and
`--after 0` starts at the oldest kept. `--follow` prints the newest and
then each event as it happens; with `--after N` it prints every event
after that sequence number first, so a watcher that reconnects misses
nothing.

### Showing some of the events

```
$ muructl events --type 'worker.*' --app shop --since 1h --level warning
  1204 09:12:44 warning  worker.exited        shop@r3                  worker 1 (pid 5120) exited with status 1, restarting
```

| Option | Shows |
| --- | --- |
| `--type PATTERN` | events whose type matches: `*` stands for any run of characters and `?` for one; given more than once, the types that match any of the patterns |
| `--app APP[@RELEASE]` | events about the application or one of its releases, or about that release alone |
| `--level LEVEL` | events of that level or a more serious one, from `info` through `notice` and `warning` to `error` |
| `--since DURATION` | events no older than that, such as `30m` or `2d` |

An event is shown when it passes every option given. `-n` counts the
events that are shown, so `-n 5 --type 'worker.*'` is the last five
worker events, and `--follow` and `--after` work with them all. When
`--since` reaches back past the oldest event kept, a warning says which
events are gone.

A release's host raises the events about its workers, and it goes on
serving and replacing workers while the daemon is stopped, restarting or
being upgraded. It holds the events it raises meanwhile, the last 256,
and sends them to the daemon that takes it over, which records each with
the time it happened and counts it in the [metrics](metrics.md) and for
a rollout's gates, and delivers it to the sinks. Such an event takes the
next sequence number when it is recorded, so in a listing its time is
earlier than that of the events above it:

```
$ muructl events
    57 12:31:10 info     daemon.started       daemon                   serving on http://0.0.0.0:8000, admin socket /run/muru/admin.sock
    58 12:31:10 info     release.adopted      shop@r3                  re-adopted the host (pid 4810)
    59 12:31:07 info     worker.started       shop@r3                  worker 1 started as pid 5120
    60 12:31:07 info     worker.ready         shop@r3                  worker 1 (pid 5120) is ready
```

A host holds each event until the daemon has told it the event is
recorded, so one raised in the moment a daemon stops is sent to the
daemon that follows, and every event is recorded once.

When a host raises more than 256 events with no daemon, the oldest are
dropped: its log says when that begins, and a `host.events_dropped`
warning, recorded ahead of the events it kept, says how many. The
release's log has a line for every event either way.

The daemon raises `disk.low` when a file system its directories are on
has less room than [`disk_warning`](disk-space.md#a-warning-before-one-fills)
allows, and `disk.recovered` when it has room again.

A prune of the daemon's [cache](disk-space.md#having-the-daemon-prune)
that removed something raises `cache.pruned`, with what went, the space
given back and why it ran, and one that fails raises the warning
`cache.prune_failed`. A clean of one of its
[uv caches](disk-space.md#keeping-the-uv-caches-within-bounds) raises
the same two, with the cache as the subject.

## The fields of an event

An event about a worker, a request or a restart has what its message
says as fields too, in `data`, for a script to read. `muructl events
--json` prints them, and a [webhook](#webhooks) delivers them:

```json
{"sequence": 1204, "time_unix_ms": 1798103564120, "type": "worker.exited",
 "subject": "shop@r3", "level": "warning",
 "message": "worker 1 (pid 5120) exited with status 1, restarting",
 "data": {"group": "default", "worker": 1, "pid": 5120, "reason": "crashed",
          "exit_status": 1, "uptime_ms": 2875310, "requests": 9120, "rss_bytes": 187432960}}
```

| Field | Value |
| --- | --- |
| `group` | the worker's group, `default` when none is named |
| `worker` | its index within the group |
| `pid` | the process the event is about |
| `reason` | why, as one word |
| `new_pid` | the process that takes its place |
| `exit_status` | the status it exited with |
| `signal` | the signal that ended it, such as `SIGSEGV`, in place of `exit_status` |
| `uptime_ms` | how long it had run, in milliseconds |
| `requests` | how many requests it had served, as it last reported |
| `rss_bytes` | its resident memory, as last measured |
| `waiting_for` | what its replacement waits for: `surge`, `unavailable` or `budget` |
| `request_id` | the request the event is about |
| `workers` | how many workers a restart is to replace |

These types have fields. Each has `group`, `worker` and `pid` unless the
table says otherwise:

| Type | `reason` | Other fields |
| --- | --- | --- |
| `worker.started` | | |
| `worker.ready` | | `uptime_ms`, the time it took to become ready |
| `worker.recycled` | `max_requests`, `max_lifetime`, `memory` or `container_memory` | `new_pid`, `uptime_ms`, `requests`, `rss_bytes` |
| `worker.restarted` | `restart` | `new_pid`, `uptime_ms`, `requests`, `rss_bytes` |
| `worker.timeout_killed` | `hard_timeout`, `loop_stalled` or `gil_stalled` | `new_pid`, `uptime_ms`, `requests`, `rss_bytes` |
| `worker.exited` | `crashed`, `start_failed` or `scaled_in` | `exit_status` or `signal`, `uptime_ms`, `requests`, `rss_bytes` |
| `worker.oom_killed` | `oom_killed` | `signal`, `new_pid` when it was being replaced, `uptime_ms`, `requests`, `rss_bytes` |
| `worker.loop_stalled`, `worker.gil_stalled` | `loop_stalled`, `gil_stalled` | `uptime_ms`, `requests`, `rss_bytes` |
| `worker.swap_waiting` | why it is to be replaced, as for `worker.recycled` and `worker.restarted` | `waiting_for` |
| `memory.leak_suspected` | `memory` | |
| `request.soft_timeout`, `request.past_deadline` | `soft_timeout`, `deadline` | `request_id` |
| `debug.breakpoint`, `debug.breakpoint_expired`, `debug.detached` | | |
| `debug.attached`, `debug.profile`, `debug.trace`, `debug.memory`, `debug.exec` | | `group` and `worker` when it was asked of one worker; no `pid` |
| `restart.started`, `restart.finished` | `cancelled` for one that was | `workers`; `group` when it was of one group; no `worker` or `pid` |

A field that is not known is left out: a worker that died before it first
reported has no `requests`, and one whose memory has not been measured
has no `rss_bytes`. A release whose host an earlier version of Muru
started gives the group and the reason alone. Fields may be added to a
type, so a reader passes over those it does not know.

## How long events are kept

Events are kept in the state store by age, with a cap on how many. The
`[events]` table of the daemon's configuration file sets both:

```toml
[events]
keep = "7d"          # events older than this are removed
max_count = 100000   # never more than this many
```

Those are the defaults. `keep` is a duration such as `36h` or `30d`, and
`max_count` is at least 1; 100,000 events take about 10 MB of the state
store. `muructl daemon reload` reads both again.

- Once a minute the daemon removes the events older than `keep`, oldest
  first. An event a host held while the daemon was stopped has an
  earlier time than the events recorded before it, so everything up to
  the newest event older than `keep` goes with it.

- When an event is recorded and there are more than `max_count`, the
  oldest go, whatever their age.

- The newest event is always kept, however old it is.

- Events a [webhook](#webhooks) has yet to deliver are kept past `keep`
  for as long as the sink is in the file, up to `max_count`.

Sequence numbers are never used again, and the events kept are always a
run of them with none missing. A listing from a sequence number whose
successors have been removed says so:

```
$ muructl events --after 40
muru: warning: events 41 to 1203 are past retention and were removed: the oldest kept is 1204
  1204 09:12:44 info     worker.recycled      shop@r3                  worker 2 (pid 6120) replaced by pid 6344: served 10000 requests (max_requests 10000)
```

`--after 0` lists from the oldest kept and warns of nothing. With
`--json` the answer carries the range as `past_retention_first` and
`past_retention_last`, both 0 when nothing asked for has gone.

`muructl deployment show --effective` lists both settings with where
each comes from, `daemon configuration` or `default`, and [`muructl
doctor store`](doctor.md#the-state-store) reports how many events are
kept and the oldest:

```
#   node: [events] keep = 7d (default)
#   node: [events] max_count = 20000 (daemon configuration)
```

## Development runs

A [development run](run-settings.md) and `muructl serve` answer `muructl
events` too, for the events their hosts raise: workers started,
recycled, replaced or exited, requests past a timeout or the deadline,
debugging sessions. They keep the last 256 in memory for as long as
they run, across reloads, numbered from 1, each with the release that
raised it as its subject (`shop@r2` after the first reload).
`--after`, `--follow` and the options that [show some of the
events](#showing-some-of-the-events) work as they do against the daemon. Each event
is printed to the run's terminal as well.

## Webhooks

A `[[events.sink]]` entry in the daemon's configuration file names a URL
to deliver events to:

```toml
[[events.sink]]
name = "ops"
url = "https://hooks.example.com/muru"
secret_file = "/etc/muru/hooks/ops.secret"
types = ["release.*", "traffic.*", "edge.*"]
level = "notice"
```

| Key | Effect |
| --- | --- |
| `name` | names the sink; events about the sink itself carry it as their subject |
| `url` | where deliveries go, `http://` or `https://` |
| `secret`, `secret_file` | the key deliveries are signed with, inline or read from a file; one of them is required |
| `types` | patterns the event type must match (`*` matches anything); every type when omitted |
| `level` | the least serious level delivered, `info`, `notice`, `warning` or `error`: `warning` delivers warnings and errors; every level when omitted |

Each delivery is an HTTP POST with one event as CloudEvents 1.0 JSON:

```json
{"specversion": "1.0", "id": "42", "source": "muru://node1",
 "type": "dev.muru.release.ready", "subject": "shop@r3",
 "time": "2026-10-24T12:20:03.418Z", "datacontenttype": "application/json",
 "muruseq": 42, "level": "info",
 "data": {"message": "ready: 2 workers listening"}}
```

`data` has the event's [fields](#the-fields-of-an-event) beside the
message, for a type that has any:

```json
"data": {"message": "worker 1 (pid 5120) exited with status 1, restarting",
         "group": "default", "worker": 1, "pid": 5120, "reason": "crashed",
         "exit_status": 1, "uptime_ms": 2875310, "requests": 9120}
```

The headers carry the same identification and the signature:

| Header | Value |
| --- | --- |
| `Content-Type` | `application/cloudevents+json` |
| `X-Muru-Event` | the type |
| `X-Muru-Delivery` | the id, which is the sequence number |
| `X-Muru-Signature` | `sha256=` and the hex HMAC-SHA256 of the body with the secret |

A receiver checks the signature over the exact bytes of the body before
trusting a delivery:

```python
import hashlib
import hmac

def verify(secret: bytes, body: bytes, header: str) -> bool:
    expected = "sha256=" + hmac.new(secret, body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, header)
```

Any 2xx response accepts the delivery. Anything else, or no answer within
ten seconds, is retried with a wait that doubles from one second to a
minute, for as long as it takes: deliveries to a sink happen one at a
time and in order, from a cursor the daemon keeps in its state store, so
a receiver that is down gets everything it missed once it is back, and a
daemon restart carries on where the last one stopped. A receiver can
therefore see an event twice, when the answer was lost, and the id tells
it so. A sink named for the first time starts from the events after it
was added. After three failed attempts in a row the daemon records an
`events.sink.failing` warning, and an `events.sink.recovered` notice when
deliveries get through again; both are delivered to the sink too, when
its filters allow.

Events a sink has yet to deliver are not removed for their age, but
`max_count` still bounds them. A sink that is down for long enough to
fall more than `max_count` events behind skips the ones removed: when it
next delivers, the daemon first records an `events.sink.lost` warning
that says how many events the sink skipped and their sequence numbers,
then delivers from the oldest kept.

```
  120431 08:02:11 warning  events.sink.lost     ops                      318 events, 20114 to 20431, were removed before delivery to https://hooks.example.com/muru: the sink was further behind than [events] max_count keeps
```

A sink taken out of the file holds nothing back, though its cursor
stays in the state store.
