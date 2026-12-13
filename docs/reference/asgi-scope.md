# ASGI scope

Muru builds the scope in Rust from the request the edge received. The
standard keys follow ASGI 3.0 (`spec_version` 2.4); this page lists how
Muru fills them and what it adds.

## Standard keys

| Key | Value |
| --- | --- |
| `type` | `http`, or `websocket` for an upgrade |
| `asgi` | `{"version": "3.0", "spec_version": "2.4"}` |
| `http_version` | `1.0`, `1.1` or `2`, the client's protocol |
| `method` | The request method (`http` scopes only) |
| `scheme` | `http` or `https`; `ws` or `wss` on a `websocket` scope |
| `path` | The request path, percent-decoded and then decoded as UTF-8, including `root_path`. Bytes that are not UTF-8 become U+FFFD |
| `raw_path` | The path as the client spelled it, bytes, still encoded. Behind a [trusted proxy](../howto/behind-a-proxy.md) that stripped a prefix, the prefix is in front of it as the proxy sent it, so `raw_path` decodes to `path` |
| `query_string` | The query string, bytes, still encoded |
| `root_path` | The prefix a [trusted proxy](../howto/behind-a-proxy.md) stripped, then the part the route strips ([`strip_prefix`](../howto/virtual-hosts.md#an-application-under-a-sub-path)), then the [mount's](../howto/mounts.md) path, decoded as `path` is, which begins with it. Empty when there is none of them |
| `headers` | A list of `(name, value)` byte pairs, names lower case, in the order received. Hop-by-hop headers never appear. A body sent without `Content-Length` (chunked) reaches the application only where a rule sets [`chunked_body = "stream"`](../howto/request-settings.md#bodies-sent-without-a-length), and then there is no `content-length` pair |
| `client` | `(address, port)` of the client |
| `server` | `(name, port)`: the name of the [virtual host](../howto/virtual-hosts.md) the request matched, or the listener's address when none did, and the listener's port, or the port a [trusted proxy](../howto/behind-a-proxy.md) forwarded. On a Unix socket listener, a [named tunnel's](../howto/named-tunnel.md) included, which has no address or port, the name when no virtual host matched is the request's host without its port (`localhost` when the request names none), and the port when none was forwarded is the default one of the request's scheme: `443` for `https`, `80` for `http` |
| `state` | A copy, per request, of the dictionary the application filled during lifespan startup |
| `subprotocols` | On a `websocket` scope: the subprotocols the client offered, in order |

## Muru's keys

Everything Muru adds is under `scope["extensions"]["muru"]`, with the same
names as the `muru.*` keys of the [WSGI environ](wsgi-environ.md):

| Key | Value |
| --- | --- |
| `request_id` | The request identifier, also in `X-Request-ID` and the access log |
| `asgi_to_wsgi` | On `http` scopes: the [handoff](../howto/handoff.md#from-asgi-to-wsgi) object, with `handoff(app)` and `handed_off`. Its `handoff()` raises `muru.HandoffNotEnabled` unless the mount has `handoff = "wsgi"` |
| `max_body_size` | The body size limit in force, in bytes |
| `request_encoding`, `encoded_length` | Present when Muru [decoded the body](../howto/request-settings.md#bodies-sent-with-a-content-encoding): the coding it was sent in (`gzip`, `zstd` or `br`), and the `content-length` the client declared for the encoded body, when it declared one. The headers then have no `content-encoding` and no `content-length` pair |
| `uploads` | Only on an [upload route](../howto/uploads.md) whose request brought files: their descriptions, which `muru.uploads.files(scope)` turns into upload objects |
| `request_deadline` | When the edge gives up on the request and answers 504 `deadline`, in seconds since the epoch, as `time.time()` counts them; see [timeouts](../howto/timeouts.md) |
| `client_class` | The request's [client class](../howto/client-classes.md), `default` when no rule matched |
| `site_mode` | Only when the route has a [site mode](../howto/client-classes.md#method-restrictions-and-site-modes), such as `read-only` |
| `upload_precheck` | `True` on an upload route's precheck, the request's headers sent before its body |
| `tls` | Over HTTPS only: a dictionary with `version`, `cipher`, `server_name`, `alpn` and `ja4` |
| `proxy_addr` | Only when a trusted proxy forwarded the request: the address of the proxy that connected, or for a proxy on a Unix socket listener the listener's name, `unix:` and the socket's path, while `client` is the client it forwarded |
| `subrequest` | Only on a request the edge made for itself: `"redirect"` for an [internal redirect](../howto/internal-redirects.md), `"error_page"` when the edge asks for an [error page](../howto/error-pages.md), `"auth_check"` for an [authentication sub-request](../howto/auth-subrequests.md); `muru.is_subrequest(scope)` reads it |
| `rewritten_by` | Only on a client's request that a [rewrite rule](../howto/rewrite-rules.md) sent to this path: `"route"` for a rule of a route, `"project"` for a rule of the release, and `"project"` when a rule of each applied |
| `original_method`, `original_path`, `original_query`, `original_host` | With `subrequest` or `rewritten_by`: the method, path, query string and host of the request as the client sent it, the path decoded as the scope's `path` is |
| `original_status`, `error_reason` | Only when the edge asked the application for an error page: the error's status, an integer, and its reason |

A `websocket` scope also advertises `websocket.http.response`, so the
application may decline the handshake with a response of its own. On
`http` scopes `http.response.pathsend` and `http.response.zerocopysend`
are advertised: the file named, or the open file with its `offset`,
`count` and `more_body`, is sent by the edge from a duplicate of the
descriptor (the [file hints](../howto/file-hints.md) page). Sending
`http.response.trailers` raises `RuntimeError`, as it would under any
server that does not announce it.

## Messages

`receive()` returns `http.request` messages with `body` (bytes) and
`more_body`, then `http.disconnect` once the client has gone or the
response is complete. `send()` takes `http.response.start` with `status`
and `headers` (an iterable of `(name, value)` byte pairs, with the same
rules as WSGI headers: no spaces or control characters in names, no CR or
LF in values, a numeric `Content-Length`), and `http.response.body` with
`body` and `more_body`.

On a `websocket` scope, `receive()` returns `websocket.connect`, then
`websocket.receive` messages with `text` or `bytes`, then
`websocket.disconnect` with the close `code` and `reason`. `send()` takes
`websocket.accept` (`subprotocol`, `headers`), `websocket.send` (`text` or
`bytes`), `websocket.close` (`code`, `reason`) and, before accepting,
`websocket.http.response.start` and `websocket.http.response.body`.
