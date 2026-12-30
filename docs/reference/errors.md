# Error responses

When Muru itself answers a request, rather than your application, the
response has a status and a reason. The reason names the cause more
precisely than the status, appears in the access log line as
`reason=...`, and is stable, so scripts and alerts can match on it.

## Statuses and reasons

| Status | Reason | When |
| --- | --- | --- |
| 400 | `bad_path` | The request's path has an encoded slash (`%2F`), a backslash, an encoded NUL (`%00`) or a `%` that begins no escape (see [how paths are written and matched](../howto/virtual-hosts.md#how-paths-are-written-and-matched)) |
| 400 | `malformed` | The request body could not be read: a broken chunked encoding, or the connection failed mid-body. The application's read of the body raises `OSError` |
| 400 | `upload_malformed` | An [upload route](../howto/uploads.md) received a multipart form it could not parse |
| 401, 403, 3xx | `auth_denied` | The route's [authentication handler](../howto/auth-subrequests.md) refused or redirected the request; the response is the handler's own, unless a page for `401:auth_denied` or `403:auth_denied` is configured |
| 404 | `no_route` | The virtual host has no route for the path, or an internal redirect named a route that does not list the redirecting application in `accept_redirects_from` (see the [internal redirects guide](../howto/internal-redirects.md)) |
| 404 | `not_found` | A [static route](../howto/static-files.md) has no file for the path and nothing to fall back to |
| 404 | `no_application` | The request named `localhost`, a name under it or a loopback address, and each application the daemon serves is at its own [automatic name](../howto/virtual-hosts.md#automatic-names); the page lists their addresses |
| 404 | `sendfile_missing` | The file an application named in a [file hint](../howto/file-hints.md#by-path) is not there |
| 404 | `internal_only` | The route or mount is reachable only through an internal redirect (see the [internal redirects guide](../howto/internal-redirects.md)) |
| 400 | `encoding_malformed` | The request body could not be decoded from its `Content-Encoding`, on a path whose rule has Muru [decode it](../howto/request-settings.md#bodies-sent-with-a-content-encoding) |
| 408 | `client_timeout` | The client paused for longer than the body idle timeout while sending a body |
| 411 | `length_required` | The request body was sent without a `Content-Length`, chunked, and no [requests rule](../howto/request-settings.md#bodies-sent-without-a-length) or route has the application take such a body |
| 413 | `body_too_large` | The declared or actual body is over the limit in force; the page names the limit and the setting. Declared lengths are refused before the body is read. On an upload route, also a form whose fields other than files hold more than 10MB |
| 405 | `method_not_allowed` | The route refuses the method with `answer = 'method_not_allowed'`; `Allow` names the methods left (see the [client classes guide](../howto/client-classes.md#method-restrictions-and-site-modes)) |
| 413 | `upload_too_large`, `too_many_files` | A file of an [upload](../howto/uploads.md) is over the route's `max_file_size`, or the form has more files than its `max_files` |
| 415 | `unsupported_encoding` | The request body has a `Content-Encoding`, and no [requests rule](../howto/request-settings.md#bodies-sent-with-a-content-encoding) or route has the application take such a body, or the rule decodes and the coding is not one of `gzip`, `zstd` and `br`. `Accept-Encoding` names what is taken |
| 421 | `misdirected` | No [virtual host](../howto/virtual-hosts.md) answers to the request's name on the listener it arrived on |
| 421 | `no_host` | Several applications serve and no [host](../howto/virtual-hosts.md) is declared to choose between them. |
| 429 | `rate_limited` | A [rate limit](../howto/client-classes.md) of the host or route refused the request, with `Retry-After`, and the RateLimit fields when the limit sends them |
| 500 | `app_error` | The application raised, or called `start_response` with `exc_info` after output had started. Development mode includes the traceback |
| 500 | `sendfile_refused` | The application named a file in a [file hint](../howto/file-hints.md#by-path) outside the mount's `sendfile_roots` |
| 500 | `bad_redirect` | The application redirected internally to a target whose path a request's could not be, as for `bad_path` |
| 500 | `redirect_loop` | The application redirected internally more than 5 times for one request |
| 502 | `upstream_failed` | No address of the [HTTP upstream](../howto/upstreams.md) could be reached, or the one that took the request did not answer it, or a WebSocket upgrade was asked of an HTTP/2 upstream |
| 502 | `worker_crashed` | The worker's connection ended before a response head, or it sent something invalid |
| 502 | `worker_unavailable` | The worker chosen closed its connection before reading the request, as a worker that is stopping does, and so did the worker the request was sent to next; a request one worker never read goes to another before this is answered. A request whose body is sent to the worker as it arrives goes again only while the part already sent is no more than 1 MiB, so one with a longer body is answered this way at once |
| 503 | `auth_unavailable` | The route's [authentication handler](../howto/auth-subrequests.md) could not decide: it failed, answered something other than 2xx, 3xx, 401 or 403, redirected internally, or did not answer within its timeout |
| 503 | `maintenance` | The application is in maintenance mode (`muructl maintenance on`) and nothing exempted the request; `Retry-After` is the release's `retry_after`, 60 s by default (see the [error pages guide](../howto/error-pages.md)) |
| 503 | `read_only` | The route refuses the method while its site is read-only (see the [client classes guide](../howto/client-classes.md#method-restrictions-and-site-modes)) |
| 503 | `no_workers` | No worker is available at all, or the worker the request was given did not answer when a connection was opened to it, with `Retry-After: 1` |
| 503 | `queue_full` | Every worker was busy and [as many requests as may wait](../howto/timeouts.md#how-many-requests-may-wait) for one did already, so the request was refused at once, with `Retry-After: 1` |
| 503 | `queue_timeout` | Every worker was busy for longer than the queue timeout, with `Retry-After: 1` |
| 503 | `queue_too_slow` | [The workers were behind](../howto/timeouts.md#when-the-workers-are-behind): the request would not have been reached in the time it may wait and was refused at once, or was not reached in the shorter time they leave it, with `Retry-After: 1` |
| 503 | `cold_start_timeout` | The request's group had no worker, because it was [scaled to zero](../howto/scaling.md#scale-to-zero), its host was starting or its workers were on their way, and none started within the queue timeout, with `Retry-After: 1` |
| 503 | `upstream_starting` | Every instance of a [managed server](../howto/managed-servers.md) was starting again and too many requests were already waiting for one to answer, with `Retry-After: 1` |
| 503 | `upstream_down` | Every instance of a [managed server](../howto/managed-servers.md) had exited and none was going to be started again, until one is restarted by hand |
| 503 | `mount_not_loaded` | The worker the request reached does not serve the request's mount, which a [worker group's `mounts` list](../howto/worker-groups.md#mounts-a-group-serves) left out |
| 504 | `deadline` | The application or upstream did not produce a response head within the request deadline |
| 504 | `soft_timeout` | The request ran past the soft timeout and was interrupted in the worker before it produced a response head; development mode includes the traceback of where it was (see the [timeouts guide](../howto/timeouts.md)) |
| 504 | `hard_timeout` | The request ran past the hard timeout, so its worker is being replaced; the request is answered when the worker is condemned, since it cannot finish (see the [timeouts guide](../howto/timeouts.md)) |
| 502 | `worker_stalled` | The worker's event loop or interpreter stalled past the loop stall or GIL stall timeout, or the worker stopped reporting for that long, so it is being replaced and every request it held is answered now (see the [timeouts guide](../howto/timeouts.md)) |
| 507 | `upload_spool_full` | Storing an [upload](../howto/uploads.md) would take its application past the route's `spool_quota`, or every application past the daemon's, or the spool's disk is full |
| 499 | `client_gone` | The client closed its connection before the response began. No response is sent: the status is for the [access log](../howto/logging.md#clients-that-leave-before-the-response) and the metrics |
| any | `error_override` | The application's own response had a status that `error_override` lists, and the edge replaced it with the error page; the status is the application's |

The HTTP parser answers a few things itself, before a request exists: a
request head over the size limit, too many headers, an invalid request
line or conflicting length headers get a `400` or `431` from the parser
and the connection is closed. Those carry no reason and no request id.
Nor does the answer to a connection over the listener's
[connection limit](../howto/connections.md): a `503` with
`Retry-After: 1` and `reason: edge_overloaded` in its plain text body,
before the connection is closed, on a listener without TLS.

## The page

A custom page configured for the status, or the status and reason,
replaces the body described here; the [error pages
guide](../howto/error-pages.md) covers those. Otherwise the body is
negotiated from the `Accept` header:

- `text/html` gets a small HTML page with the status, the description, the
  request id and, in development mode, the traceback;
- `application/json` or `application/problem+json` gets a problem
  document (RFC 9457) with `Content-Type: application/problem+json`;
- anything else gets plain text with the same fields.

Every error response has `Cache-Control: no-store`, a `Content-Length`,
the `X-Request-ID` header, and `Retry-After` when the table above says so.
A `413` on HTTP/1.1 also closes the connection, since the client may still
be sending.

The problem document looks like this; `traceback` is present only in
development mode:

```json
{
  "type": "about:blank",
  "title": "Internal Server Error",
  "status": 500,
  "detail": "The application raised RuntimeError: deliberate failure.",
  "reason": "app_error",
  "request_id": "01M5P6WZC1740HFT2N80MAV4YV",
  "traceback": "Traceback (most recent call last):\n  ..."
}
```

## Values of a template page

A custom page given as a `template` is rendered with these values, by
name. The [error pages guide](../howto/error-pages.md#templates) shows
how a template is written.

| Name | Value |
| --- | --- |
| `status` | The status, a number, such as `503` |
| `title` | The status's standard phrase, such as `Service Unavailable` |
| `reason` | The reason, from the table above, such as `maintenance` |
| `description` | One sentence saying what happened, as the built-in page has it |
| `request_id` | The request id |
| `retry_after` | The seconds of the response's `Retry-After`, a number; none when the response has no `Retry-After` |
| `host` | The host the client asked for, without a port |
| `path` | The path the client asked for |
| `method` | The request's method, such as `GET` |
| `scheme` | `http` or `https` |
| `query` | The query string without its question mark; empty when the request has none |
| `url` | The address the client asked for: the scheme, the host with its port when the client sent one, the path, and the query when there is one |
| `app` | The application's name; none when the error came before an application was chosen, as for `no_route` |
| `release` | The application's release; none when `app` is |

A value that is none is false in `{% if %}` and is written as nothing.
A template is not given the traceback of development mode, the client's
address or the request's headers.

| A template may use | |
| --- | --- |
| Tags | `if` with `elif` and `else`, `for`, `set`, `with`, `filter`, `raw` |
| Filters | `capitalize`, `escape` (or `e`), `int`, `length`, `lower`, `replace`, `string`, `title`, `trim`, `upper`, `urlencode` |
| Tests | `none`, `startingwith`, `endingwith` |
| Expressions | literals, comparisons, arithmetic, `and`, `or`, `not`, `in`, `~` to join text, and the inline `if` |

A template is at most 64 KiB.

## Finding the request

The request id in the page is the one in the access log line and in the
response header, so a user's screenshot of an error page leads straight to
the log line and the worker that served it. Ids are ULIDs: sortable by
time, unique across workers, and safe to put in a URL.
