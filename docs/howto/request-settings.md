# Settings for some requests

A project sets what its requests may do in its `[tool.muru]` table: the
largest body, the timeouts, compression. A `[[tool.muru.requests]]` rule
sets them for some of its requests, chosen by path, method, host or
client class:

```toml
[tool.muru]
entrypoint = "shop.wsgi:application"
max_body_size = "5MB"
timeouts = { request_deadline = "20s" }

[[tool.muru.requests]]
paths = ["/reports"]
timeouts = { request_deadline = "300s" }

[[tool.muru.requests]]
paths = ["/media/upload"]
match = { method = ["POST"] }
max_body_size = "2GB"
upload = "multipart"
```

A request under `/reports` has 300 seconds, a `POST` to `/media/upload`
may carry 2GB and is received by the edge, and every other request has
the release's 5MB and 20 seconds. In a `muru.toml` the table is
`[[requests]]`. Rules are part of the release, and apply under `muructl
run`, `muructl serve` and the daemon alike.

What a rule asks for is bounded by the operator's
[caps](timeouts.md#the-operators-caps): 100MB for a body and 10 minutes
for a deadline unless the operator sets others, so the 2GB here needs
`--max-body-size 2GB`, or a `limits` table that allows it.

## What a rule sets

| Key | Sets |
| --- | --- |
| `max_body_size` | the largest request body |
| `websocket_max_message_size` | the largest message a client may send on a [WebSocket](asgi.md#websockets) |
| `timeouts` | `queue_timeout`, `request_deadline`, `body_idle_timeout` and `response_idle_timeout`, as [timeouts](timeouts.md) describes |
| `upload`, `precheck`, `max_file_size`, `max_files`, `hash` | that the edge receives the body and stores its files, as [uploads](uploads.md) describes |
| `chunked_body` | whether a [body sent without a length](#bodies-sent-without-a-length) is refused or streamed to the application |
| `request_encoding` | whether a [body sent with a `Content-Encoding`](#bodies-sent-with-a-content-encoding) is refused, decoded or passed on as sent |
| `compression` | the [compression](compression.md) of the responses: `enabled`, `encodings`, `min_size`, `types`, `level` |
| `response_headers` | headers removed from, set on and added to the responses, as [headers](headers.md) describes |

A rule sets at least one of them. A key it leaves out is unchanged by
it.

## Bodies sent without a length

A request body sent without a `Content-Length`, chunked over HTTP/1.1
or with no length over HTTP/2, is answered 411 `length_required`, and
the application is not called. A rule with `chunked_body = "stream"`
has the application take such bodies:

```toml
[[tool.muru.requests]]
paths = ["/ingest"]
match = { method = ["POST"] }
chunked_body = "stream"
max_body_size = "50MB"
```

The body then reaches the application as it arrives, with no length:

- A WSGI application sees no `CONTENT_LENGTH` in the environ.
  `wsgi.input_terminated` is `True`, and `wsgi.input.read()` returns
  the body to its end.

- An ASGI application sees no `content-length` header in the scope, and
  reads `http.request` events until `more_body` is false.

`max_body_size` is counted as the body arrives, and a body over it is
answered 413. When the body stops before its end, a WSGI application's
read raises `OSError` and the request is answered 408 or 400, so a part
of a body is never taken for the whole.

A framework that reads only `CONTENT_LENGTH`, as Django does under
WSGI, sees an empty body without one, so leave such an application's
paths at the default. `chunked_body = "reject"` in a narrower rule
turns streaming off again for some of a wider rule's paths.

An [upload](uploads.md) rule receives a body without a length as any
other, and takes no `chunked_body`. Under the daemon an operator sets
the key on a route to an application, in place of the rules':

```toml
[[route]]
host = "site"
path = "/ingest"
app = "telemetry"
chunked_body = "stream"
```

## Bodies sent with a Content-Encoding

A request body sent with a `Content-Encoding`, a gzip compressed JSON
document for example, is answered 415 `unsupported_encoding` with
`Accept-Encoding: identity`, and the application is not called. A rule
sets `request_encoding` to take such bodies:

```toml
[[tool.muru.requests]]
paths = ["/api/events"]
match = { method = ["POST"] }
request_encoding = "decode"
max_body_size = "20MB"
```

| Value | A body with a `Content-Encoding` |
|---|---|
| `reject` | is answered 415. The default |
| `decode` | is decoded by Muru, and the application reads the decoded body |
| `pass` | reaches the application as it was sent, with its `Content-Encoding` and `Content-Length`, for the application to decode |

With `decode`, Muru decodes `gzip`, `zstd` and `br`. A body in another
coding, or in more than one, is answered 415 with
`Accept-Encoding: gzip, zstd, br`. The application receives the decoded
body with no length:

- The request has no `Content-Encoding` and no `Content-Length`, so a
  WSGI application sees neither `HTTP_CONTENT_ENCODING` nor
  `CONTENT_LENGTH` and reads `wsgi.input` to its end, and an ASGI
  application reads `http.request` events until `more_body` is false.
  `Content-MD5`, `Content-Digest` and `Repr-Digest` are removed with
  them, since they describe the body as sent.

- `muru.request_encoding` in the environ names the coding the body had,
  and `muru.received_length` is the length the client declared for the
  encoded body, when it declared one. An ASGI application finds
  `request_encoding` and `received_length` in
  `scope["extensions"]["muru"]`.

`max_body_size` bounds the body as sent and as decoded. A small body
that decodes to more than the limit is answered 413 once the limit is
reached, and the rest is never decoded. A body that cannot be decoded
is answered 400 `encoding_malformed`.

A client that sends an encoded body without a `Content-Length` is
answered 411 unless the request also has
[`chunked_body = "stream"`](#bodies-sent-without-a-length) or is an
upload.

An [upload](uploads.md#compressed-uploads) rule takes
`request_encoding` too. Under the daemon an operator sets the key on a
route to an application, in place of the rules'. A route to an
[upstream](upstreams.md) passes the body on as it was sent.

## Which requests a rule covers

`paths` lists path prefixes, matched on segment boundaries: `/reports`
covers `/reports` and `/reports/daily`, not `/reportsx`. A `*` stands
for exactly one segment, so `/api/*/export` covers `/api/v1/export` and
`/api/v2/export/csv`, and `/reports/*` covers `/reports/daily` and not
`/reports` itself. A `*` is a whole segment: `/files/*.pdf` and `/a/**`
are refused.

`exact = true` turns the prefix off, so the rule covers the paths
themselves and nothing under them:

```toml
[[tool.muru.requests]]
paths = ["/login"]
exact = true
max_body_size = "4KB"
```

`match` asks more of a request than its path, with the lists a
[worker group](worker-groups.md#match-lists) takes:

| List | The request's |
| --- | --- |
| `method` | method, compared in upper case |
| `host` | host: the name the request carries, or under the daemon the name of its [virtual host](virtual-hosts.md) |
| `client_class` | [client class](client-classes.md#where-classes-are-defined), which the project or the operator defines |

A request is covered when its path is under one of the rule's paths and
every list the rule gives names its method, host or class. A rule with
`match` and no `paths` covers every path.

The path is the one the release sees. Behind a route with
[`strip_prefix`](virtual-hosts.md#an-application-under-a-sub-path) it is
the path with the prefix taken off, and a rule for a
[mount](mounts.md) names the mount's whole path, such as `/files` for
the mount at `/files`.

## Which rule wins

Several rules may cover one request. They are ranked, the first of
these deciding:

1. a rule with more `match` lists comes before one with fewer;
2. the path with more segments comes before the shorter, a rule without
   `paths` counting as `/`;
3. between paths of a length, read from the left, a literal segment
   comes before a `*`.

The request takes each key from the first rule in rank that covers it
and sets the key, and then from the release:

```toml
[[tool.muru.requests]]
paths = ["/api"]
max_body_size = "1MB"
timeouts = { request_deadline = "30s" }

[[tool.muru.requests]]
paths = ["/api/imports"]
max_body_size = "200MB"
```

A request for `/api/imports/csv` may carry 200MB, from the longer path,
and has 30 seconds, from the only rule that sets a deadline.

`max_body_size`, `websocket_max_message_size` and the keys of `timeouts`
and of `compression` are taken one at a time.
The upload keys go together, from the first rule that covers the
request and sets `upload`, and `response_headers` is one table, from the
first rule that has it.

Two rules that ask the same of the same path are refused, since nothing
could order them: their keys go in one rule.

## Rules and the operator's settings

The operator has settings of the same kinds. For a request:

- `max_body_size`, `websocket_max_message_size` and each timeout is the
  rule's, then the release's,
  then the default, lowered to the operator's
  [caps](timeouts.md#the-operators-caps): the `limits` of the route, the
  application and the virtual host, and the daemon's `[limits]`, or the
  options of `muructl run` and `muructl serve`;
- a route with `upload` replaces the upload keys of the rules;
- each `compression` key is the route's where the route sets it, then
  the rule's, then the host's, then the daemon's;
- the rule's `response_headers` are applied first, then the host's and
  the route's, so the route has the last word on a header both name.

A rule's `compression` and `response_headers` also apply to the
project's own [static files](static-files.md).

## Examples

### An upload endpoint

```toml
[[tool.muru.requests]]
paths = ["/media/upload"]
exact = true
match = { method = ["POST"] }
upload = "multipart"
precheck = true
max_body_size = "2GB"
max_file_size = "1GB"
timeouts = { body_idle_timeout = "120s" }
```

The edge asks the application first, receives the form, stores each
file and hands the request over with references to them. A `GET` of the
same path is an ordinary request.

### Slow reports

```toml
[[tool.muru.requests]]
paths = ["/reports", "/api/*/export"]
timeouts = { request_deadline = "300s" }

[tool.muru.groups.reports]
paths = ["/reports", "/api/*/export"]
processes = 2
timeouts = { soft_timeout = "240s", hard_timeout = "310s" }
```

The rule gives the requests their time, and the group, with the same
paths, gives them workers of their own with worker timeouts to match.

### A stream

```toml
[[tool.muru.requests]]
paths = ["/events"]
timeouts = { request_deadline = "10m", response_idle_timeout = "5m" }
compression = { enabled = false }
response_headers = { set = { Cache-Control = "no-store" } }
```

### Crawlers

```toml
[[tool.muru.client_class]]
name = "ai-crawler"
user_agent = ["GPTBot", "ClaudeBot"]

[[tool.muru.requests]]
match = { client_class = ["ai-crawler"] }
timeouts = { request_deadline = "10s" }
response_headers = { set = { X-Robots-Tag = "noindex" } }

[tool.muru.groups.crawlers]
match = { client_class = ["ai-crawler"] }
processes = 1
```

The rule bounds every request of the class, whatever its path, ahead of
the rules for paths alone, and the group gives the class one worker.

## What is in force

`muructl run --print-config` and `muructl serve --print-config` list
each rule with what it sets, and then the caps:

```text
# requests /media/upload exact method POST: max_body_size 2GB, upload multipart, precheck, max_file_size 1GB.
# requests /reports /api/*/export: request_deadline 300s.
# requests client_class ai-crawler: request_deadline 10s, response_headers X-Robots-Tag.
# client class ai-crawler: matches user_agent (the project).
# The caps on what the application asks for a request: max_body_size 100MB (default), queue_timeout 30s (default), request_deadline 600s (default), body_idle_timeout 300s (default), response_idle_timeout 300s (default).
# /media/upload exact method POST asks for max_body_size 2GB; lowered to the cap of 100MB (raise it with --max-body-size, or max_body_size in [run.limits] of muru.local.toml).
```

Under the daemon, `muructl deployment show --effective` lists each
rule's limits beside the release's and the routes':

```text
#   shop@r7: max_body_size = 5MB (the release)
#   shop@r7 requests /reports: timeouts.request_deadline = 300s (the requests rule)
```

A limit a rule asks for that a cap lowers is [reported at the
start](timeouts.md#when-a-cap-lowers-what-was-asked) with the cap and
what raises it.

A rule that cannot be used is refused when the project is read, by
`muructl run`, `muructl serve` and `muructl deploy`, with the rule's
paths in the message.

Under `muructl run` a change to the rules takes effect at the reload
that follows it.
