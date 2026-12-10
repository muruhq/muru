# Virtual hosts and TLS

The daemon serves several applications on one node by name. Virtual
hosts and routes are declared in files and applied with `muructl apply`,
alongside the applications they route to (see
[the daemon](daemon.md) for applying files).

## Listeners

The daemon's own configuration file names the addresses to serve, each
with or without TLS:

```toml
[[listener]]
address = "0.0.0.0:80"

[[listener]]
address = "0.0.0.0:443"
tls = true
```

Every host answers on every listener unless its `listeners` key names
some. A TLS listener has no certificate of its own: it serves the
certificates of the virtual hosts that answer on it, chosen as [TLS](#tls)
describes. Without any listener, the daemon serves plain HTTP on
127.0.0.1:9080, and `muructl daemon run --listen` serves plain HTTP on one
address alone.

## Hosts and routes

```toml
[host.shop]
names = ["shop.example.com", "*.shop.example.com"]
tls = { certificate = "certs/shop.pem", key = "certs/shop-key.pem" }
https_redirect = true

[host.blog]
names = ["blog.example.com"]
tls = { certificate = "certs/blog.pem", key = "certs/blog-key.pem" }

[host.catchall]
default = true

[[route]]
host = "shop"
app = "shop"

[[route]]
host = "shop"
path = "/api"
app = "shop-api"

[[route]]
host = "blog"
app = "blog"

[[route]]
host = "catchall"
app = "landing"
```

A host's `names` are exact names or `*.` wildcards matching one label.
Names are compared without regard to case, port or a trailing dot, and
the same name cannot belong to two hosts. A request's host selects the
virtual host by exact name first, then by the wildcard with the longest
suffix, then the listener's default host (the one with `default = true`,
at most one). A request whose name no host claims is refused with 421
Misdirected Request, so a forged Host header reaches no application. The
same happens to a request with no Host header at all. A host with no
`names` must be the default.

Routes belong to a host and name a path prefix and an application. The
longest prefix wins, matched on segment boundaries: `/api` covers `/api`
and `/api/users` and not `/apiary`; `/` covers everything. A route's
path selects which requests reach the application and does not change
what the application sees: behind a route at `/api` it gets
`SCRIPT_NAME=""` and `PATH_INFO=/api/users`, as it would behind `/`. A
route that should give part of its path to the application as its mount
point says so with
[`strip_prefix`](#an-application-under-a-sub-path). A request
whose host has no route for its path gets 404 with the reason `no_route`.
The application's serving release takes the request, unless the route
has a `traffic` table sharing its requests between releases (see
[traffic between releases](traffic.md)); while the application has no
release serving, the answer is 503 `no_workers`. A route may carry a
`name`, unique among routes and made of lower case letters, digits and
hyphens, by which [overlays](overlays.md) change it.

The application sees the name the request matched with as `SERVER_NAME`
(ASGI: the `server` tuple), or the host's `canonical` name when
`use_canonical_name` is true; `HTTP_HOST` is always what the client sent.

With no host declared and one application serving, every request on
every listener goes to it. A user daemon that listens only on loopback
addresses serves several applications with no host declared, each at its
[automatic name](#automatic-names). Anywhere else, an action that would
make a second application serve while no host is declared is refused: `muructl deploy`, a traffic
switch or rollout to a held release, and `muructl apply`, whether its file
adds a second serving application or removes the last host while several
serve. The refusal shows a host and a route for each application, ready
to paste:

```console
$ muructl deploy blog ./blog
muru: error: refused: with no hosts declared, every request goes to shop; declare hosts and routes for blog and shop before blog serves, or deploy blog with --hold

[host.blog]
names = ["blog.example.com"]

[[route]]
host = "blog"
app = "blog"

[host.shop]
names = ["shop.example.com"]

[[route]]
host = "shop"
app = "shop"
```

`muructl deploy --hold` still works, so the second application can be
deployed and checked before the hosts are applied, and a route can name
an application with no release serving yet.

If several applications do serve with no host declared, as when the
daemon's store was changed by hand, every request is answered 421 with
the reason `no_host` and a body that names no application, a
`routing.no_host` event says so at warning level, and `muructl status`
and `muructl daemon status` carry a line about it.

## Automatic names

[Developing locally with Muru](local-development.md) shows these names
in use for a run and a user daemon together. A user daemon answers every application that serves at `APP.localhost`
and at every name one label under it, `*.APP.localhost`, on each
listener bound to a loopback address (`127.0.0.1` or `::1`). Browsers
resolve every name ending in `.localhost` to this machine, so nothing is
declared and nothing is added to the hosts file:

```console
$ muructl deploy shop ./shop
muru: release shop@r1 is ready and serving
muru: shop is at http://shop.localhost:9080/
$ muructl deploy blog ./blog
muru: release blog@r1 is ready and serving
muru: blog is at http://blog.localhost:9080/
```

`muructl open APP` opens that address, and `muructl host list` and
`muructl route list` show the names, marked as automatic:

```console
$ muructl host list
HOST             TLS      LISTENERS  NAMES
blog.localhost            127.0.0.1:9080 blog.localhost, *.blog.localhost [automatic]
shop.localhost            127.0.0.1:9080 shop.localhost, *.shop.localhost [automatic]
```

With one application serving and no host declared, it also takes the
requests for every other name, `localhost` and `127.0.0.1` among them.
With several, a request for `localhost`, a name under it that no
application has, or a loopback address is answered 404 with the reason
`no_application` and a page that lists each application's address.

A name a declared host claims, exactly or by a wildcard such as
`*.localhost`, goes to that host, and a host declared as
`[host."shop.localhost"]` replaces the automatic one. The automatic
names stay beside declared hosts, so `shop.localhost` goes on answering
after a file gives the application its public name.

When a declared host serves the application, its automatic name reaches
the same site. The automatic host takes that host's routes, a static
route or a route to an upstream among them, and its settings: its
limits, error pages, rate limits, headers, compression, access log and
maintenance mode. A [worker group](worker-groups.md) or a request rule
whose `host` list names the declared host takes the requests by the
automatic name as well, and `muructl logs --access --host shop` shows
the records of both. With this file `shop.localhost:9080/static/app.css`
is the file `shop.example.com/static/app.css` is:

```toml
[host.shop]
names = ["shop.example.com"]

[[route]]
host = "shop"
path = "/static/"
static = "site/static"

[[route]]
host = "shop"
app = "shop"
```

```console
$ muructl route list
HOST             PATH                     DEPLOYMENT       TARGET
shop             /                        shop             shop
shop             /static/                 shop             static /srv/shop/site/static
shop.localhost   /                        -                shop [automatic]
shop.localhost   /static/                 -                static /srv/shop/site/static [automatic]
```

The declared host's names, listeners and certificate, its canonical
name and its redirects to that name and to HTTPS stay its own, and the
automatic host is never the default host. When several declared hosts
route to the application, the one the automatic name is like is the
default host, else the first with a route at `/` to the application;
when none routes to it, or several do only under other paths, the
automatic name goes to the application at `/`. An automatic host and
its routes belong to no deployment, which the listings show as `-`.

The names are answered only by a user daemon and only on loopback
listeners. A listener on any other address answers the declared hosts
alone, and the system daemon answers no automatic names. To turn them
off, in the daemon's file:

```toml
[daemon]
local_names = false
```

The key is read when the daemon starts.

## An application under a sub path

`strip_prefix` names the leading part of a route's path that is where
the application lives. The application gets that part as `SCRIPT_NAME`
(ASGI: `root_path`) and the rest of the path as `PATH_INFO`, so the URLs
it builds point under the sub path, and the release need not know its
URL:

```toml
[[route]]
host = "shop"
path = "/app"
app = "shop"
strip_prefix = "/app"
```

| Request | `SCRIPT_NAME` | `PATH_INFO` |
| --- | --- | --- |
| `/app` | `/app` | `""` |
| `/app/` | `/app` | `/` |
| `/app/orders` | `/app` | `/orders` |
| `/app/orders`, with a trusted `X-Forwarded-Prefix: /pfx` | `/pfx/app` | `/orders` |

`strip_prefix` is the route's `path` or a leading part of it, whole
segments long, and `muructl apply` refuses anything else:

```console
$ muructl apply -f muru.deploy.toml
muru: plan
  route site /sub/path/api: strip_prefix /sub/pa is not a leading part of its path on segment boundaries
```

A route narrower than the application's mount point strips only that
part, so several routes give the application the same base, such as a
second route that is there for its policy:

```toml
[[route]]
host = "shop"
path = "/sub/path"
app = "shop"
strip_prefix = "/sub/path"

[[route]]
host = "shop"
path = "/sub/path/admin"
app = "shop"
auth = { app = "sso", path = "/check" }
strip_prefix = "/sub/path"
```

| Request | Route | `SCRIPT_NAME` | `PATH_INFO` |
| --- | --- | --- | --- |
| `/sub/path/users` | `/sub/path` | `/sub/path` | `/users` |
| `/sub/path/admin/users` | `/sub/path/admin` | `/sub/path` | `/admin/users` |

The release's [mounts](mounts.md) and worker groups are matched against
the rest of the path, so behind such a route a mount at `/api` serves
`/sub/path/api/...` with `SCRIPT_NAME=/sub/path/api`. An
[upstream](upstreams.md), a [managed server](managed-servers.md) or a
[detour](detours.md) is sent the rest of the path, `/` for the stripped
part itself, with the stripped part in `X-Forwarded-Prefix`. A static
route takes `strip_prefix` only with a `fallback`, which gets it; its
files are served relative to its path as they are. An internal redirect
takes the `strip_prefix` of the route it lands on.

`muructl apply --dry-run` shows the key in the route's line and
`muructl route list` as `[strip_prefix /app]`.

## How paths are written and matched

A path in the configuration is text, written as it reads, in the UTF-8
the file is in:

```toml
[[route]]
host = "shop"
path = "/café"
app = "shop"
strip_prefix = "/café"
```

A request's path is percent-decoded before it is matched, so the route
takes every spelling of the path a client can send, and the application
gets the path decoded:

| Request | WSGI | ASGI |
| --- | --- | --- |
| `/caf%C3%A9/menu` | `SCRIPT_NAME=/cafÃ©`, `PATH_INFO=/menu` | `root_path=/café`, `path=/café/menu` |
| `/caf%c3%a9/menu` | the same | the same, with `raw_path` as sent |
| `/c%61f%C3%A9/menu` | the same | the same, with `raw_path` as sent |

WSGI's values are the decoded bytes as a Latin-1 string, as PEP 3333
asks, which a framework turns into text; ASGI's are decoded as UTF-8.
The same holds for every path in the configuration: a
[mount's](mounts.md), a [worker group's](worker-groups.md), a
[request rule's](request-settings.md), a static directory's and a
maintenance exemption's.

- A `%` in a configuration path is refused, with the text to write:

  ```console
  $ muructl apply -f muru.deploy.toml
  muru: plan
    route shop /caf%C3%A9: the path /caf%C3%A9: a path is written as text, not percent-encoded; write it decoded, /café
  ```

- Paths are compared byte for byte once decoded, so the two Unicode
  forms of an accented character, composed (NFC) and decomposed (NFD),
  are different paths. Browsers send the composed form, so write paths
  in it.

- A request whose path has an encoded slash (`%2F`), a backslash (as
  itself or `%5C`), an encoded NUL (`%00`) or a `%` that begins no
  escape is answered 400 with the reason `bad_path`, whatever it would
  have reached.

- An [upstream](upstreams.md), a [managed server](managed-servers.md)
  and a [detour](detours.md) are sent the path as the client spelled it.

## TLS

A host's `tls` names its certificate, in one of two forms:

```toml
[host.shop]
names = ["shop.example.com"]
tls = { certificate = "certs/shop.pem", key = "certs/shop-key.pem" }

[host.blog]
names = ["blog.test"]
tls = "certs:blog-test"
```

The table names the certificate chain (leaf first) and the private key
as PEM files; relative paths are taken from the file's directory. It
suits files kept anywhere, such as those an ACME client renews in
place. `"certs:NAME"` names the entry `NAME` of the daemon's certificate
store, the `certs` directory of its state directory, where the entry is
the pair `NAME.pem` and `NAME-key.pem`.

The daemon reads the certificate when the host is applied, refuses the
apply when the files cannot be read or do not go together, or when the
store has no such entry, and sends the certificate to the edge with its
routing snapshot, so no private key is read by the edge itself.
`muructl host list` and `muructl deployment export` give the `tls` as
the file wrote it.

`muructl cert` creates, adds, lists and removes the store's entries,
and `muructl cert list` shows every certificate the daemon serves with
its expiry: see [Managing certificates](certificates.md).

### A listener's own certificate

A listener's `tls` is `true`, or a certificate in either form, in the
daemon's file:

```toml
[[listener]]
address = "0.0.0.0:443"
tls = "certs:node"
```

TLS is on, and the listener's certificate is served to a connection
that no host with a certificate of its own claims: a client that
connects by address, or one that asks for the name of a host with no
`tls`. The daemon does not start, and a reload is refused, when the
files cannot be read or the store has no such entry.

### Which certificate a connection gets

A TLS listener presents one certificate to each connection, chosen in
this order among the hosts that answer on it:

1. The host whose name the client asks for: exact, then wildcard.

2. When the client asks for no name, as one connecting by IP address
   does, the host whose `names` include the address the connection
   arrived on.

3. The default host.

4. The listener's own certificate.

5. The first host with a certificate.

A listener with no certificate of its own and no host that has one
refuses the handshake. A host without a `tls` still answers on a TLS
listener under the certificate chosen, when the client accepts it.

### The development certificate under a user daemon

On a user daemon, `certs:localhost` names the development certificate
that `muructl run --https` uses, and the daemon keeps it covering the
[automatic names](#automatic-names) of every application it has:

```toml
[[listener]]
address = "127.0.0.1:9080"

[[listener]]
address = "127.0.0.1:9443"
tls = "certs:localhost"
```

```console
$ muructl deploy shop ./shop
muru: release shop@r1 is ready and serving
muru: shop is at https://shop.localhost:9443/
```

The certificate is issued when it is first needed, and again when an
application is added whose names it lacks; the edge is given the new
one as it is a renewed one. [HTTPS in development](https.md) describes
the certificate and how browsers come to trust it. The system daemon
refuses `certs:localhost`.

So a site reached by address, as `https://192.0.2.10/`, lists the
address in its host's `names` and has a certificate that lists it too.
The request's host is then the address, which selects the same host;
without a host naming it, the request goes to the default host, or is
refused with 421. An IPv6 address is written in brackets, as
`"[2001:db8::10]"`.

### Renewed certificates

A replaced certificate file, or a replaced entry of the store, is picked
up by `muructl daemon reload` (or SIGHUP), by an apply of a file that
declares the host, changed or not, and by anything else that sends the
edge a snapshot, such as a deploy. The daemon reads every TLS host's
and listener's certificate again, keeps each pair that is
whole and goes together, and sends the edge those that changed, which new
connections get at once. A file that cannot be read, or a key that does
not go with its certificate, leaves the host or listener on the certificate it had,
which the reload or apply says and a `certificate.unreadable` event
records. So a renewal that runs a hook needs one command, certbot's
deploy hook for one:

```
certbot renew --deploy-hook 'muructl daemon reload'
```

Under systemd, `systemctl reload muru` does the same; the [systemd
guide](systemd.md) has the unit.

With `https_redirect = true`, plain HTTP requests to the host are answered
with 307 to the same host, path and query on the first TLS listener's
port; other hosts are unaffected.

`https_redirect = "permanent"` answers 308, which browsers and crawlers
remember, so they stop asking for the plain HTTP address.
`"temporary"` is the same as `true`. Both statuses have the client
repeat its method and body at the new address.

## Settings for a host's routes

A host carries settings for every route it has, written once:

```toml
[host.api]
names = ["api.example.com"]
limits = { max_body_size = "1MB", request_deadline = "30s", queue_timeout = "2s" }
access_log = "errors"
rate_limits = ["crawlers"]

[host.api.error_pages]
503 = { file = "pages/busy.html" }

[[route]]
host = "api"
app = "api"

[[route]]
host = "api"
path = "/import"
app = "api"
limits = { max_body_size = "200MB", request_deadline = "120s" }
```

| Key | Sets for the host's requests | A route's own |
| --- | --- | --- |
| `limits` | caps on `max_body_size`, `queue_timeout`, `request_deadline`, `body_idle_timeout` and `response_idle_timeout`, as [timeouts](timeouts.md#the-operators-caps) describes | are the caps used, key by key |
| `access_log`, `slow`, `access_log_exclude` | which requests the [access log](logging.md#what-the-daemons-access-log-writes) writes | |
| `access_log_format`, `access_log_file` | the [format of the host's records and the file](logging.md#the-format-and-a-file-for-a-host) that takes them | |
| `access_log_query` | what the host's records keep of the [query string](logging.md#the-query-string) | |
| `compression` | how [responses are compressed](compression.md) | replaces it key by key |
| `request_headers`, `response_headers` | the [headers](headers.md) removed, set and added | are applied after them |
| `error_pages`, `error_override` | the [error pages](error-pages.md) | is consulted first |
| `rate_limits` | the [rate limits](client-classes.md) every request draws from | are drawn from as well |
| `maintenance` | what the host's [maintenance mode](error-pages.md#a-whole-virtual-host) lets through | |

A host's `limits` are caps on what its applications [ask for a
request](timeouts.md#what-the-application-asks), and a route's own are
the caps used for its requests. Here a request for `api.example.com`
carries at most 1MB and takes at most 30 seconds, whatever its
application asks. Under `/import` the application may have up to 200MB
and 120 seconds where it asks for them, and its requests still wait at
most the host's 2 seconds for a worker. A cap gives a request no more
than its application asked for. A key the host leaves out is the
daemon's own: its `[limits]` and `[logs]` tables, or the default.
`muructl host list` shows what each host sets, and `muructl deployment
show --effective` lists every route's limits with where each came from:

```
#   route api /: max_body_size = 1MB (default 10MB; lowered to the cap of host api's limits)
#   route api /import: max_body_size = 10MB (default)
#   route api /import: timeouts.queue_timeout = 2s (default 5s; lowered to the cap of host api's limits)
```

## The canonical name

A host with several names can send every request to one of them:

```toml
[host.shop]
names = ["example.com", "www.example.com"]
canonical = "www.example.com"
canonical_redirect = true
https_redirect = true
```

With `canonical_redirect = true`, a request for any name other than the
`canonical` one is answered with 307 to the canonical name, with the
same path and query, and the port the request came to when it is not
the scheme's own. A request that must also move to HTTPS is sent there
in the same redirect:

| Request | Answer |
| --- | --- |
| `https://example.com/a?b=1` | 307 to `https://www.example.com/a?b=1` |
| `http://example.com/a?b=1` | 307 to `https://www.example.com/a?b=1` |
| `https://www.example.com/a?b=1` | served |

`canonical_redirect = "permanent"` answers 308 in place of 307, as
`https_redirect = "permanent"` does. A redirect that changes both the
scheme and the name is 308 only when both keys are `"permanent"`:

| `https_redirect` | `canonical_redirect` | `http://example.com/` |
| --- | --- | --- |
| `true` | `true` | 307 to `https://www.example.com/` |
| `"permanent"` | `true` | 307 to `https://www.example.com/` |
| `"permanent"` | `"permanent"` | 308 to `https://www.example.com/` |

Every name the host matches is redirected, a wildcard's included, so a
host that serves a different site under each name leaves it off. The
`canonical` name need not be one of the host's `names`: a host for a
retired name redirects to wherever the canonical name is served.

## Commands

```
muructl apply -f config/
muructl host list
muructl route list
muructl deployment export
```

`host list` and `route list` show what is applied. `deployment export`
writes the hosts and routes with the applications, and `--app NAME`
writes only the routes to that application and their hosts. `apply
--prune` removes hosts and routes the files no longer declare, routes
first.
