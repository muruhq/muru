# Behind a load balancer or proxy

When requests arrive through a load balancer, a CDN or another proxy, the
peer the edge sees is the proxy, not the client. The daemon's
configuration file names the proxies to trust and which of their headers
to believe:

```toml
[proxy]
trusted = ["10.0.0.0/8", "loopback"]
headers = ["x-forwarded-for", "x-forwarded-proto", "x-forwarded-host"]
recursive = true
forwarded_headers = "keep"
```

Nothing is trusted by default. A forwarding header from a peer that is
not trusted is removed before the request reaches the application, so a
client cannot claim another address by sending X-Forwarded-For itself.

`muructl run` and `muructl serve` are the exception: they trust loopback
peers for every header type but `x-real-ip`, with nothing to configure,
since a forwarding header from a loopback peer can only come from a proxy
on the same machine or in the same pod.
So an application behind jupyter-server-proxy, code-server or another
development proxy that mounts it under a path gets `SCRIPT_NAME` (or
`root_path`) from X-Forwarded-Prefix as it is. The same holds with
`--public`, for loopback peers only. Their headers are all that is
trusted: a loopback peer is as often a browser as a proxy, so it keeps a
client's share of connections and keep-alive timeout rather than a
proxy's.

`muructl serve --trusted-proxy`, or `trusted_proxy` in its settings,
names the proxies instead, loopback no longer among them unless named. A
named proxy's headers are applied for the same header types, and it gets
a proxy's share of connections and keep-alive timeout, since naming it
says that it is one.

`trusted` lists addresses, CIDR ranges (IPv4 or IPv6), or the words
`loopback`, `private` (RFC 1918, unique local and link-local addresses)
and `unix`. `headers` lists the header types to apply from a trusted
peer: `forwarded` (RFC 7239), `x-forwarded-for`, `x-forwarded-proto`,
`x-forwarded-host`, `x-forwarded-port`, `x-forwarded-prefix`,
`x-real-ip`, `cf-connecting-ip` and `true-client-ip`; the first four are
used when the key is omitted. The types are read in the order listed, and
where two name the same thing the first wins.

A listener on `[::]` takes IPv4 connections as well as IPv6 ones. The
edge knows an IPv4 peer there by its IPv4 address, `127.0.0.1` and not
`::ffff:127.0.0.1`, so `loopback`, `private` and an IPv4 range match it
as they do on an IPv4 listener, and the application and the access log
are given the IPv4 address. An address a forwarding header carries in
that form is read the same way.

`x-real-ip`, `cf-connecting-ip` and `true-client-ip` each carry the
client's address alone, as the network in front set it. Behind
Cloudflare, name `cf-connecting-ip` before `x-forwarded-for`:

```toml
[proxy]
trusted = ["loopback"]
headers = ["cf-connecting-ip", "x-forwarded-for", "x-forwarded-proto"]
```

## What the application sees

| Forwarded | WSGI | ASGI |
| --- | --- | --- |
| The client address | `REMOTE_ADDR` | `client` |
| The scheme | `wsgi.url_scheme`, `HTTPS` | `scheme` |
| The host | `HTTP_HOST`, and the virtual host chosen | the `host` header |
| The port | `SERVER_PORT` | `server` |
| The path prefix the proxy stripped | `SCRIPT_NAME`, with `PATH_INFO` the rest | `root_path`, with `path` including it |
| The proxy that connected | `muru.proxy_addr` | `extensions["muru"]["proxy_addr"]` |

A request that arrives with none of the headers is unchanged, and
`muru.proxy_addr` is absent.

**Chains.** X-Forwarded-For and Forwarded carry one address per proxy,
the client's first. With `recursive = true` (the default) the chain is
walked from the right past every trusted address to the first one that is
not trusted, which is the client; with `recursive = false` the rightmost
address is taken, which is right when exactly one proxy adds to the
chain. A value that is not an address ends the walk and is never taken as
the client.

**The headers afterwards.** With `forwarded_headers = "keep"` (the
default) the configured headers stay in the request for the application,
and every other forwarding header is removed; with `"consume"` all of
them are removed and the application sees only the resolved values.
Request headers whose names contain an underscore are dropped whatever
the setting, so `X_Forwarded_For` can never reach an application as
`HTTP_X_FORWARDED_FOR`.

**The request's ID.** An `X-Request-ID` from a trusted peer, of 1 to 200
visible ASCII characters, is the request's ID: the access log, error
pages, the `X-Request-ID` response header and the application's
`muru.request_id` carry it, so the proxy's records and Muru's match.
From any other peer, or when it is not well formed, the edge makes its
own.

**The path prefix.** `X-Forwarded-Prefix` is the leading part of the
path the client asked for, so it is percent-decoded as the path is:
`/p%20x` gives `SCRIPT_NAME=/p x`, and the ASGI `path` begins with
`root_path`. A prefix with an encoded slash (`%2F`), a backslash, an
encoded NUL, a `%` that begins no escape or a `.` or `..` segment is not
applied. ASGI's `raw_path` has the prefix in front of it as the proxy
sent it.

**HTTPS.** A request forwarded with `X-Forwarded-Proto: https` counts as
secure: a virtual host that asks for HTTPS does not redirect it, and the
application sees `https`.

## A listener's own proxies

A node that serves the public on one listener and a load balancer on
another trusts the load balancer on its listener alone. A `[[listener]]`
entry takes a `proxy` table with the keys of `[proxy]`:

```toml
[[listener]]
address = "0.0.0.0:443"
tls = true

[[listener]]
address = "10.0.0.5:8080"

[listener.proxy]
trusted = ["10.0.0.0/8"]
headers = ["x-forwarded-for", "x-forwarded-proto"]
```

For the connections a listener accepts, its `proxy` table is used in
place of the whole `[proxy]` table: a key it leaves out has its default,
not the `[proxy]` table's value. Here nothing is trusted on port 443,
whatever address connects, and peers in `10.0.0.0/8` are believed on
port 8080. A listener with an empty table, `proxy = {}`, trusts nothing
on a node whose `[proxy]` table trusts some peers, and a listener
without the key has the `[proxy]` table.

A trusted proxy's connections are exempt from the per-client connection
share and are kept idle for `keep_alive_timeout_proxy`, as the
[connections guide](connections.md) describes, on the listeners where it
is trusted.

`muructl daemon reload` applies a changed `[proxy]` table and a changed
`proxy` table of a listener to the requests that arrive from then on.

A `[proxy]` table in a file given to `muructl apply` is refused; it
belongs in the daemon's own file, and a daemon whose table does not
parse refuses to start and says which entry is wrong.
