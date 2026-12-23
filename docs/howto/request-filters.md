# Request filters

A request filter has a name and says which requests it matches. A setting
or an option that chooses requests takes a list of filters:

- `access_log` and `access_log_exclude`, which say what the [access
  log](logging.md#the-access-log) writes;

- `--any-of`, `--all-of` and `--none-of` of [`muructl requests
  --follow`](debugging.md#requests-as-they-finish), which say what it
  prints, its `--mark`, which says of each request what it matches, and
  its `--keep`, which leaves requests out of the sampling.

```toml
[[request_filter]]
name = "probes"
paths = ["/healthz", "/readyz"]

[[request_filter]]
name = "bots"
match = { client_class = ["search-bot-verified", "ai-crawler"] }

[logs]
access_log = ["errors", "slow"]
access_log_exclude = ["probes", "bots"]
```

```console
$ muructl requests --follow --any-of errors,slow:200ms --none-of probes
```

A filter chooses requests to be seen. It changes nothing for the requests
themselves.

## The entries of a list

| Entry | Matches |
| --- | --- |
| the name of a filter | what the filter [is defined](#defining-a-filter) to match |
| `http-errors` | a response with a 4xx or 5xx status, Muru's own among them, such as the 503 of a queue timeout |
| `http-errors:4xx`, `http-errors:5xx` | a response with a status of that class |
| `http-errors:STATUS` | a response with this one status, from 400 to 599, such as `http-errors:404` |
| `websocket-errors` | a WebSocket that closed in any way but `normal` or `going_away` |
| `errors` | what `http-errors` or `websocket-errors` matches, except a 404 |
| `slow` | a request that took a second or more |
| `slow:DURATION` | a request that took at least this long, such as `slow:200ms` |
| `path:PATTERN` | a request whose path the pattern covers, such as `path:/api` |
| `all`, `none` | every request, or none |

`all` and `none` stand alone, and only in a list that says which requests
to take: `access_log` and `--any-of`. Such a list takes a request that
matches at least one of its entries, and is refused when it has nothing
in it. In a configuration file a list of one entry can be written as a
string: `access_log = "errors"`.

`errors` leaves out the 404s. To have them as well, list
`http-errors:404` beside it:
`access_log = ["errors", "http-errors:404"]`. To leave out another status
too, name it in the list of what to leave out:
`access_log_exclude = ["http-errors:401"]`.

A WebSocket whose handshake was refused matches by the status it was
refused with. For a range of statuses, or one outside 400 to 599, define a
filter with a [`status`](#defining-a-filter) key.

`slow` never matches the record of a WebSocket closing, whose time is how
long it was open. The handshake before it is compared as any request is.

`errors`, `http-errors`, `websocket-errors` and `slow` are Muru's own
filters, and mean the same on every server.

## Defining a filter

A `[[request_filter]]` table defines a filter. Its `name` is lowercase
letters, digits and hyphens, up to 63 characters, and none of `errors`,
`http-errors`, `websocket-errors`, `slow`, `all`, `none` and `path`. The
other keys say what it matches:

| Key | Matches when |
| --- | --- |
| `paths` | one of these [path patterns](#paths) covers the path |
| `exact` | with `true`, the patterns cover the paths themselves and nothing under them |
| `match` | the request has one of the `method`, `host` and `client_class` values given, a list for each: `match = { method = ["POST"], client_class = ["ai-crawler"] }` |
| `app` | the request is for this application, or one of a list |
| `virtual_host` | this [virtual host](virtual-hosts.md), by its name in the configuration, took the request |
| `group` | this [worker group](worker-groups.md) served it |
| `status` | the response's status is this number (`404`), in this range (`"500-503"`) or of this class (`"4xx"`) |
| `slower_than` | the request took at least this long, such as `"500ms"` |
| `reason` | Muru made the response itself, for this [reason](../reference/errors.md) |
| `websocket_close` | a WebSocket closed this way: `normal`, `going_away`, `idle_timeout`, `drained`, `abnormal`, `too_large`, `protocol_error`, `server_error` or `other` |
| `any_of` | at least one of these entries matches |
| `all_of` | every one of these entries matches |
| `none_of` | none of these entries matches |

A request matches when every key of the filter holds. A key takes one
value or a list, and a list holds when any of its values does, except
`all_of` and `none_of`. `any_of`, `all_of` and `none_of` take the entries
above, so one filter can be made from others:

```toml
[[request_filter]]
name = "checkout-trouble"
paths = ["/checkout", "/pay"]
any_of = ["errors", "slow:300ms"]
none_of = ["bots"]
```

A filter reads the request's record and nothing else. For requests with a
certain header, define a [client class](client-classes.md) by the header
and name the class in the filter's `match`.

A filter that names itself, directly or through others, is refused.

### Where filters are defined

Filters are defined at three levels, in the files that define [client
classes](client-classes.md#where-classes-are-defined):

| Level | `muructl run` | `muructl serve` | The daemon |
| --- | --- | --- | --- |
| 1. The operator's, for every application | | `[[request_filter]]` in the [serve file](containers.md#the-serve-file) | `[[request_filter]]` in the daemon's file, and at the top level of an applied file |
| 2. One application, run this way | `[[request_filter]]` in `muru.local.toml` | `[[request_filter]]` in [`muru.serve.toml`](containers.md#the-images-settings) | `[[app.NAME.request_filter]]` in `muru.deploy.toml` or an applied file |
| 3. The project's | `[[tool.muru.request_filter]]` | the same | the same, from the release's source |

```toml
# pyproject.toml
[[tool.muru.request_filter]]
name = "shop-payments"
paths = ["/pay", "/refund"]

[tool.muru.serve]
access_log_exclude = ["path:/healthz"]
```

A filter takes the place of the one of its name at the levels below,
whole. A filter or a list that names the replaced one then means the new
one. The start of a run or a serve, a deploy, an apply and a reload say
which filters are replaced, and which are in force again:

```console
$ muructl deploy
muru: note: request filter bots of shop: the project's definition is replaced by the node's request filter of that name
```

An applied file cannot define a name that the daemon's file defines.

The filters of levels 2 and 3 match the application's own requests alone,
and `app` and `virtual_host` are refused in them. Under the daemon each
release has the filters of its own source, so a rollback brings back the
filters of the release it goes back to.

What may name a filter depends on where the name is written:

| Written in | Can name |
| --- | --- |
| the project's filters, and `[tool.muru.run]` and `[tool.muru.serve]` | the project's filters and Muru's |
| `[app.NAME]`, `muru.local.toml`, `muru.serve.toml`, the serve file, the options and variables of a run or a serve, `muructl requests APP --follow`, and the filters of level 2 | the filters of every level |
| `[logs]`, a virtual host's table, the filters of level 1, and `muructl requests --follow` with no application | the filters of level 1 and Muru's |

Give a filter in a project a general name, such as `bots`, when it is a
default for the operator to replace, and one with the application's name
in it, such as `shop-payments`, when it is the application's own.

`muructl daemon reload` applies the filters of a changed daemon's file,
and `muructl apply` those of an applied file, to the running edge. The
access log and every stream that is running use the new definitions from
then on.

## Names that nothing defines

A name that nothing defines matches no request, and it takes effect by
itself once something defines it. Nothing is refused for it: a start, a
reload, a deploy, an apply and a rollback go ahead with a warning. The
list of an application is looked at for each release that takes requests,
since each brings its project's filters.

```console
$ muructl rollback shop
muru: rolled back to shop@r6 (serving)
muru: warning: [app.shop] access_log_exclude names the request filter shop-payments, which shop@r6 does not define, so it matches no request of shop@r6; the filters are errors, http-errors, websocket-errors, slow, probes, bots
```

`muructl daemon config check`, `muructl deploy --dry-run` and `muructl
apply --dry-run` give the same warnings before the change is made, and
fail for them with
[`--strict`](daemon.md#failing-a-script-on-a-warning). With no daemon
running, `muructl daemon config check` cannot tell what an applied file
defines, and its warning says so.

When every entry of `access_log` is such a name the log writes nothing,
and the warning says that too.

The daemon records when a name in use begins to be one that nothing
defines, and when that ends:

| Event | Level | When |
| --- | --- | --- |
| `request_filter.undefined` | warning | a list or a filter in use names a filter that nothing defines, after a deploy, a rollback, an apply or a reload |
| `request_filter.resolved` | info | the name is defined, or is not used any more |

The subject is the release the name is looked up for, `host NAME` for a
virtual host's list, and `daemon` for `[logs]` and for a filter of every
application.

## Seeing the filters

`muructl filters` lists the filters of the daemon, of a run or of a
serve: each with its level, the requests it is for, whose path its
patterns are compared with, what it matches and what names it. With an
application it lists those that a list for the application can name.

```console
$ muructl filters
NAME               LEVEL   FOR                 PATH          MATCHES                                              USED BY
probes             node    every application   client        paths = ['/healthz', '/readyz']                      [logs] access_log_exclude
bots               node    every application   client        match.client_class = ['ai-crawler']                  [logs] access_log_exclude
http-errors        muru    every application   client        status = ['4xx', '5xx']                              request filter errors
```

`--used` lists what names them instead:

```console
$ muructl filters --used
WHAT                        FILTERS
[logs] access_log           errors, slow
[logs] access_log_exclude   probes, bots
```

Both end with a warning on standard error for each name that nothing
defines. `--json` prints the filters and the lists as one object.

## Paths

A path pattern covers a path and everything under it, on whole segments.
A `*` stands for exactly one segment.

| Pattern | Covers | Does not cover |
| --- | --- | --- |
| `/healthz` | `/healthz`, `/healthz/db` | `/healthzz` |
| `/sites/*/deploys` | `/sites/a/deploys`, `/sites/a/deploys/3` | `/sites/deploys` |

The query string is not part of the path. `*` is not a part of a segment,
so a file extension cannot be matched: leave out the directory the files
are in.

Which path is compared depends on where the entry is written:

| Written in | Compared with |
| --- | --- |
| `[logs]`, a virtual host's table, `muructl requests --follow` with no application, a filter for every application that has no `app` | the path the client asked for |
| `[app.NAME]`, the run and serve tables and their options, `muructl requests APP --follow`, a filter that has `app`, a filter of an application, a project, a run or a serve | the path the application sees |

The two differ when a route strips a prefix or rewrites the path. For an
application served at `/shop` with the prefix stripped, a request for
`/shop/cart` is `path:/shop/cart` in `[logs]` and `path:/cart` in
`[app.shop]`.
