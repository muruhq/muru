# WSGI environ

Muru builds the environ in Rust from the request the edge received. The
standard keys follow PEP 3333; this page lists how Muru fills them and what
it adds.

## Standard keys

| Key | Value |
| --- | --- |
| `REQUEST_METHOD`, `QUERY_STRING` | From the request line |
| `SCRIPT_NAME`, `PATH_INFO` | The request's path in two parts, percent-decoded, its bytes as a Latin-1 string. `SCRIPT_NAME` is the prefix a [trusted proxy](../howto/behind-a-proxy.md) stripped, then the part the route strips ([`strip_prefix`](../howto/virtual-hosts.md#an-application-under-a-sub-path)), then the [mount's](../howto/mounts.md) path, empty when there is none of them, and never ends with a slash. `PATH_INFO` is the rest, empty for a request to `SCRIPT_NAME` itself |
| `SERVER_PROTOCOL` | `HTTP/1.0`, `HTTP/1.1` or `HTTP/2.0`, the client's protocol |
| `SERVER_NAME`, `SERVER_PORT` | The name of the [virtual host](../howto/virtual-hosts.md) the request matched, or the listener's address when none did, and the listener's port, or the port a [trusted proxy](../howto/behind-a-proxy.md) forwarded. On a Unix socket listener, a [named tunnel's](../howto/named-tunnel.md) included, which has no address or port, the name when no virtual host matched is the request's host without its port (`localhost` when the request names none), and the port when none was forwarded is the default one of the request's scheme: `443` for `https`, `80` for `http` |
| `SERVER_SOFTWARE` | `muru/` and the version, such as `muru/1.0.0`, as `muru.__version__` gives it |
| `REMOTE_ADDR`, `REMOTE_PORT` | The client's address and port |
| `CONTENT_TYPE`, `CONTENT_LENGTH` | From the headers. A body sent without `Content-Length` (chunked) reaches the application only where a rule sets [`chunked_body = "stream"`](../howto/request-settings.md#bodies-sent-without-a-length), and then there is no `CONTENT_LENGTH` |
| `HTTP_*` | Every other header, upper-cased with dashes as underscores. Hop-by-hop headers (`Connection`, `Transfer-Encoding`, `Upgrade` and the others) never appear, and neither does a header whose name contains an underscore, since it could masquerade as another header's key |
| `HTTPS` | `on` over HTTPS, absent otherwise |
| `wsgi.version` | `(1, 0)` |
| `wsgi.url_scheme` | `http` or `https` |
| `wsgi.input` | A Rust-backed stream: `read`, `readline`, `readlines` and iteration return an empty value at the end of the body and never block past it. When the body stopped before its end (the client went away or stopped sending, or the body was malformed or over the limit) they raise `OSError` |
| `wsgi.input_terminated` | Always `True`: the body is framed, so reading to the end is safe without `CONTENT_LENGTH` |
| `wsgi.errors` | Writes to the worker's standard error, which the terminal shows tagged with the worker |
| `wsgi.multithread` | `True` when the worker has more than one application thread |
| `wsgi.multiprocess` | `True`, except for a single-process `muructl run`, where it is `False` |
| `wsgi.run_once` | `False` |
| `wsgi.file_wrapper` | `muru._native.FileWrapper`: returned as the iterable itself with a regular file behind it, a duplicate of the descriptor goes to the edge, which sends the range from the file's position (the [file hints](../howto/file-hints.md) page); otherwise it iterates the file in blocks. `close()` closes the file |

## Keys Muru adds

| Key | Value |
| --- | --- |
| `muru.wsgi_to_asgi` | The [handoff](../howto/handoff.md) object: `scope`, `is_websocket`, `handoff(app)` and `handed_off`. Its `handoff()` raises `muru.HandoffNotEnabled` unless the mount has `handoff = "asgi"` |
| `muru.asgi_state` | Only on a request an ASGI application [handed over](../howto/handoff.md#from-asgi-to-wsgi): the scope's `state` |
| `muru.request_id` | The request id, a 26-character ULID. The same value is in the `X-Request-ID` response header, the access log line and the error page |
| `muru.request_encoding`, `muru.encoded_length` | Present when Muru [decoded the body](../howto/request-settings.md#bodies-sent-with-a-content-encoding): the coding it was sent in (`gzip`, `zstd` or `br`), and the `Content-Length` the client declared for the encoded body, an integer, when it declared one. The request then has no `HTTP_CONTENT_ENCODING` and no `CONTENT_LENGTH` |
| `muru.max_body_size` | The body limit in force for the request, in bytes: what the application asks as `max_body_size`, else 10MB, under the operator's [caps](../howto/timeouts.md#the-operators-caps) |
| `muru.uploads` | Present only on an [upload route](../howto/uploads.md) whose request brought files: their descriptions, which `muru.uploads.files(environ)` turns into upload objects |
| `muru.client_class` | The request's [client class](../howto/client-classes.md), `default` when no rule matched |
| `muru.site_mode` | Present only when the route has a [site mode](../howto/client-classes.md#method-restrictions-and-site-modes), such as `read-only` |
| `muru.request_deadline` | When the edge gives up on the request and answers 504 `deadline`, in seconds since the epoch, as `time.time()` counts them; see [timeouts](../howto/timeouts.md) |
| `muru.upload_precheck` | `True` on an upload route's precheck, the request's headers sent before its body; absent otherwise |
| `muru.proxy_addr` | Present only when a trusted proxy forwarded the request (see [behind a proxy](../howto/behind-a-proxy.md)): the address of the proxy that connected, or for a proxy on a Unix socket listener the listener's name, `unix:` and the socket's path, while `REMOTE_ADDR` is the client it forwarded |
| `muru.subrequest` | Present only on a request the edge made for itself: `"redirect"` for an [internal redirect](../howto/internal-redirects.md), `"error_page"` when the edge asks for an [error page](../howto/error-pages.md), `"auth_check"` for an [authentication sub-request](../howto/auth-subrequests.md). `muru.is_subrequest(environ)` reads it |
| `muru.rewritten_by` | Present only on a client's request that a [rewrite rule](../howto/rewrite-rules.md) sent to this path: `"route"` for a rule of a route, `"project"` for a rule of the release, and `"project"` when a rule of each applied |
| `muru.original_method`, `muru.original_path`, `muru.original_query`, `muru.original_host` | Present with `muru.subrequest` or `muru.rewritten_by`: the method, path, query string and host of the request as the client sent it. The path is decoded as `PATH_INFO` is, with no mount point taken off, and the query string is empty when there was none |
| `muru.original_status` | Present only when the edge asked the application for an error page: the error's status, an integer |
| `muru.error_reason` | Present only when the edge asked the application for an [error page](../howto/error-pages.md): the error's reason, for example `app_error` |
| `muru.tls` | Present over HTTPS only: a dictionary with `version` (`TLSv1.3` or `TLSv1.2`), `cipher` (the negotiated suite, for example `TLS13_AES_256_GCM_SHA384`), `server_name` (the name the client asked for, empty when it connected by address) `alpn` (`h2`, `http/1.1`, or empty when the client offered none) and `ja4` (the JA4 fingerprint of the client's TLS ClientHello, empty when it could not be read) |

## Rules worth knowing

- **One request, one context.** Each request runs in a copy of its
  thread's `contextvars` context, so a context variable set during one
  request is not visible to the next request on the same thread.
  Thread-locals do persist, because the application threads live for the
  whole worker: a `threading.local` database connection set up by one
  request is there for later requests on that thread.

- **start_response is checked.** A status that is not three digits, a
  space and a reason, headers that are not a list of `(str, str)` tuples,
  names or values with control characters, or a second call without
  `exc_info` all raise (`ValueError` for a bad value, `TypeError` for a
  wrong type). The reason phrase reaches HTTP/1.1 clients.

- **Content-Length is enforced.** Output beyond a declared length is
  dropped; a body that ends short of it fails the response and closes the
  connection, with a line in the log.

- **100 Continue is the edge's job.** A client that sends
  `Expect: 100-continue` gets the interim response when your code first
  reads `wsgi.input`, or at once when the body was buffered. Over HTTP/2 the
  interim response is not sent.

- **Exceptions are a 500, never a dead worker.** This includes
  `SystemExit` and `KeyboardInterrupt` raised by application code.
