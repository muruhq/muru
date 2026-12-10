---
status: superseded in part by ADR 0137
date: 2026-12-10
---

# ADR 0134: An automatic name reaches the site of the declared host that serves the application

## Context and problem statement

ADR 0114 gives each application that serves on a user daemon a host
`APP.localhost` with one route, at `/`, to the application, beside the
declared hosts. It did not consider a declared host that serves the
application with other routes. A file with a default host, a static
route at `/static/` and a route to the application made
`shop.localhost/static/app.css` go to the application, which answered
404, while the same path by the declared host's name was the file. The
listings also put the automatic host and route in the deployment
`default`, though ADR 0114 says they are in none. Section 4.3; issue
1278.

## Decision drivers

- `APP.localhost` is the address `muructl deploy` prints and `muructl
  open` opens, so it is taken to be the application's site.

- The address keeps working when hosts are declared (ADR 0114).

- No automatic name reaches a listener others can reach.

- A listing says what is so.

## Considered options

For the routes:

- The automatic host takes the routes and settings of the declared
  host that serves the application.

- No automatic name for an application a declared host serves.

- Document that the automatic name reaches the application only.

For the deployment shown:

- None, shown as `-`.

- The application's deployment.

## Decision outcome

Chosen options: "the automatic host takes the routes and settings of
the declared host that serves the application" and "none, shown as
`-`". The first makes the name mean what a developer takes it to mean
and keeps ADR 0114's address; the second is what ADR 0114 already
says.

- **Which declared host.** Of the declared hosts with a route to the
  application: the default host; else the first, in the order hosts
  are kept, with a route at `/` to the application; else the only one.
  With none, or with several that route to it only under other paths,
  the automatic host has the route at `/` to the application, as
  before.

- **The routes** are every route of that host, each under the
  automatic host: static routes, routes to upstreams and to other
  applications among them. They are taken as they are in force when
  the snapshot is compiled, with overlays and detours over them, and
  carry no name, since a route's name is unique.

- **The settings** are what the declared host does to a request and
  its response: limits, error pages and override, rate limits, request
  and response headers, compression, the access log keys, and the
  maintenance exemptions. The automatic host is in maintenance mode
  while the declared host is.

- **What stays the declared host's own:** its names, listeners and
  certificate, its canonical name and `use_canonical_name`, the
  redirects to the canonical name and to HTTPS, and `default`. The
  automatic host answers its own two names on the loopback listeners.

- **The listings.** `ListHosts` and `ListRoutes` give an automatic
  host and its routes an empty deployment, which muructl prints as
  `-`, so `--deployment default` no longer lists them.

- **The addresses.** An application served under a path of the host
  its name is like is given at that path of its automatic name, since
  the routes are what the addresses are read from.

### Consequences

- Good: the automatic name and the declared name are one site, so
  what works at one works at the other.

- Good: the listings no longer claim a deployment for what no
  deployment owns.

- Bad: an application served only under a path of a host, such as
  `/blog/`, has an automatic name whose `/` is the host's, not its
  own.

- Bad: a worker group claimed by `hosts`, and anything else that
  names the declared host, does not name the automatic one.

- Neutral: the route list of a user daemon is longer, a host's routes
  appearing again under each automatic name that is like it.

## More information

Section 4.3. Issues 1278 (this record) and 1198. Amends
[ADR 0114](0114-a-user-daemon-answers-each-application-at-app-localhost.md),
whose "a route at `/` to the application" now holds only where no
declared host serves the application.

The consequence that a worker group claimed by `hosts`, and anything
else that names the declared host, does not name the automatic one is
superseded by
[ADR 0137](0137-what-names-a-declared-host-covers-the-automatic-host-that-is-like-it.md):
a `host` list and the host's access log records cover the automatic
host. The rest of the decision stands.
