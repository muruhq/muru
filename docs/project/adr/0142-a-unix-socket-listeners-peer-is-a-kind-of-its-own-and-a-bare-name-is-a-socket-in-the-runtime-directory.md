---
status: accepted
date: 2026-12-13
---

# ADR 0142: A Unix socket listener's peer is a kind of its own, and a bare name is a socket in the runtime directory

## Context and problem statement

A listener may be a Unix socket, for a front proxy on the same machine
(sections 4.2 and 4.18, issue 157). Two questions had no answer that
followed from the rest of the design. A connection on a socket has no
address, yet trust in forwarding headers is decided by the peer's
address (section 4.7), and before this the one Unix listener there was,
a detour's (section 13.12), gave its peer the placeholder `127.0.0.1:0`
and trusted it as `loopback`. And a socket needs a path that is short,
that a front proxy's user can reach, and that one configuration file can
give for daemons whose runtime locations differ (section 13.8).

## Decision drivers

- Everything in `trusted` is explicit. A node that trusts `loopback`
  for a proxy on a TCP port must not come to trust every socket's peers
  by adding a Unix listener.

- An application and its framework expect an address in `REMOTE_ADDR`
  and in ASGI's `client`.

- A Unix socket's path is limited to 103 bytes on macOS and 107 on
  Linux, and section 13.8 keeps every path of Muru's within that by
  calculation, with one-letter directories and no names in paths.

- A front proxy's user has to pass through every directory above the
  socket, and the runtime location holds the admin socket and the
  hosts' sockets.

- A name an operator chooses must never meet a name Muru makes, such
  as a tunnel's socket.

## Considered options

For the peer:

- Keep the loopback placeholder and have `unix` match it, so that
  `loopback` and `unix` trust the same peers.

- A peer of a kind of its own, which `unix` matches and `loopback`,
  `private` and an address or range do not.

- Trust by the connecting process's user, from `SO_PEERCRED` or
  `getpeereid`.

For where a socket named without a directory is:

- A named place (section 4.11), `place:NAME`.

- The runtime location itself, beside the admin socket.

- A directory of the runtime location for listeners, `l/`, and another
  for the sockets Muru names itself, `t/`.

- No bare names: absolute paths alone.

## Decision outcome

Chosen option for the peer: "a peer of a kind of its own". In the edge
a peer is a TCP address or the peer of a Unix socket, and `unix` in
`trusted` or in a listener's `h2c` matches the second and nothing
else. What an application is told for an untrusted Unix peer stays the
placeholder, `REMOTE_ADDR` `127.0.0.1` and a `client` of
`("127.0.0.1", 0)`, and for a trusted one `muru.proxy_addr` is the
listener's name, `unix:/path`. A detour's run trusts `unix` where it
trusted `loopback`. The word has no colon, as `loopback` and `private`
have none, since `unix:` begins an address; `unix:` in `trusted` is
refused naming the word, for someone who knows nginx's spelling. Who may
connect is the file's owner, group and mode; the peer's user is not
read, and can become a `trusted` entry later without a change here.

Chosen option for the name: "a directory of the runtime location for
listeners". `address = 'unix:NAME'`, a file name of 1 to 29 characters
of `[a-z0-9._-]` not starting with a dot, is `RUNTIME/l/NAME`; an
absolute path is used as written and any other relative path is
refused. The daemon makes `l/` and `t/` when it starts, owned by the
service user when it is root. A place was not used because places are
an application's, bound for each application and resolved against a
release, and a listener belongs to the node.

### Consequences

- Good: a node's trust of loopback proxies says nothing about its
  sockets, and the reverse.

- Good: one file serves a system daemon, a user daemon and a named
  instance, and every bare name fits the path limit by calculation.

- Good: the proxy's user passes through `l/` without the runtime
  location's other sockets becoming reachable to it by the file modes
  of that directory.

- Bad: a configuration that trusted `loopback` for a detour's socket or
  expected it to cover a socket's peer no longer does; there are none
  outside Muru itself, where the detour's trust was changed.

- Good: client classes, rate limits and `exempt_addresses` follow
  `trusted` (issue 1337). A client that is the untrusted peer of a Unix
  socket is matched by `unix` in a class's `addresses` or a maintenance
  window's `exempt_addresses` and by no address, range or other word,
  and draws from a rate limit bucket of its own, so a rule written for
  loopback clients does not take a socket's peers for them. As first
  written, this record left those lists matching the placeholder
  `127.0.0.1`.

- Bad: what a list matches and what the application is told differ for
  such a client: the application and the access log have `127.0.0.1`,
  which `addresses = ['127.0.0.1']` does not match.

- Bad: the resolved path, not the name as written, is what a front
  proxy's configuration needs, so every place that names a listener
  shows the resolved path.

## More information

Issue 157 holds the options in full, with what nginx, Caddy, gunicorn
and uvicorn do for a Unix peer. Sections 4.2, 4.7, 4.18, 13.8, 13.9 and
13.12 of the specification describe the result. ADR 0002 (the daemon
binds the listeners), ADR 0026 (the service user) and ADR 0083 (the
runtime location holds sockets alone) are what it builds on.
