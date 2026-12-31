# Custom error pages and maintenance mode

When Muru answers a request itself, the response is one of the
[built-in error pages](../reference/errors.md): negotiated between HTML,
a problem document and plain text, with the status, the reason and the
request id. Custom pages replace them, and can replace an application's
own error responses as well.

## Pages

An `error_pages` table maps a status, or a status and reason joined by a
colon, to a page:

```toml
[app.shop.release.r1.error_pages]
"503:maintenance" = { file = 'pages/maintenance.html' }
503 = { file = 'pages/busy.html' }
404 = { template = '<h1>{{ status }} {{ title }}</h1><p>Nothing at {{ path }}.</p>' }
500 = { path = '/errors/500' }
```

A page is one of:

| Key | Meaning |
| --- | --- |
| `file` | a file sent as the body, with the content type its name implies. A release's own page may be relative to its source directory, and a host's, route's or overlay's page in a file given to `muructl apply` relative to that file's directory, as is a page in the daemon's own file. The file is read when the configuration is applied, so a change needs a new release or another apply |
| `template` | a [template](#templates) the edge renders for each error; `content_type` sets its type (default `text/html; charset=utf-8`) |
| `path` | a path of the application, which the edge asks for the page as an internal sub-request |

Every page is sent with the error's status, `Cache-Control: no-store`,
the `X-Request-ID` header and the `Retry-After` the built-in page would
carry. Tracebacks in development mode are a feature of the built-in page
only.

### Templates

A template is written in Jinja's syntax, as MiniJinja reads it:
`{{ name }}` writes a value, `{% ... %}` is a tag and `{# ... #}` is a
comment. A single brace is text, so a stylesheet in a page is written
as it is.

```toml
[app.shop.release.r1.error_pages]
503 = { template = """
<!doctype html>
<title>{{ status }} {{ title }}</title>
<style>body { font-family: sans-serif }</style>
<h1>{{ status }} {{ title }}</h1>
{% if reason == "maintenance" %}
<p>We are doing planned maintenance.</p>
{% else %}
<p>{{ description }}</p>
{% endif %}
{% if retry_after %}
<p>Please try again in {{ retry_after }} seconds.</p>
{% endif %}
<p>Reference: {{ request_id }}</p>
""" }
```

The values are `status`, `title`, `reason`, `description`,
`request_id`, `retry_after`, `host`, `path`, `method`, `scheme`,
`query`, `url`, `app` and `release`; the [error
reference](../reference/errors.md#values-of-a-template-page) says what
each holds. `status` and `retry_after` are numbers, so
`{% if status >= 500 %}` works. `retry_after` is none when the response
has no `Retry-After`, and `app` and `release` are none when the error
came before an application was chosen. A value that is none is false in
`{% if %}` and is written as nothing.

A page for a client that is not a browser sets its content type:

```toml
[host.api.error_pages]
404 = { template = '{{ method }} {{ url }} matched nothing (request {{ request_id }})', content_type = 'text/plain; charset=utf-8' }
```

Values are escaped for HTML when the content type is `text/html`, and
written as they are for any other type.

A template is one text: it cannot include or extend another template or
read a file, and it calls no functions. It may use:

| | |
| --- | --- |
| Tags | `if` with `elif` and `else`, `for`, `set`, `with`, `filter`, `raw` |
| Filters | `capitalize`, `escape` (or `e`), `int`, `length`, `lower`, `replace`, `string`, `title`, `trim`, `upper`, `urlencode` |
| Tests | `none`, `startingwith`, `endingwith` |

```jinja
<p>{{ reason|replace("_", " ")|capitalize }}.</p>
{% if path is startingwith("/api/") %}<p>See the API status page.</p>{% endif %}
<a href="/search?q={{ path|urlencode }}">Search for this page</a>
```

A template is checked when the configuration that holds it is applied:
a release's when the release is created, a project's when `muructl run`
starts, a host's, a route's and an overlay's by `muructl apply`, and the
daemon's own when the daemon starts and on `muructl daemon reload`. One
that is not well formed, names a value that is not in the list, or uses
a tag, filter or test a page does not have, is refused with the page and
the line:

```console
$ muructl apply -f site.toml
muru: nothing applied; the configuration has errors:
  host shop: error_pages: 503: template: line 4: retry_afte is not a value a page has, which are status, title, reason, description, request_id, retry_after, host, path, method, scheme, query, url, app, release
```

A template is at most 64 KiB, and the work of rendering one is bounded.
If rendering fails for a request, the client gets the built-in page for
that error, and Muru logs why once for that page.

### Where pages are configured

| Level | Table |
| --- | --- |
| route | `error_pages` on a `[[route]]`, as an inline table or `[route.error_pages]` |
| release | `[app.NAME.release.ID.error_pages]`, or `[tool.muru.error_pages]` in the project, which `muructl run` uses as well |
| host | `[host.NAME.error_pages]` |
| node | `[error_pages]` in the daemon's own configuration file, re-read by `muructl daemon reload` |

For an error, the edge looks at the levels in that order and the first
one that has a page for the status decides; within a level a
`status:reason` entry beats the plain status. So a release's `404` page
does not answer a host's `404:no_route`, since the host level is only
consulted when the route and release say nothing about 404 at all. A
status is any from 400 to 599; the reasons are the ones listed in the
[error reference](../reference/errors.md).

Errors the edge answers before it has chosen an application, such as
`no_route` or `misdirected`, see only the route (when one matched), host
and node levels.

## An application serves the page

With `path`, the edge sends a `GET` (a `HEAD` stays `HEAD`) for that
path through routing as an internal sub-request, with the client's
headers and no body, and uses what comes back with the error's own
status and `Retry-After`. The handler sees:

| WSGI environ | ASGI `extensions["muru"]` | Value |
| --- | --- | --- |
| `muru.subrequest` | `subrequest` | `"error_page"` |
| `muru.original_status` | `original_status` | the error's status, an integer |
| `muru.error_reason` | `error_reason` | the error's reason, for example `app_error` |
| `muru.original_method` | `original_method` | the client's method |
| `muru.original_path` | `original_path` | the path the client asked for |
| `muru.original_query` | `original_query` | its query string, empty when it had none |
| `muru.original_host` | `original_host` | the host the client asked for |

```python
def error_page(environ, start_response):
    status = environ["muru.original_status"]
    reason = environ["muru.error_reason"]
    body = render("error.html", status=status, reason=reason).encode()
    start_response("200 OK", [("Content-Type", "text/html; charset=utf-8")])
    return [body]
```

The handler answers with any status below 400; the edge replaces it with
the error's. Internal routes and mounts are open to the sub-request, and
a path in another application needs no `accept_redirects_from`.

Safeguards keep a broken handler from making things worse:

- the handler has 2 s, queueing included, from when it is asked;
- an application is not asked for its own page when the error was one
  of capacity (`no_workers`, `queue_full`, `queue_too_slow`, `queue_timeout`,
  `cold_start_timeout`, `upstream_starting`, `upstream_down`, `draining`,
  `release_failed` or `edge_overloaded`), since its workers are what
  failed;
- a handler that fails, answers 400 or above, or redirects internally,
  leaves the built-in page in place, so an error never recurses;
- the response gets `Cache-Control: no-store` unless the handler set
  its own.

In the access log the failed request is one line with the error's
status and reason, with the handler's path in `redirects=`; the handler
counts in the metrics of the application that served it.

## Replacing the application's own error responses

An application's `404` or `500` is its own response, sent as the
application wrote it. `error_override` replaces listed statuses with the
error page instead:

```toml
[app.shop.release.r1]
error_override = { statuses = [404, 500, 502, 503], when = 'html_only' }
```

| Key | Meaning |
| --- | --- |
| `statuses` | the statuses replaced, from 400 to 599 |
| `when` | `all` (the default), `empty_body` (only when the response head says there is no body), `not_json` (only when the response is not `application/json` or `application/problem+json`), or `html_only` (only when the client accepts HTML, so API clients keep the application's document) |

The table goes at the same four levels as `error_pages`, and the most
specific level that has one decides. A replaced response is logged with
the reason `error_override`, and its page is looked up by that reason,
so `"404:error_override"` names a page for the application's own 404s
alone. `Retry-After`, `WWW-Authenticate` and `Allow` are kept from the
application's response.

To keep one particular response, the application sets
`X-Muru-Error-Override: off` on it. Response headers starting with
`X-Muru-` instruct the edge and never reach the client.

The override applies before any body byte is sent: a response that has
started streaming is never replaced.

## Maintenance mode

```console
$ muructl maintenance on shop
muru: shop is in maintenance: clients get 503 maintenance until `muructl maintenance off shop`
```

While it is on, the edge answers every request routed to the application
with `503` and the reason `maintenance`, carrying `Retry-After`, without
troubling the workers. The page is the one for `503:maintenance`, or
`503`, at any level, else the built-in page. `muructl app list` marks the
application `[maintenance]`, the event `maintenance.changed` records
each switch, and the state survives a daemon restart.

What is let through is configured on the release:

```toml
[app.shop.release.r1.maintenance]
exempt_paths = ['/health', '/static/']
exempt_addresses = ['10.0.0.0/8', '2001:db8::/32']
bypass_cookie = 'muru_bypass=letmein'
retry_after = '5m'
```

| Key | Default | Meaning |
| --- | --- | --- |
| `exempt_paths` | none | path prefixes served as usual |
| `exempt_addresses` | none | client addresses, or CIDR ranges, served as usual, or the words `loopback`, `private` and `unix`; the client is the one a trusted proxy forwarded, where there is one. `unix` is a client that connected on a [Unix socket listener](behind-a-proxy.md#a-proxy-on-a-unix-socket), which no address or other word matches |
| `bypass_cookie` | none | a `name=value` cookie that lets a client through, for checking the site before turning maintenance off |
| `retry_after` | `60s` | the `Retry-After` the page carries, in whole seconds, so at least `1s` |

Static routes are served by the edge and are not affected; a static
route's fallback application is. Internal redirects and error page
sub-requests from an application that was served are let through as
well.

```console
$ muructl maintenance off shop
muru: shop serves as usual again
```

An [overlay](overlays.md) can put an application in maintenance for as
long as it is active, such as for a planned upgrade, with `apps.shop = {
maintenance = true }`. While it is, `muructl app list` names the
overlay, and the dashboard's overview says which overlay since when:

```console
$ muructl app list
APP                  DEPLOYMENT       CURRENT      PREVIOUS     USER
shop                 shop             r1           -            - [maintenance by overlay db-upgrade]
```

When the overlay ends, the application is as `muructl maintenance` left
it. An overlay with `maintenance = false` keeps an application out of
maintenance while it is active, and `app list` marks it `[maintenance
off by overlay NAME]`. Overlays set an application's maintenance, not a
virtual host's.

### A whole virtual host

A site served by several applications, or by static and upstream routes
as well, is taken down in one step by its [virtual
host](virtual-hosts.md):

```console
$ muructl maintenance on --host shop
muru: host shop is in maintenance: clients get 503 maintenance until `muructl maintenance off --host shop`
```

While it is on, the edge answers every request for the host with `503`
and the reason `maintenance`, whatever the route would have served: an
application, a static directory or an upstream, and a path the host has
no route for. Other hosts are served as usual, the same applications
behind them included. What is let through is the host's own table, with
the keys a release's has:

```toml
[host.shop.maintenance]
exempt_paths = ['/health']
exempt_addresses = ['10.0.0.0/8']
bypass_cookie = 'muru_bypass=letmein'
retry_after = '5m'
```

The page is the one for `503:maintenance`, or `503`, of the route, the
host or the node, else the built-in page. A request the host redirects
to HTTPS or to its canonical name is redirected first. `muructl host
list` marks the host `[maintenance]`, the event `maintenance.changed`
records each switch, and the state survives a daemon restart.
`muructl maintenance off --host shop` serves the host again. An
application's own maintenance mode is separate: it still applies to that
application's requests on a host that is not in maintenance.

## Checking the configuration

`muructl apply` refuses a table it cannot use: a key that is not a
status, a page with none or more than one of `file`, `template` and
`path`, a file that does not exist, a [template](#templates) that
cannot be used, an unknown `when`, or a malformed exemption. The daemon refuses
to start on a bad `[error_pages]` table in its own file, as it does for
`[proxy]`.
