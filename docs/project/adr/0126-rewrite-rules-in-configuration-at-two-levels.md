---
status: accepted
date: 2026-12-08
---

# ADR 0126: Rewrite rules in configuration, a release's and a route's

## Context and problem statement

Muru had no way to serve a request for one path as another by a
pattern. A route's `strip_prefix` moves part of a path into
`SCRIPT_NAME` (ADR 0078), an application's `X-Muru-Redirect` is routed
afresh but always as a GET with no body (issue 1235), and the only
external redirects were the fixed ones of a virtual host. Short URLs,
old URLs kept working after a site is rearranged, and one page served
for every path under a single-page application all needed middleware
in the application, which cannot reach a static entry, another mount or
an internal mount, and whose redirects hard-code where the application
is mounted.

Rewriting has a bad name from mod_rewrite under Apache, where the URI
was changed before `SCRIPT_NAME` and `PATH_INFO` were derived from it
while `REQUEST_URI` kept the original, and nothing said which was
which.

How should a path be rewritten, by whom, and what is the application
told?

## Decision drivers

- `SCRIPT_NAME` and `PATH_INFO` together are always a path that routes
  back to the same handler.

- The client's own method, path, query and host are always in one named
  place (ADR 0125).

- A request with a body can be sent to another path with the body kept,
  which only something that runs before any handler can do.

- A pattern cannot be tricked by how a path is spelled.

- An application's URL scheme belongs with its code, and an operator's
  routing with the node.

## Considered options

- Middleware in the application, as now.

- Changing the path in place before routing, as mod_rewrite does, with
  regular expressions.

- Rules in configuration, matched on path segments, at one level.

- The same at two levels: a release's rules and a route's.

## Decision outcome

Chosen option: rules in configuration at two levels.

- A release's `rewrite` list (`[[tool.muru.rewrite]]`) matches the path
  the release sees, so it goes with the application wherever it is
  mounted, and its targets are within the release. A route's `rewrite`
  matches the client's path, and its targets are any path of the host.
  A route's rules run first.

- One ordered list at each level, the first match used. Rewrites and
  redirects share the list because order matters between them. The name
  is `rewrite`: `rules` is too close to the requests rules, which are
  ranked and not ordered.

- Each list is consulted once for a request, and sub-requests are not
  matched at all, so a request is rewritten at most twice and a loop
  cannot be written.

- Templates are `{name}` for one segment and `{name...}` for the rest,
  matched against the router's own segments. `*` cannot name a capture,
  and `${KIND:NAME}` in an `env` template is a value looked up
  elsewhere, not a capture. There are no regular expressions and no
  converters.

- `from` is the whole path, not a prefix.

- A rewrite keeps the method, the headers and the body, and the body
  settings of the path the request lands on apply. A route's rewrite is
  routed again, and everything a route sets comes from the route the
  request lands on.

- The application is told with `muru.rewritten_by`, `route` or
  `project`, beside the `muru.original_*` keys. A rewritten request is
  the client's own and not a sub-request. The rule is named in the
  access log, not to the application.

- A redirect's status is two choices, `redirect` (`temporary` or
  `permanent`) and `method` (`keep` or `get`), and not a number: 307
  where neither says otherwise. A release's redirect to a path is
  relative to its mount point. A URL is allowed with the method kept.
  A `Cache-Control` for a redirect is a header rule's to set.

- A detour's paths are matched against the rewritten path.

### Consequences

- Good: the environ is coherent, and a handler can always tell what
  the client asked for.

- Good: a POST reaches another path with its body, with nothing
  buffered at the edge.

- Good: a project's rules hold under `muructl run`, `muructl serve` and
  the daemon alike.

- Bad: URLs an application builds are for the path it was given, so
  the target stays reachable by clients unless the application builds
  its links from `muru.original_path`.

- Bad: a rewrite to a path nothing serves is found only when a request
  gets a 404, since a `to` with captures is not one path to check.

- Neutral: a reverse redirect, from a target back to its alias, is two
  rules in the list and has no key of its own.

## More information

Issue 1173. Section 4.23, with sections 4.5, 4.6, 4.10 and 4.21. ADR
0078 (`strip_prefix`), ADR 0125 (the `muru.original_*` keys), issue
1235 (an internal redirect is always a GET), issue 1239 (`permanent`
for a virtual host's own redirects).
