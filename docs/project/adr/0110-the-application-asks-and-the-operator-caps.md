---
status: accepted
date: 2026-12-04
---

# ADR 0110: The application asks for a request's limits and the operator caps them

## Context and problem statement

Five limits bound one request: `max_body_size`, `queue_timeout`,
`request_deadline`, `body_idle_timeout` and `response_idle_timeout`.
ADR 0049 ranked every scope that could set one as a plain override: the
route's, then the release's, then the virtual host's, then the daemon's
`[limits]`, then the default. A value therefore meant two things at
once. On a host it was a default for applications that set nothing,
and an application that set its own passed it, so an operator who
wrote `max_body_size = "1MB"` on a host had bounded nothing. On a route
it replaced what the application asked, upwards as well as downwards,
so an operator could give an application a body it had never said it
could take. `muructl run` and `muructl serve` had options that replaced
the project's values, and a run had a body default ten times the
daemon's, so a project behaved differently where it was developed and
where it was deployed. Who decides a request's limits, and what does
each scope's value mean? Section 4.6; issue 1153.

## Decision drivers

- The application knows what its requests need, and says so with its
  code.

- The operator must be able to bound what any application takes from
  a node, and a bound that the bounded party can pass is none.

- A value means the same thing in every table of a kind.

- A project behaves the same under `muructl run`, `muructl serve` and
  the daemon.

- Somebody who asked for a limit and did not get it is told, with what
  would give it.

## Considered options

- The application asks and every operator scope is a cap.

- Keep the ranked overrides, and add a separate `max` key to each
  operator scope.

- Caps, with a `limits.default` beside them for the operator's
  defaults.

## Decision outcome

Chosen option: "The application asks and every operator scope is a
cap". A second key in each scope keeps the ambiguous one and doubles
the tables. A `limits.default` gives the operator a second way to set
an application's value, which is the confusion being removed: an
operator who wants an application that asks nothing to have less
lowers the cap, which lowers the default with it, and one who wants it
to have more asks the application's owner, or sets the key in the
release's table of an applied file, which is the application's.

The application's settings are requests: its release's table, its
`[[tool.muru.requests]]` rules and a worker group's `queue_timeout`
(ADR 0109). Every `limits` table of the operator's is a cap, with the
five keys flat: the daemon's `[limits]`, a virtual host's, an
application's, a route's, `[serve.limits]` in the serve file and
`[run.limits]` in muru.local.toml. `--max-body-size` and the `queue`,
`deadline`, `body_idle` and `response_idle` names of `--timeout`, with
their `MURU_SERVE_` variables, are the node's caps for a run and a
serve. A host and a route lose their `max_body_size` key and
`timeouts` table to `limits`. The project's serve table loses
`max_body_size`, and it and the run table refuse request timeouts and
`limits`, since a project's file is the application's and a cap is the
operator's.

A limit's value is what is asked, else the built-in default; lowered
to the cap of the most specific of the route, the application and the
host that states the key; then lowered to the node's cap. A cap never
supplies or raises a value. The most specific cap is used, and not the
smallest, so an operator can allow one route more than its host, which
is what a route's own key was for; the node's cap bounds them all, so
one table still bounds the machine.

| Limit | Built-in default | Built-in cap |
| --- | --- | --- |
| `max_body_size` | 10MB | 100MB |
| `request_deadline` | 60s | 10m |
| `queue_timeout` | 5s | 30s |
| `body_idle_timeout` | 60s | 5m |
| `response_idle_timeout` | 60s | 5m |

The default deadline falls from 300 seconds to 60, and a development
run's body default from 100MB to the 10MB every mode has. The built-in
caps are wide enough that most applications that ask are given what
they ask with no operator involved, and narrow enough that a mistake
in a project's file cannot hold a connection or a disk for hours.

A route with no application, to an upstream or to static files, has
nobody to ask, so its `limits` are the values, under the host's and
the node's caps.

An application's caps belong to the application and not to a release:
they are set with `muructl app set --limit` or in `[app.NAME.limits]`,
travel on the application's entry in the snapshot, and hold for the
serving release at once. An operator bounding a running application
does not wait on a deploy.

A limit the application stated that a cap lowered is reported where
its author will see it: by `muructl run` and `muructl serve` as they
start and by `muructl deploy`, naming who asked, the cap, and what
raises it. A built-in default that a cap lowers is not warned of, since
nobody asked for it. A release's `lowered` list, worked out against
the caps as they stand when it is read, is in `muructl release show`,
the admin API and the dashboard; `--print-config` and `deployment show
--effective` show the caps and what they lowered; and the 413 or 504
of a request a cap bounded names the cap.

Muru is in alpha and carries no compatibility for the removed keys:
each is refused as an unknown key, or with a message naming where the
setting now goes.

### Consequences

- Good: a cap an operator writes holds, whatever the application
  asks.

- Good: an application gets the limits it states in every mode, and
  its file reads the same on a laptop, in a container and under the
  daemon.

- Good: `limits` means one thing in every table that has it.

- Bad: applied files that set `max_body_size` or `timeouts` on a host
  or a route must move them into `limits`, and one that used a route
  to give an application more than it asks must have the application
  ask.

- Bad: applications that relied on the 300 second deadline, or on a
  development run's 100MB body, must ask for them.

- Neutral: the lowered list of a release is worked out when read, so
  it follows a change of caps and is not a record of what was true at
  the deploy.

## More information

Sections 3.3, 4.5, 4.6, 4.11, 13.1 and 13.9, and appendices A and C.
Issue 1153. This record supersedes the part of
[ADR 0049](0049-a-virtual-hosts-settings-are-a-sites-defaults.md) that
ranks every scope's limit as a plain override, and the sentence of
[ADR 0109](0109-a-requests-rule-says-what-some-requests-may-do.md) that
puts a route's limits before the rules'.
