---
status: accepted
date: 2026-12-05
---

# ADR 0111: The daemon's default listener is not muructl run's

## Context and problem statement

With no `[[listener]]` in its file, the daemon served plain HTTP on
127.0.0.1:8080, the port `muructl run` uses (with 8443 for `--https`).
A user daemon and a development run on one machine could not both be
up unless one was given another port, yet running both is the normal
case when developing under the daemon: a project kept running with
`muructl deploy` while another is worked on with `muructl run`. Which
of the two keeps 8080, and where does the other go? Sections 4.2 and
13.1; issue 1197.

## Decision drivers

- A user daemon and `muructl run` start beside each other with no
  flag.

- 8080 is the port people expect in development, and the tutorials and
  `muructl open` are built around `muructl run` on it.

- A daemon in production names its own listeners, so its default
  matters only for a user daemon on a development machine.

- The port must be one browsers open and other development servers do
  not commonly hold.

## Considered options

- The daemon moves to 9080, with 9443 the documented port for a user
  daemon's TLS listener.

- `muructl run` moves and the daemon keeps 8080.

- Another port for the daemon: 10080, 8000, 8888 or 5000.

## Decision outcome

Chosen option: "The daemon moves to 9080", because the daemon's
default is the one that only a development machine relies on. Moving
`muructl run` would change the port of the command used most. 10080 is
on the browsers' list of blocked ports, 8000 is Django's `runserver`,
8888 is Jupyter's and 5000 is Flask's and macOS AirPlay's, all likely
to be running beside Muru. 9080 and 9443 are on no blocked list and
read as the siblings of 8080 and 8443.

There is still no default TLS listener: TLS under the daemon is a
listener with `tls` set. 9443 is only the port the documentation shows
for it.

### Consequences

- Good: `muructl up` and `muructl run` work on one machine with
  nothing configured.

- Bad: a daemon that relied on the default answers on another port
  after an upgrade. No release has been made with users to move, and a
  `[[listener]]` entry keeps the old address.

## More information

Specification sections 4.2 and 13.1. Issue #1197.
