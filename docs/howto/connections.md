# Connections and keep-alive

The edge limits the connections it holds open, per listener and per
client, and how long and how much each one may be used:

| Setting | Default | Meaning |
| --- | --- | --- |
| `max_connections` | 65536 | open connections per listener, the idle ones included; at the limit a new connection takes the place of an idle one, and is refused only when none is idle (see [when connections run short](#when-connections-run-short)) |
| `max_connections_per_client` | 256 | open connections per client address (IPv6 grouped by /64), applied first, so a client over its share closes nobody else's; a connection over the share is closed at once; `0` disables it; trusted proxies are exempt |
| `keep_alive_timeout` | 20s | how long a connection may have no request in progress before it is closed, over HTTP/1.1 and HTTP/2 alike; shorter when [connections run short](#when-connections-run-short) |
| `keep_alive_timeout_proxy` | 75s | the same for peers in `[proxy] trusted`, so it exceeds the idle timeouts of common load balancers; never shortened |
| `max_requests_per_connection` | 0 | requests served on one HTTP/1.1 connection before it is closed with `Connection: close`; `0` leaves it open |
| `http2.max_concurrent_streams` | 128 | concurrent streams per HTTP/2 connection |

Under the daemon the keys go in the `[limits]` table of its
configuration file:

```toml
[limits]
max_connections = 10000
max_connections_per_client = 100
keep_alive_timeout = '15s'
keep_alive_timeout_proxy = '90s'
max_requests_per_connection = 1000

[limits.http2]
max_concurrent_streams = 256
```

An open WebSocket counts toward both limits until it closes, over HTTP/1.1
as the connection it took over and over HTTP/2 as part of the connection it
was opened on. Where one address opens more than 256 connections, such as
the WebSockets of many people behind one office's address, raise
`max_connections_per_client`, or list the address in `[proxy] trusted` if it
is a proxy of yours.

How many requests may wait for a worker is a limit of its own,
[`max_queued_requests`](timeouts.md#how-many-requests-may-wait), 2500 for
the whole edge by default. It goes in the same `[limits]` table and not in
a listener's. An open connection with no request on it costs little, so to
bound memory in an overload lower `max_queued_requests` and not
`max_connections`: an HTTP/2 connection can carry many requests, and most
of the open connections may be idle.

## When connections run short

Browsers keep their connections open for a while after a page has
loaded, so on a busy site most of the open connections may be idle.
Idle connections do not keep new clients out:

- Above 80% of `max_connections`, idle connections are closed sooner than
  `keep_alive_timeout`. The time falls evenly from the configured value at
  80% to 2 seconds at the limit, and applies to the connections that are
  idle already. A trusted proxy's keep the whole of
  `keep_alive_timeout_proxy`.
- At `max_connections`, a new connection takes the place of the one that
  has been idle the longest, which is closed. A trusted proxy's is taken
  only when no other is idle. A client that has connected and sent nothing
  has 2 seconds to begin before its connection can go this way.
- When no connection is idle, the new one is refused. It gets a fast `503`
  with `Retry-After` while the overload reserve lasts, which is one percent
  of the limit and at least one connection, and is closed beyond that. An
  HTTPS listener closes it without an answer. A `503` with the reason
  `edge_overloaded` means that every connection is in use.

A connection is in use while it has a request in progress, a response still
being sent, an open WebSocket, a request head arriving or a TLS handshake
under way.

To keep idle connections for as long as `keep_alive_timeout` says, leave
room for them. A site's connections are about the new ones a second
multiplied by the seconds each one stays open: 200 new visitors a second,
each with one connection that is kept idle for 20 seconds after a page that
took 5, come to 200 × 25, or 5000 connections. Set `max_connections` so
that this is under 80% of it, or lower `keep_alive_timeout`.

A listener that closes idle connections to make room logs a warning, at
most once a minute:

```text
muru: warning: all 10000 connections that max_connections allows are taken: idle ones are closed to make room for new ones (74 since this was last said), and a new one is refused when none is idle (listener=0.0.0.0:443)
```

## A listener's own limits

A `[[listener]]` entry takes a `limits` table with the same keys, and
the three that bound reading a request's head, for the connections that
listener accepts. A key it leaves out is the `[limits]` table's:

```toml
[limits]
max_connections = 10000
keep_alive_timeout = '15s'

[[listener]]
address = '0.0.0.0:443'
tls = true

[[listener]]
address = '10.0.0.5:8080'

[listener.limits]
max_connections = 500
max_connections_per_client = 0
keep_alive_timeout = '120s'
max_header_bytes = '16KB'
```

The public listener holds 10000 connections and closes an idle one
after 15 seconds. The internal one, which a load balancer connects to,
holds 500, gives no client a share, keeps an idle connection for two
minutes and accepts request heads of at most 16KB.

| Key in a listener's `limits` | Meaning |
| --- | --- |
| `max_connections`, `max_connections_per_client`, `keep_alive_timeout`, `keep_alive_timeout_proxy`, `max_requests_per_connection`, `http2.max_concurrent_streams` | as in the table above |
| `max_header_bytes` | the largest request head, 64KB by default; a larger one is answered 431 |
| `max_headers` | the most headers in a request, 100 by default; more are answered 431 |
| `header_read_timeout` | how long a complete request head may take, 30s by default |

These are the limits the edge applies before it knows which [virtual
host](virtual-hosts.md) a request is for, so they belong to the listener
and not to a host. `muructl daemon reload` applies a changed table to
the connections accepted from then on.

`muructl run` takes `--max-connections`, `--max-connections-per-client`,
`--max-requests-per-connection`, and `--timeout keep_alive=15s` or
`--timeout keep_alive_proxy=90s`.

A connection is idle from the end of its last response until the next
request begins to arrive. An open WebSocket and a response that is still
being sent keep it in use. Once a request head has begun to arrive over
HTTP/1.1, `header_read_timeout` is the time it has, from its first byte
and whatever the keep-alive timeout is.

An idle HTTP/1.1 connection is closed. An HTTP/2 one is sent GOAWAY, which
lets a request that was already on its way finish, and is dropped when the
client has not closed it 5 seconds later. A client whose idle connection
was closed between requests retries on a new one, which browsers and HTTP
libraries do.

Every connection on a [Unix socket listener](behind-a-proxy.md#a-proxy-on-a-unix-socket)
is a proxy's: it is exempt from `max_connections_per_client` and kept
idle for `keep_alive_timeout_proxy`, whether or not the listener trusts
its forwarding headers. `max_connections` applies to it as to any
listener.

Each listener's open connections and what it refused are served on
`/metrics` as `muru_connections_open` and
`muru_connections_refused_total` by reason: `client_limit`, `overloaded`
(answered `503`) and `paused` (closed beyond the reserve). Those it closed
after their keep-alive timeout, shortened or not, are
`muru_connections_closed_idle_total`, and those it closed to make room for
a new one `muru_connections_evicted_total`. Evictions that go on say that
`max_connections` is too low for the site's idle connections, and
`overloaded` that it is too low for its connections in use. The
[metrics guide](metrics.md) lists them all.

A connection with a request in progress is in use for as long as the
response takes, but not when its client has stopped reading: a response of
which the client [takes nothing](timeouts.md#clients-that-stop-reading) for
the `response_idle` timeout is cut off.

## The backlog

Connections that arrive faster than the edge accepts them wait in the
listener's backlog. Muru asks the system for the longest backlog it
allows, on TCP and Unix socket listeners alike: `net.core.somaxconn` on
Linux, which is 4096 unless it has been set.

## Open files

Every open connection takes an open file in the edge, and a request
being served takes a second one there, for the edge's connection to the
worker, and one in the worker. The limit the system puts on a process's
open files therefore bounds the connections Muru can hold, and a login
shell or a container often gives a soft limit of only 1024.

`muructl daemon run`, `muructl serve` and `muructl run` raise their soft
limit on open files to the hard limit when they start, to at most
1,048,576, and say so in their log when that changed it:

```text
muru: the limit on open files was raised from 1024 to 1048576
```

The edge, the workers, services and everything else Muru starts take the
raised limit. Where the hard limit is itself too low, raise it where the
process is started: `LimitNOFILE=` in a systemd unit, which the packaged
[units](systemd.md) set to 1048576, `--ulimit nofile=` for a container,
or `ulimit -Hn` in a shell.

When a process does reach its limit, a listener cannot accept new
connections until some are closed. The edge logs a warning, at most
every 10 seconds for a listener, and goes on serving the connections it
holds:

```text
muru: warning: a connection to 0.0.0.0:8080 could not be accepted: Too many open files (os error 24); accepting goes on after a pause
```

`muru_accept_failures_total` counts the connections a listener could not
accept, by listener and by reason: `resources` when the process or the
system was out of open files, socket buffers or memory, and `connection`
when the client had gone before it was accepted.
