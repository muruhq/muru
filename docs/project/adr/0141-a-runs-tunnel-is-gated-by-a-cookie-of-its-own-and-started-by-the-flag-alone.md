---
status: accepted
date: 2026-12-12
---

# ADR 0141: A run's tunnel is gated by a cookie of its own, started by the flag alone, and a run without it does not start

## Context and problem statement

`muructl run --tunnel` gives a development run a public HTTPS address
from a cloudflared quick tunnel (section 13.17, issue 1322). The address
is a random name under `trycloudflare.com`, and behind it is a
development run: error pages show tracebacks, the toolbar shows request
records, and the code is whatever is in the editor. Until now a run was
reached from loopback alone unless `--public` was typed.

Three questions follow. What must a visitor hold for the tunnel to serve
them. What may turn a tunnel on. And what the run does when the tunnel
it was asked for does not come up.

## Decision drivers

- A random name is not a secret. It is in certificate and DNS logs, in a
  browser's history and in every message it was pasted into.

- A phone and a colleague's browser are let in with nothing installed,
  and a webhook, which can hold no cookie, still gets through.

- What the gate needs does not reach the application or change what it
  sees: its own cookies, its sessions and its previews work as they do
  on `localhost`.

- Making a checkout public is something its developer does knowingly,
  each time.

- The application is told its public address before it starts.

- Issue 481, a named tunnel under the daemon, reuses what is built.

## Considered options

For the gate:

- A cookie of the gate's own, `muru_tunnel`, set by a one-time entry
  link, checked on the tunnel's listener alone.

- The release preview's cookie and paths (section 4.22), with the run as
  a previewed release.

- HTTP Basic authentication on the tunnel's listener.

- No gate: the random name is the protection.

For what starts a tunnel:

- The `--tunnel` flag alone, with a table that only configures it.

- A `tunnel = true` key in the run table beside the flag.

For a tunnel that does not start:

- The run fails.

- The run goes on without a tunnel and says so.

## Decision outcome

Chosen option for the gate: "a cookie of the gate's own", because the
other three each fail a driver. The preview cookie means "send me to
this release", is honoured on every listener, and belongs to a daemon's
routing: a run sets no `previews` in its snapshot, a detour's run
already receives preview cookies from the daemon's edge, and one cookie
with two meanings would have a tunnel visitor's cookie read as a preview
somewhere else. Basic authentication asks a phone's user to type a
password, has no one-time form, and is sent by the browser to the
application as an `Authorization` header that the application may act
on. No gate leaves tracebacks and the toolbar to whoever finds the name.

The gate is checked only for requests that arrive on the tunnel's
listener, so it cannot lock the developer out of `localhost`. Its secret
is made when the run starts and held in memory. The entry link carries a
one-time token and not the secret, kept as release preview keeps its
tokens (a SHA-256, single use, a lifetime), so a link that leaks after
it was used opens nothing. `open_paths` lets a webhook through by path,
and `access = "open"` drops the gate for a developer who wants that.

Chosen option for what starts a tunnel: "the flag alone", because a key
in a committed file would make every colleague's run public when they
pull, and one in `muru.local.toml` would make a run public long after
the day it was wanted. `--public` already follows this rule (section
13.1). The table holds what is tedious to type and harmless to commit:
the open paths, the access mode, and where the agent is.

Chosen option for a tunnel that does not start: "the run fails", because
the developer asked for a public address and a run without one is not
what they asked for, and the workers need `MURU_TUNNEL_URL` in their
environment before they start. Going on would leave an application
configured for no address and a developer waiting for a link. The
failure shows the agent's last lines, where an unreachable Cloudflare or
its limit on new tunnels is named. After the tunnel has once come up the
rule turns over: losing it never stops the run, since by then the
developer has work in progress on `localhost`.

### Consequences

- Good: a tunnel's address serves nothing of the application until its
  developer hands out a link, and reading status, the dashboard, events
  or the access log never yields one.

- Good: the application sees the visitor's address, `https` and the
  public host, and never the gate's cookie or token.

- Good: the tunnel module of `muru-controller` and the gate in the edge
  are separate from a run, for issue 481 to use.

- Bad: a visitor whose browser blocks cookies cannot get in, and each
  browser needs a link of its own.

- Bad: a new tunnel name after a restart means new links for everyone,
  since a cookie belongs to the host that set it.

- Bad: a run started with `--tunnel` on a machine with no network does
  not start. The developer runs it again without the flag.

- Bad: a form posted from another site to the tunnel's address carries
  no `SameSite=Lax` cookie and is refused by the gate, unless its path
  is an open one.

## More information

Section 13.17 of the specification has the tunnel, section 4.24 the
gate, and section 4.22 the entry tokens it shares with release preview.
Issue 1322 is the work, and issue 481 the named tunnel under the daemon
that follows it. ADR 0084 is the preview secret, and ADR 0075 the
detour's entry link the mechanism came from.
