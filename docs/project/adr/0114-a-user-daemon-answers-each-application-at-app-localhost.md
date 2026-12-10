---
status: superseded in part by ADR 0134
date: 2026-12-05
---

# ADR 0114: A user daemon answers each application at APP.localhost

## Context and problem statement

With no host declared one application takes every request, and a
second could not serve until hosts and routes were declared, which only
`muructl apply` does. Keeping two projects running under a user daemon
meant writing and applying a file of hosts and routes, though every
application already has a name and browsers resolve every `.localhost`
name to loopback. Putting `.localhost` hosts in a project's
`muru.deploy.toml` would be worse: declaring any host switches the
daemon to routing by name, so a file carrying only `shop.localhost`
into production would cut off the public name. How do several
applications under a user daemon each get an address with nothing
declared? Section 4.3; issue 1198.

## Decision drivers

- Nothing a production node serves changes: no name is answered that
  the operator did not declare, on any listener others can reach.

- A developer's second `muructl deploy` works, and the address it gives
  keeps working when a third application arrives or hosts are declared.

- Declared configuration always wins over what is inferred.

- No stored state that an apply, a prune or an export has to know
  about.

## Considered options

- Automatic `APP.localhost` and `*.APP.localhost` names, compiled into
  the routing snapshot for a user daemon's loopback listeners.

- Hosts in each project's `muru.deploy.toml`.

- A `*.localhost` wildcard host declared once.

- Hosts and routes written to the store when an application first
  serves.

## Decision outcome

Chosen option: "automatic names compiled into the snapshot", because
it needs no file, carries nothing into production and leaves the
declared state untouched. Hosts in a deploy file change how every
request is routed and travel with the project. A `*.localhost` wildcard
cannot say which application a name means. Stored hosts would be owned
by no deployment, and every apply with `--prune` would have to know not
to remove them.

The names are answered by a daemon in user mode, on listeners whose
address is loopback, unless `[daemon] local_names = false`, which is
read at start. For each application with a serving release the daemon
adds, after the declared hosts, a host named `APP.localhost` with the
names `APP.localhost` and `*.APP.localhost`, bound to those listeners,
and a route at `/` to the application. A name a declared host has,
exactly or through a `*.` or `**.` wildcard, is left out, and so is the
whole host when a declared host has its name. Names matched only by a
declared regular expression are not left out: the exact automatic name
is matched first, as any exact name is.

Where every listener answers the names, the refusals of section 4.3 do
not apply and several applications serve with no host declared. With
one application serving and no host declared the snapshot carries no
host, as before, so the application takes every name on every listener
and nothing about a single application changes. With several, the
snapshot carries the automatic hosts and the list of applications, and
the edge answers a request no host takes, on a loopback listener and
for `localhost`, a name under it or a loopback address, with 404
`no_application` and each application's address under the scheme and
port the request used. The status is an error so that a script reading
`localhost` does not take the list for an application's answer.

Where a daemon has a listener others can reach and no host declared,
nothing changes: one application takes every request, and a second is
refused.

### Consequences

- Good: two projects are deployed and opened with no file of hosts.

- Good: `muructl deploy`, `muructl open` and the dashboard give
  `APP.localhost` first, an address that stays right as applications
  are added.

- Bad: with one application serving, `OTHER.localhost` reaches it too,
  until a second application serves.

- Bad: an application named as a declared host's wildcard would be
  (`*.localhost`) has no automatic first name; the declared host
  decides.

- Neutral: the automatic hosts appear in `muructl host list` and
  `muructl route list`, marked, and in no export.

## More information

Related: [ADR 0111](0111-the-daemons-default-listener-is-not-muructl-runs.md)
for the port a user daemon serves on. The certificate a user daemon's
TLS listener serves for these names is issues 1194 and 1195.

That an automatic host has only a route at `/` to its application is
superseded by
[ADR 0134](0134-an-automatic-name-reaches-the-site-of-the-declared-host-that-serves-the-application.md):
where a declared host serves the application, the automatic host takes
that host's routes and settings. The rest of the decision stands.
