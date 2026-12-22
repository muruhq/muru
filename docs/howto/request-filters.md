# Request filters

A request filter has a name and says which requests it matches. A setting
or an option that chooses requests takes a list of filters:

- `access_log` and `access_log_exclude`, which say what the [access
  log](logging.md#the-access-log) writes;

- `--any-of`, `--all-of` and `--none-of` of [`muructl requests
  --follow`](debugging.md#requests-as-they-finish), which say what it
  prints, and its `--mark`, which says of each request what it matches.

```toml
[logs]
access_log = ["errors", "slow"]
access_log_exclude = ["path:/healthz"]
```

```console
$ muructl requests --follow --any-of errors,slow:200ms --none-of path:/healthz
```

A filter chooses requests to be seen. It changes nothing for the requests
themselves.

## The entries of a list

| Entry | Matches |
| --- | --- |
| `http-errors` | a response with a 4xx or 5xx status |
| `websocket-errors` | a WebSocket that closed in any way but `normal` or `going_away` |
| `errors` | what `http-errors` or `websocket-errors` matches |
| `slow` | a request that took a second or more |
| `slow:DURATION` | a request that took at least this long, such as `slow:200ms` |
| `path:PATTERN` | a request whose path the pattern covers, such as `path:/api` |
| `all`, `none` | every request, or none |

`all` and `none` stand alone, and only in a list that says which requests
to take: `access_log` and `--any-of`. Such a list takes a request that
matches at least one of its entries, and is refused when it has nothing
in it. In a configuration file a list of one entry can be written as a
string: `access_log = "errors"`.

`slow` never matches the record of a WebSocket closing, whose time is how
long it was open. The handshake before it is compared as any request is.

A name that nothing defines matches no request, so a list with only such
names takes nothing.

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
| `[logs]`, a virtual host's table, `muructl requests --follow` with no application | the path the client asked for |
| `[app.NAME]`, the run and serve tables and their options, `muructl requests APP --follow` | the path the application sees |

The two differ when a route strips a prefix or rewrites the path. For an
application served at `/shop` with the prefix stripped, a request for
`/shop/cart` is `path:/shop/cart` in `[logs]` and `path:/cart` in
`[app.shop]`.
