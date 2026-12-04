---
status: accepted
date: 2026-12-04
---

# ADR 0109: A requests rule says what some of a release's requests may do

## Context and problem statement

An application could set its body size and request timeouts for the
whole release, and for some paths only through what happened to serve
them: a worker group took `max_body_size` and the four request
timeouts, and a mount took `max_body_size` (ADR 0049). A larger body
for one upload path therefore meant a group of processes for it, or a
mount it did not need, and a limit could not follow a method, nor one
path under a mount. An upload the edge receives, the compression of a
response and its headers could be set for some paths by an operator's
route alone, so an application could not say them with its code, and
`muructl run` and `muructl serve`, which have no routes, could not do
them. A group's trailing `*` meant the same as no `*`, which left no
way to write a path with a variable segment. Where does an application
say what some of its requests may do? Sections 3.3, 4.6, 4.11 and 7.1;
issues 1154 and 1151.

## Decision drivers

- A setting has one place, and the table it is in says what kind of
  thing it is.

- What a request may do does not depend on how many processes serve
  it.

- An application's uploads, limits and headers hold in every mode:
  under `muructl run`, `muructl serve` and the daemon.

- Rules are selected the way worker groups already are, so a group and
  a rule for the same requests are written the same.

- An operator's route keeps the last word.

## Considered options

- A `[[tool.muru.requests]]` array of rules, each selecting requests by
  path and match lists and setting keys for them, with the limits taken
  off mounts and groups.

- Keep limits on groups and mounts, and add upload, compression and
  header keys to them.

- Routes in the project: let `[tool.muru]` declare routes of its own.

## Decision outcome

Chosen option: "A `[[tool.muru.requests]]` array of rules". Adding keys
to groups and mounts keeps a limit tied to processes and entrypoints
and still cannot follow a method or a path under a mount. Routes in the
project would give two parties the same object, and a route says where
a request goes, which an application does not decide for the node.

Each table of the project answers one question: a mount says which
entrypoint serves a path, a group which processes serve a request, a
rule what a request may do, and `[tool.muru]` the same for every
request no rule covers. Routes, virtual hosts and the daemon's
`[limits]` are the operator's.

A rule selects by `paths`, by `exact`, and by a `match` table of
`method`, `host` and `client_class` lists, as a group's. A path pattern
is a prefix on segment boundaries, and `*` is exactly one segment, in a
rule's paths and a group's alike, so `/reports/*` no longer covers
`/reports`; a `*` that is not a whole segment is refused. A rule
without paths covers every path. The path is the one the release sees,
after a route's stripped prefix and with a mount's prefix on it.

A rule sets `max_body_size`, the four request timeouts, the upload
keys, a `compression` table and a `response_headers` table. Rules that
cover a request are ranked: more match lists first, then the path with
more segments, then, between paths of a length read from the left, a
literal segment before a `*`. A request takes each key from the first
rule in rank that covers it and sets it, then from the release. The
limits and the compression keys are taken one at a time. The upload
keys are taken together from the first rule that sets `upload`, because
a precheck or a file limit has no meaning apart from the upload it
qualifies, and inheriting `precheck = true` from a wider rule into a
narrower one that names a different upload would surprise. A
`response_headers` table is taken whole from the first rule that has
it, since its `remove`, `set` and `add` are read together. Two rules
that ask the same of the same path are refused, as two groups are.

Beside the operator's settings: a route's limits come before the
rules'; a route's `upload` replaces the rules' upload keys; each
compression key is the route's, then the rule's, then the host's, then
the node's; the rule's response headers are applied before the host's
and the route's.

Mounts lose `max_body_size`. Groups lose `max_body_size`,
`request_deadline`, `body_idle_timeout` and `response_idle_timeout`,
and keep `queue_timeout`, which is how long a request waits for the
group's workers, with the worker timeouts. A removed key is refused as
any unknown key is: Muru is in alpha and carries no compatibility for
it.

The edge receives an upload a rule declares in every mode. `muructl
run` gains a spool, with the `--spool-quota` option and default that
`muructl serve` has, in the run's files directory in the user's state
location, since the directory of its sockets may be held in memory.

### Consequences

- Good: an upload path, a slow report or a stream is one short rule,
  with no processes or entrypoint made for it.

- Good: uploads, compression choices and response headers work the
  same under `muructl run`, `muructl serve` and the daemon.

- Good: a group and a rule with the same `paths` and `match` read as a
  pair.

- Bad: projects that set limits on a group or a mount, or relied on a
  trailing `*` covering the path itself, must change.

- Bad: a request's settings may come from several rules, so the answer
  for one path is found by ranking; `--print-config` and `deployment
  show --effective` list the rules to make that readable.

- Neutral: an application can still state a limit above its host's,
  as ADR 0049 left it; issue 1153 takes that up, in
  [ADR 0110](0110-the-application-asks-and-the-operator-caps.md), under
  which a route's limits no longer come before the rules' but cap
  them.

## More information

Sections 3.3, 4.6, 4.7, 4.11, 4.17, 6.8 and 7.1, and appendix C.
Issues 1154 and 1151. This record supersedes the part of
[ADR 0049](0049-a-virtual-hosts-settings-are-a-sites-defaults.md)
that put request limits on mounts and worker groups.
