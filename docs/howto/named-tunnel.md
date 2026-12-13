# A named Cloudflare Tunnel for the daemon and muructl serve

The daemon and `muructl serve` can each run the agent of a named
[Cloudflare Tunnel](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/),
`cloudflared`, which connects out to Cloudflare and brings requests for
your hostnames back to Muru. No port is opened on the machine or its
network.

Muru makes a Unix socket for the agent's requests and serves it as a
listener of its own. You create the tunnel and its hostnames at
Cloudflare, give Muru the tunnel's token, and give each hostname the
socket as its service.

A development run has a tunnel of another kind, with no account, in
[a public address for a development run](tunnel.md).

## What you set up at Cloudflare

1. Create a tunnel in Cloudflare's dashboard and copy its token. The
   dashboard shows the token inside an install command, after `--token`
   or as the value of `TUNNEL_TOKEN`. The token is the long string
   alone.

2. Install `cloudflared` on the machine, or in the image, so that it is
   on the `PATH` Muru runs with. Do not install it as a service of its
   own: Muru starts it.

3. Start Muru with the tunnel configured, as below, and read the
   socket's path from `muructl status`.

4. Add a public hostname to the tunnel, and as its Service URL give
   `unix:` and the socket's path, such as
   `unix:/run/muru/t/cloudflared.sock`. The scheme of the URL sets the kind
   of service. The agent takes a new or changed hostname up while it
   runs.

Every hostname of the tunnel is given the same socket. Muru routes each
request by its `Host`, as on any other listener, so the hostnames are
also declared as [virtual hosts](virtual-hosts.md) or as the
application's own.

## Under the daemon

A `[[listener]]` of the daemon's configuration file names a tunnel in
place of an address:

```toml
[[listener]]
tunnel = { token = { store = 'node', key = 'cloudflared-token' } }

[secrets.store.node]
kind = 'file'
```

The token is a [secret](secrets.md) of one of the daemon's stores:

```console
$ muructl secret set node cloudflared-token
```

The `tunnel` table takes these keys:

| Key | Default | Meaning |
| --- | --- | --- |
| `token` | none, and required | the store and the key the tunnel's token is kept under |
| `name` | `cloudflared` | the listener's name: 1 to 24 lowercase letters, digits and hyphens, starting with a letter, and unique among the tunnel listeners |
| `command` | `cloudflared` | the agent's program: a name found on `PATH`, or an absolute path |
| `args` | none | further arguments for the agent, as [below](#arguments-for-the-agent) |
| `provider` | `cloudflared` | the agent that makes the tunnel; `cloudflared` is the only one |

A tunnel listener takes `limits` as any listener does, and none of
`address`, `owner`, `group`, `mode`, `tls`, `h2c` and `proxy`.

The daemon makes the socket `t/NAME.sock` in its runtime directory.
`muructl status` shows each tunnel with its state, its agent's process
and the socket, written as Cloudflare's dashboard takes it:

```console
$ muructl status
daemon   pid 4120 version 1.0.0
edge     pid 4127
serving  http://127.0.0.1:8080, unix:/run/muru/t/cloudflared.sock
tunnel   cloudflared up (cloudflared, pid 4391) on unix:/run/muru/t/cloudflared.sock
```

`muructl status --json` has the same in `tunnels`, and
`muructl daemon config show --full` says which socket each tunnel is
served on. The socket's mode is `0600` and it belongs to the user the
agent runs as: the daemon's own user, or the service user under a
daemon that runs as root.

A daemon may have several tunnel listeners, each with a `name` and a
token of its own.

### When the agent starts and stops

- When the daemon starts with nothing running, it starts the agent once
  the releases it restores or applies are ready or have failed to
  start, and after 60 seconds at most. Until then the tunnel's state is
  `waiting`.

- `muructl daemon restart`, an upgrade in place, and a daemon started
  again after a stop that left everything serving all take the running
  agent over. The tunnel carries requests throughout.

- An agent that exits is started again, with a wait that grows while it
  keeps exiting.

- A tunnel never stops the daemon. When `cloudflared` is not found, or
  the token is not in its store, the tunnel's state is `failed`,
  `muructl status` says why, a `tunnel.failed` event records it, and the
  daemon tries again every 10 seconds.

- `muructl daemon reload` starts the agent of a tunnel listener added to
  the file once the edge serves its socket, and stops the agent of one
  removed before the edge stops serving it. Changing a `tunnel` table
  stops its agent and starts it again.

- A shutdown stops the agent first. The daemon asks it to stop, waits
  for it to finish the requests it carries, and only then stops
  accepting connections. The wait comes out of the
  [shutdown's](daemon.md) budget.

- A stop that leaves everything serving leaves the agent running.

### Changing the token

The agent is given the token each time it is started, as the store has
it then. After changing the token at Cloudflare, set it in its store
and start the agent again:

```console
$ muructl secret set node cloudflared-token
$ muructl tunnel restart
muru: tunnel cloudflared: a new agent (pid 4520) was connected after 1.2 s and took over; the agent before it (pid 4391) stopped in 0.4 s
```

`muructl tunnel restart` takes the listener's name, `cloudflared` when none
is given. It starts a new agent beside the one that runs, waits for the
new agent to report that it is connected, and then asks the old one to
stop, which finishes the requests it carries first. The hostnames are
served throughout.

- When the new agent is not connected within 30 seconds, or the time
  `--timeout` gives, it is stopped, the old agent is left running and
  the command fails, saying why. The same happens when the new agent
  cannot be started, the token not being in its store.

- A tunnel whose agent could not be started so far has one started at
  once.

- `--json` prints what was done: both agents' processes and how long
  each step took.

- `muructl events` records `tunnel.restarted`, or
  `tunnel.restart_failed`.

An agent that exits and is started again by the daemon also takes the
token as the store has it then. When the token is no longer in the
store, the tunnel's state is `failed` until it is.

`muructl daemon restart`, an upgrade and `muructl daemon reload` leave
a running agent with the token it has.

The agent's output is in `tunnels/NAME.log` in the daemon's log
directory. `cloudflared` writes `Configuration file /dev/null was
empty` there at each start: Muru starts it with no configuration file,
so that no file on the machine sets where it sends requests.

## Under muructl serve

`muructl serve` takes a tunnel from a `[serve.tunnel]` table in
`muru.serve.toml` or in the file `--config` names:

```toml
[serve.tunnel]
token = { env = 'CLOUDFLARED_TOKEN' }
```

| Key | Default | Meaning |
| --- | --- | --- |
| `token` | none, and required | where the token is: `{ env = 'NAME' }`, a variable of the container's environment, or `{ file = 'PATH' }`, a file, a relative path taken from the directory of the file that names it |
| `required` | `true` | whether the container needs the tunnel |
| `command` | `cloudflared` | the agent's program: a name found on `PATH`, or a path, a relative one taken from the project directory |
| `args` | none | further arguments for the agent |
| `provider` | `cloudflared` | the agent that makes the tunnel |

The socket is `t/cloudflared.sock` in the run directory,
`/run/muru/t/cloudflared.sock` unless `--run-dir` names another, and the
start says so:

```console
$ muructl serve --config /etc/muru/serve.toml
muru: tunnel on unix:/run/muru/t/cloudflared.sock; its agent is started once the application is ready
muru: the tunnel's agent was started
muru: the tunnel is up
```

- The agent starts when the application's workers and its required
  services are ready.

- With `required = true`, `/readyz` answers `503` with `not ready: the
  required tunnel is not up` until the agent reports that it is
  connected, and again whenever the tunnel is down. An agent that exits
  five times in a row soon after starting is not started again, and
  `muructl serve` exits so that the container is replaced.

- With `required = false`, the tunnel does not hold `/readyz`, and its
  agent is started again for as long as the container runs.

- When `cloudflared` is not found or the token cannot be read,
  `muructl serve` does not start, and says which.

- An agent that exits and is started again reads the token again, so
  it has the file's content as it is then. To change the token, replace
  the container, as for its other secrets. `muructl tunnel restart` is
  the daemon's.

- On `SIGTERM`, `/readyz` fails and the agent is asked to stop at the
  same moment. `muructl serve` waits for the agent to finish the
  requests it carries, then stops accepting connections and drains.
  The wait comes out of `--shutdown-budget`, and the time it takes is
  taken off `--shutdown-delay`.

`--listen` is served as well, for a Service beside the tunnel.

Each replica of a Deployment runs an agent of its own on the same
token, and Cloudflare spreads requests across them. A replica that is
going away takes no new requests from the moment it is asked to stop.

In Kubernetes, the token is a Secret given to the container as a
variable or a mounted file:

```yaml
env:
  - name: CLOUDFLARED_TOKEN
    valueFrom:
      secretKeyRef:
        name: cloudflared
        key: token
```

## What the application sees

The tunnel's listener trusts the agent, and nothing else can connect to
its socket:

- The client's address is the visitor's, from `CF-Connecting-IP`.

- The scheme is `https`.

- The `Host` is the public hostname.

The listener has no gate and no entry links. To restrict who reaches a
hostname, put a Cloudflare Access application on it, and see `access`
below.

## Settings in Cloudflare's dashboard

Each public hostname has settings of its own under "Additional
application settings". Muru cannot see them, and some change how
requests reach it:

| Setting | Where | What to give it |
| --- | --- | --- |
| HTTP Host Header (`httpHostHeader`) | HTTP | Leave it empty. A value replaces the public `Host`, which Muru routes by. |
| Idle connection expiration (`keepAliveTimeout`) | Connection | Leave it at its default of 90 seconds, or keep it below the edge's own wait, as below. |
| HTTP2 connection (`http2Origin`) | Connection | Leave it off. It does not apply to a Unix socket, which `cloudflared` speaks HTTP/1.1 to. |
| Protect with Access (`access`) | Access | Turn it on, with the Access application's audience tag, to have `cloudflared` check the Cloudflare Access token on every request. |

### The idle wait

`cloudflared` keeps idle connections to the socket open and closes one
after `keepAliveTimeout`. The tunnel's listener keeps an idle
connection for at least 120 seconds, so the agent always closes first.
If `keepAliveTimeout` is set to 120 seconds or more, the edge can close
a connection as the agent sends a request on it, and a visitor now and
then gets a `502`.

To use a longer `keepAliveTimeout`, raise the edge's wait above it by
some seconds. Under the daemon:

```toml
[[listener]]
tunnel = { token = { store = 'node', key = 'cloudflared-token' } }
limits = { keep_alive_timeout_proxy = '5m10s' }
```

Under `muructl serve`, `--timeout keep_alive_proxy=5m10s`.

## Arguments for the agent

`args` holds flags for `cloudflared`'s connection to Cloudflare, each
flag and its value an entry of its own:

```toml
[[listener]]
tunnel = { token = { store = 'node', key = 'cloudflared-token' }, args = ['--protocol', 'http2'] }
```

`--protocol http2` is for a network that blocks UDP, which the default
protocol, QUIC, needs. `--edge-ip-version`, `--region`,
`--edge-bind-address` and `--loglevel` are given the same way.
[Cloudflare's list of run parameters](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/run-parameters/)
has them all.

Muru sets some flags itself and refuses them in `args`: among them
`--url`, `--token`, `--token-file`, `--metrics`, `--grace-period`,
`--config` and `--no-autoupdate`. The token is given to the agent in
its environment as `TUNNEL_TOKEN`, never on its command line, and Muru
writes it to no file.

## Telling the tunnel's requests apart

- The access log's JSON line has `"listener": "cloudflared"`, or the
  listener's `name`, and the text line has `tunnel=` and the visitor's
  address.

- The [metrics](metrics.md) count the requests in
  `muru_tunnel_requests_total`, labelled with the application, the
  listener's name and the status class.

- `muructl events` shows `tunnel.started`, `tunnel.adopted`,
  `tunnel.up`, `tunnel.down`, `tunnel.exited`, `tunnel.failed`,
  `tunnel.stopped`, `tunnel.restarted` and `tunnel.restart_failed`,
  under the subject `tunnel NAME`.

- The daemon's dashboard names each tunnel and its state beside the
  listeners.

## Limits to know

- **While the only agent is stopped, the hostname answers an error.**
  From the moment an agent is asked to stop, Cloudflare sends it no new
  requests. With other agents on the same tunnel, the replicas of a
  Deployment for one, they take the requests. With one agent, a
  visitor gets Cloudflare's error 1033 until an agent connects again:
  through a daemon's shutdown and next start, and through the removal
  and return of a tunnel listener. A daemon restart or upgrade keeps
  the agent and has no such gap, and neither has
  `muructl tunnel restart`, which has two agents connected while one
  takes over from the other.

- **Cloudflare limits what passes through a tunnel**: how long a
  response may take before Cloudflare answers `524` while the worker
  carries on, which matters for a long upload and for a stream that is
  silent for long, and the largest request body each plan allows, which
  can be far below what a Muru route allows. The limits are
  Cloudflare's and change with it:
  [connection limits](https://developers.cloudflare.com/fundamentals/reference/connection-limits/),
  [upload limits](https://developers.cloudflare.com/cache/concepts/default-cache-behavior/#upload-limits)
  and
  [origin parameters](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/origin-parameters/).

- **gRPC needs HTTP/2 to the origin**, which `cloudflared` speaks only
  over TLS, so a [gRPC](grpc.md) mount is not served through the
  tunnel's socket.

- **A quick tunnel**, the kind with no account, is a development run's
  alone.
