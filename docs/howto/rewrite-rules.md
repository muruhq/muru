# Rewrite rules

A rewrite rule takes a request for one path and serves it as another, or
answers it with a redirect to another. The rules are configuration, and
the edge applies them before any handler runs: a rewritten request keeps
its method, its headers and its body.

A project writes the rules of its own URLs in `[[tool.muru.rewrite]]`:

```toml
[tool.muru]
entrypoint = "blog.wsgi:application"

[[tool.muru.rewrite]]
from = "/p/{id}"
to = "/posts/{id}"

[[tool.muru.rewrite]]
from = "/blog/{rest...}"
to = "/news/{rest...}"
redirect = "permanent"
```

A request for `/p/7` is served as `/posts/7`, and a request for
`/blog/2026/launch` is answered 308 with `Location: /news/2026/launch`.
In a `muru.toml` the table is `[[rewrite]]`. The rules are part of the
release, and apply under `muructl run`, `muructl serve` and the daemon
alike. An operator writes rules for a route in the daemon's
configuration, which [a route's rules](#a-routes-rules) describes.

## A rule

| Key | Values | Default | Meaning |
| --- | --- | --- | --- |
| `from` | a template | required | The path the rule is for: the whole path, never a leading part of it |
| `to` | a template; for a redirect also an `http` or `https` URL | required | Where the request goes |
| `query` | `keep`, `drop`, `merge` | `keep` | What becomes of the client's query string |
| `redirect` | `temporary`, `permanent` | none | Answer a redirect to `to`; without it the request is served as `to` |
| `method` | `keep`, `get` | `keep` | For a redirect: whether the client repeats its method and body |

The rules are one list in the order written. The first rule whose `from`
matches the path is used and the rest are not looked at, so a rule for
one path goes ahead of a wider rule that would cover it. The path a rule
gives is not matched against the list again.

## Templates

In a template `{name}` is exactly one segment of the path, `{name...}`
is the rest of the path, which may be several segments or none, and
everything else is literal:

| `from` | Matches | Does not match |
| --- | --- | --- |
| `/p/{id}` | `/p/7` | `/p`, `/p/7/edit` |
| `/app/{rest...}` | `/app/`, `/app/a`, `/app/a/b` | `/app`, `/apple` |
| `/{lang}/docs/{page...}` | `/en/docs/install/linux` | `/docs/install` |

In `from` a capture is a whole segment, and `{name...}` can only be the
last one. A template is written as text, with no percent-encoding, and
`from` has no query string. `to` uses the names `from` captures, a
`{name...}` only where `from` has it as `{name...}`, and may put a
capture beside other text, as in `/posts/{id}.html`. A capture goes
into `to` as the client spelled it. Segments are
those of the path the router matched, so an encoded character cannot
move a boundary between them. There are no regular expressions and no
conversions of a capture.

## The query string

With `query = "keep"` the client's query string goes with the request
to the new path, and with `"drop"` it is left behind. A `to` can carry a
query string of its own, which may use captures, and then the rule says
what becomes of the client's: `"merge"` adds the client's after the
rule's, and `"drop"` leaves the rule's alone.

```toml
[[tool.muru.rewrite]]
from = "/find/{term}"
to = "/search?q={term}"
query = "merge"
```

`/find/tea?page=2` is served as `/search?q=tea&page=2`.

## A rewrite

A rule without `redirect` sends the request on to `to`:

- The method, the headers and the body are the client's. The body has
  not been read, and it goes to wherever the request lands.
- The settings for the request's body are those of the path it lands
  on: `max_body_size`, `chunked_body`, `request_encoding` and the
  upload keys of the [requests rules](request-settings.md) that cover
  that path.
- A project's rule can send a request to any path of the release: one
  of its [mounts](mounts.md), a mount marked `internal = true`
  included, or one of its [static entries](static-files.md).

```toml
[[tool.muru.static]]
path = "/assets"
dir = "dist"

[[tool.muru.rewrite]]
from = "/app/{rest...}"
to = "/assets/index.html"
query = "drop"
```

Every path under `/app/` is answered with the one file.

The application is told that the request was rewritten and what the
client asked for. For `POST /p/7?draft=1` sent to `blog.example.com`:

```
REQUEST_METHOD        POST
SCRIPT_NAME
PATH_INFO             /posts/7
QUERY_STRING          draft=1
muru.rewritten_by     project
muru.original_method  POST
muru.original_path    /p/7
muru.original_query   draft=1
muru.original_host    blog.example.com
```

`muru.rewritten_by` is `project` for a rule of the release and `route`
for a rule of a route; when a rule of each applied it is `project`. An
ASGI application reads the same keys, without the `muru.` prefix, in
`scope["extensions"]["muru"]`. The request is the client's own:
`muru.subrequest` is absent and `muru.is_subrequest()` is false.

URLs the application builds are for the path it was given, `/posts/7`
here. An application that wants the client's path in its links reads
`muru.original_path`.

## A redirect

A rule with `redirect` answers the request itself, and the application
is not called. `redirect` and `method` together give the status:

| | `method = "keep"` | `method = "get"` |
| --- | --- | --- |
| `redirect = "temporary"` | 307 | 302 |
| `redirect = "permanent"` | 308 | 301 |

With `method = "keep"` the client sends the same method and body again
to the new location. With `method = "get"` a client that sent a `POST`
asks for the new location with a `GET`.

```toml
[[tool.muru.rewrite]]
from = "/checkout/old"
to = "/checkout"
redirect = "temporary"
method = "get"
query = "drop"
```

A browser keeps a permanent redirect for a long time and stops asking
for the old path, so a rule is temporary until it says `permanent`.

A path in `to` is a path of the release: the `Location` header has in
front of it whatever the release is mounted under, a route's
`strip_prefix` and a trusted proxy's prefix, so the redirect goes with
the application when it is moved. A URL in `to` is sent as written. A
redirect to a URL with `method = "keep"` has the client send its body
to that other server.

The request's body is not read. The [response header
rules](headers.md) of the host and the route apply to the redirect, so
one of them can set a `Cache-Control` for it.

## A route's rules

Under the daemon a route takes `rewrite`, one rule or a list of them,
with the same keys:

```toml
[[route]]
host = "shop"
path = "/catalogue"
app = "shop"
rewrite = { from = "/catalogue/{rest...}", to = "/products/{rest...}" }

[[route]]
host = "shop"
path = "/legacy"
static = "/srv/shop/legacy"
rewrite = [
    { from = "/legacy/prices", to = "/products/prices", redirect = "permanent" },
    { from = "/legacy/{rest...}", to = "https://old.example.com/{rest...}", redirect = "temporary" },
]
```

- A route's rules match the path the client sent, and `to` is a path of
  the route's host as a client would ask for it.
- A rewritten request is routed again as a request for the new path.
  Everything a route sets is then the setting of the route the request
  lands on: its `strip_prefix`, `auth`, rate limits, `limits`,
  `response_headers` and `compression`.
- The request reaches a route marked `internal = true`, which a client
  asking for that path does not.
- The rules of the route it lands on are not applied to it.

When a route's rule and a release's rule both apply to a request, the
route's is applied first, to the client's path, and the release's is
then applied to the path the release sees.

`muructl apply` refuses a rule it cannot read, with the route and the
reason.

## What rules are not applied to

Rules apply to a request as the client sent it. The target of an
[internal redirect](internal-redirects.md), the path of an [error
page](error-pages.md) handler and the path of an [authentication
sub-request](auth-subrequests.md) are used as written.

A rewrite to a path that nothing serves is answered 404, as a client's
request for that path is.

## Detours

A [detour](detours.md)'s paths are matched against the path after the
serving release's rules have rewritten it: a detour of `/posts` receives
a request for `/p/7` that a rule serves as `/posts/7`.

## Seeing what happened

The access log writes one entry for the request, with the client's
target and the rule that was used:

```
200 POST /p/7?draft=1 305B 1.1ms queue=0.0ms app=0.8ms rewrites="project /p/{id} -> /posts/7" worker=0
```

The JSON record has the same as a `rewrites` list, present when a rule
was used. Each item is the level, `route` or `project`, the rule's
`from`, and the path the rule gave.

`muructl run --print-config` and `muructl serve --print-config` list a
project's rules in order:

```
rewrite /p/{id} is served as /posts/{id}.
rewrite /blog/{rest...} redirects 308 to /news/{rest...}.
```
