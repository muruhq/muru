---
status: accepted
date: 2026-12-10
---

# ADR 0137: What names a declared host covers the automatic host that is like it

## Context and problem statement

ADR 0134 makes an application's automatic host take the routes and
settings of the declared host that serves the application, so that
`APP.localhost` reaches the same site. It listed one cost: a worker
group claimed by `host`, and anything else that names the declared
host, did not name the automatic one. The edge was told nothing of
which declared host an automatic host is like, so with a group that
has `match = { host = ["shop"] }` a request by `shop.localhost` was
served by the default group where the same request by the host's own
name was served by the group, and under other limits where a request
rule named the host. `muructl logs --access --host shop` left the
automatic name's records out. The site was the same in its routes and
settings and not in how the application served it (issue 1281).

## Decision drivers

- The promise of ADR 0134 is the same site. Which workers serve a
  request and which rule applies to it are part of the site.

- A record says which host answered. The automatic host stays a host
  of its own in what is recorded.

## Considered options

- Tell the edge which declared host an automatic host is like, and
  have a `host` list that names the declared host take the automatic
  host's requests too.

- Record the declared host as the virtual host of a request by the
  automatic name.

- Document it, and have a project name `APP.localhost` as well.

## Decision outcome

Chosen option: "tell the edge which declared host an automatic host is
like", because it keeps the record true and asks nothing of a project.

- **The snapshot's host says what it is like.** `like` in the edge's
  `Host` names the declared host an automatic host takes its routes
  and settings from; it is empty for every other host. The admin API's
  `Host` carries the same.

- **A `host` list covers it.** A worker group's and a request rule's
  `host` list is satisfied by the name the request carries, by the
  virtual host's configured name, and by the name of the declared host
  that host is like.

- **The host's records are those of both.** `muructl logs --access
  --host NAME` shows the records of the host and of the automatic
  hosts like it. A record's `virtual_host` is still the host that
  answered. A host with an access log file of its own already has
  both in it, the automatic host having taken that setting.

- **With the daemon stopped** the command reads the files and shows
  the records under the host's own name alone: which automatic hosts
  there are, and what each is like, is the running daemon's to say.

- **Maintenance is still turned on for the declared host**, by its
  name, as ADR 0134 decided.

### Consequences

- Good: a request by the automatic name is served by the workers, and
  under the rules, the same request by the host's own name is.

- Neutral: metrics and records by virtual host keep the automatic host
  apart.

## More information

Section 4.3. Issue 1281. Amends
[ADR 0134](0134-an-automatic-name-reaches-the-site-of-the-declared-host-that-serves-the-application.md),
whose consequence that what names the declared host does not name the
automatic one no longer holds.
