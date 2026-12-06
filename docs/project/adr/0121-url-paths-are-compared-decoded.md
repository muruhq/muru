---
status: accepted
date: 2026-12-06
---

# ADR 0121: URL paths are compared decoded, and a path in the configuration is text

## Context and problem statement

The edge matched routes, mounts, worker groups, request rules, static
paths, detour paths and maintenance exemptions against a request's path
as the client spelled it, percent-encoding included, while the
application received the path decoded (section 4.5). A request that
escaped a character that needs no escape, `/%61dmin` for `/admin`,
missed its route and was served by a broader one, usually `/`, whose
application still saw `PATH_INFO=/admin`: anything a route adds for its
paths, authentication among it, was skipped. A path in the configuration
that needs encoding never matched when written as text (`/café`, `/a b`),
and matched when written encoded only for one spelling, with the escapes
then copied into `SCRIPT_NAME`, which PEP 3333 and RFC 3875 say is not
URL-encoded. A trusted `X-Forwarded-Prefix` reached `SCRIPT_NAME` still
encoded too, so `PATH_INFO` became the whole path (issues 1188 and
1189). The question is what a path is compared as, how one is written in
the configuration, and what becomes of an encoded slash.

## Decision drivers

- The route the edge picks and the path the application acts on must
  agree, for every spelling of a path a client can send.

- `SCRIPT_NAME` and `PATH_INFO` (ASGI `root_path` and `path`) are the
  decoded path in two parts, as PEP 3333, RFC 3875 and the ASGI
  specification ask.

- A path in a TOML file is text in UTF-8, and a path nothing can match
  must not be accepted silently.

- An upstream and ASGI's `raw_path` keep the path as the client spelled
  it.

## Considered options

- Compare decoded bytes, with configuration paths written as text, as
  Apache does.

- Keep configuration paths encoded as on the wire, and normalise both
  sides (hex case, unreserved characters) before comparing. Non-ASCII
  paths must then be encoded by hand, and `/café` needs refusing.

- Allow ASCII only in configuration paths. Sites could not route
  localised paths.

- For an encoded slash: decode it before routing, which makes the
  decoded path's segments differ from the raw path's, so every split of
  the raw path must be mapped; keep it encoded in `PATH_INFO`, which
  breaks RFC 3875 and is ambiguous beside `%252F`; or refuse it.

## Decision outcome

Chosen option: compare decoded bytes, with configuration paths as text
and an encoded slash refused, because the route and the application then
always agree, a path is written the way people read it, and a split of
the path stays a split after whole segments.

- A request's path is percent-decoded before anything is matched against
  it: routes, static routes and directories, mounts, worker groups,
  request rules, detour paths, maintenance exemptions and the edge's own
  reserved paths. The target of an internal redirect and of a
  sub-request is treated the same.

- A path in the configuration is Unicode text, compared as its UTF-8
  bytes: `/café` matches `/caf%C3%A9`, `/caf%c3%a9` and `/c%61f%C3%A9`.
  A `%` in one is refused where the configuration is checked, with the
  decoded text to write instead, and so is a backslash.

- There is no Unicode normalisation: paths compare byte for byte, as in
  Apache, so NFC and NFD forms of a character differ. Browsers send NFC.

- A request path with `%2F`, a backslash (as itself or `%5C`), `%00` or
  a `%` that begins no escape is answered 400 `bad_path`, as RFC 3875
  section 4.1.5 allows and Apache does by default for `%2F`. With no
  encoded slash, the decoded path has the raw path's segments one for
  one. An internal redirect to such a target is answered 500
  `bad_redirect`.

- `SCRIPT_NAME` is the leading part of the decoded path that the
  trusted prefix, the route's stripped part and the mount's path cover,
  and `PATH_INFO` the rest: bytes as a Latin-1 string for WSGI, decoded
  as UTF-8 for ASGI.

- A trusted `X-Forwarded-Prefix` is a leading part of the path the
  client asked for, so it is decoded as the path is. One with an encoded
  slash, a backslash, a NUL, a bad escape or a `.` or `..` segment is
  not applied, as any malformed forwarding value is not.

- ASGI's `raw_path` and the path an upstream, a managed HTTP release and
  a detour are sent keep the client's spelling, the stripped part taken
  off after its segments. The trusted prefix stays in front of
  `raw_path`, in the proxy's spelling, so `raw_path` decodes to `path`
  (issue 1190).

The edge does this with one spelling of a path, the canonical one, in
which two paths are the same text exactly when their decoded bytes are:
a byte that may stand in a path as itself does, and every other byte is
an upper-case escape. A request's path is rewritten to it on arrival,
the client's spelling kept beside the request, and a snapshot's paths
are rewritten to it when the snapshot is compiled, so the comparisons
themselves are unchanged.

### Consequences

- Good: no spelling of a path reaches a route other than the one its
  plain spelling reaches, and a route's policy cannot be passed by
  escaping a character.

- Good: paths with non-ASCII characters and spaces can be routed, and
  are written as they read.

- Good: an application's URL reconstruction and an ASGI framework's
  stripping of `root_path` work whatever the prefix or the path holds.

- Bad: a request whose path has an encoded slash inside a segment, such
  as an API taking `group%2Fproject` as one identifier, is refused, for
  an application and for an upstream. An opt-in for a route to an
  upstream, which receives the raw path, is left until one is needed.

- Bad: a path with a literal `%` cannot be written in the configuration.

- Bad: the edge's records and logs show a request's path in the
  canonical spelling, not the client's.

## More information

Issues 1188, 1189, 1190 and 1174; sections 4.5 and 4.7 and appendix D;
ADR 0078, whose rule that an encoded slash cannot move the boundary of
the stripped part this record replaces with a refusal. PEP 3333, RFC
3875 sections 4.1.5 and 4.1.13, and the ASGI HTTP and WebSocket
specification.
