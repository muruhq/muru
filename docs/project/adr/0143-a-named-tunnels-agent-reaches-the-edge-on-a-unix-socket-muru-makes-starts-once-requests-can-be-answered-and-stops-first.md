---
status: accepted
date: 2026-12-13
---

# ADR 0143: A named tunnel's agent reaches the edge on a Unix socket Muru makes, starts once requests can be answered and stops first

## Context and problem statement

The daemon and `muructl serve` run the agent of a named Cloudflare
Tunnel (section 13.18, issue 481), with the tunnel module a development
run's quick tunnel was built on (section 13.17, ADR 0141). A named
tunnel differs from a quick one in a way that decides the design: it is
given by a token and is remotely managed, so its hostnames and the
service each is sent to are set at Cloudflare, by whatever the operator
typed there.

Three questions follow. How the agent finds the edge, and why the edge
may believe what arrives from it. When the agent starts, relative to the
releases the tunnel carries requests for. And when it stops, relative to
the edge.

## Decision drivers

- The tunnel's listener trusts its peer for the visitor's address, the
  scheme and the public host (section 4.7). That trust has to be real:
  whatever can connect to the listener can say it is any client.

- What the operator types at Cloudflare is typed once and must stay
  right across restarts, upgrades and reloads.

- A daemon restart or upgrade interrupts no traffic (section 13.3), the
  tunnel's included.

- A tunnel serves every application on its listener, so it cannot wait
  on one of them.

- Cloudflare stops sending a connector requests when the connector
  says it is going, and not when the origin stops accepting.

- A node that serves other listeners as well must not be stopped by a
  tunnel that cannot come up.

## Considered options

For how the agent finds the edge:

- A fixed loopback address the listener names, given at Cloudflare as
  the service.

- A Unix socket Muru makes, in a directory of its own in the runtime
  location, connectable by the agent's user alone.

- A locally managed tunnel, with a credentials file and an ingress
  configuration Muru renders.

- The token with a local `--url`, Muru choosing the address as for a
  quick tunnel.

For when the agent starts on a start from nothing:

- After the releases of the start are ready or have failed, with a
  bound on the wait.

- At once, the edge answering 503 for what is not ready yet.

For when the agent stops:

- First, at the start of a shutdown, and waited for before the edge
  stops accepting.

- With the edge, after the shutdown's delay.

## Decision outcome

Chosen option for the origin: "a Unix socket Muru makes". The token with
`--url` was checked first against a real remotely managed tunnel and
fails: with the hostname's service set to one port at Cloudflare and the
agent started with `--url` naming another, every request went to the
port set at Cloudflare, the agent applying the ingress it is sent. The
same check showed that Cloudflare's dashboard takes `unix:/path` as a
service, and that requests then arrive on the socket with the public
host and Cloudflare's headers. A loopback port can be connected to by
any local process, which could then set `CF-Connecting-IP`, so the trust
would be weaker than a run's, whose port is random and short-lived. The
socket is `RUNTIME/t/NAME.sock`, mode 0600 and owned by the user the
agent runs as, in the directory ADR 0142 set aside for the sockets Muru
names, and under serve `RUNDIR/t/cloudflared.sock`. Its path is fixed by the
listener's name, so what was typed at Cloudflare stays right. A locally
managed tunnel stays a later step: it has the operator run cloudflared's
own login and create commands first.

Chosen option for the start: "after the releases of the start are ready
or have failed". The agents wait until no release the daemon restored or
is applying is still starting, for 60 seconds at most. Until an agent
registers, Cloudflare has nowhere to send a request, so the wait costs
no request, where starting at once would send the first visitors a 503
for each application still starting. A daemon that takes over a running
agent leaves it as it is. Under serve the agent starts when the rest of
`/readyz` passes. Unlike a run's tunnel (ADR 0141), a tunnel that does
not come up never stops the daemon: it is reported and tried again,
since the node has other listeners and other work.

Chosen option for the stop: "first". On SIGTERM cloudflared unregisters
its connections at once and exits when its requests in flight have
finished (checked against a real tunnel: a 20-second request in flight
completed, and the agent exited as it did). The daemon and serve send
the signal at the start of a shutdown and wait for the exit while the
edge still accepts, inside the delay and the drain's share of the
budget, then run what is left of the delay and drain. Stopping the
agent with the edge would have Cloudflare send requests through the
delay, which is there for a load balancer that needs telling. A reload
that removes a tunnel listener stops its agent before the edge drops
the listener, for the same reason.

### Consequences

- Good: nothing but the agent's user reaches the tunnel's listener, so
  its trust in the forwarding headers needs no configuration and cannot
  be borrowed by another local process.

- Good: the service typed at Cloudflare never changes for a listener
  that keeps its name, and a replica of a serve stops taking requests
  the moment it is asked to stop.

- Good: the edge closes idle connections at a drain only after the
  agent has gone, so the keep-alive floor of section 13.18 has no race
  at shutdown.

- Bad: the operator copies a path from `muructl status` into
  Cloudflare's dashboard, and a runtime location that changes changes
  the path.

- Bad: with one connector, the hostname answers Cloudflare's error 1033
  from the agent's SIGTERM until an agent registers again, through a
  shutdown and the next start. A restart or upgrade of the daemon keeps
  the agent and has no gap.

- Bad: the agent's wait comes out of the shutdown's budget, so a long
  request through the tunnel leaves the drain less.

- Bad: cloudflared speaks HTTP/1.1 to a Unix socket, so gRPC is not
  carried by the tunnel's listener.

- Bad: a machine where a Unix socket cannot be used has no fallback
  built; a loopback listener trusted by `[proxy]` for the agent, with
  cloudflared run by hand, is what remains.

## More information

Issue 481 holds the twelve options in full and, in a comment, the
checks made against a real named tunnel with cloudflared 2026.12.0.
Section 13.18 of the specification describes the result, section 13.8
the directories, and section 4.7 the trust. ADR 0141 is a run's tunnel,
ADR 0142 the Unix socket listener and its directories, ADR 0059 the log
relay the daemon's agent runs under, ADR 0002 the daemon binding the
listeners it hands the edge, and ADR 0026 the service user the agent
runs as.
