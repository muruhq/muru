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
and `unix`, the peers of [a Unix socket listener](#a-proxy-on-a-unix-socket). `headers` lists the header types to apply from a trusted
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

## A proxy on a Unix socket

A front proxy on the same machine can reach the daemon on a Unix socket.
A listener's `address` is then `unix:` and the socket's path, or a bare
name:

```toml
[[listener]]
address = "unix:http.sock"
group = "www-data"

[listener.proxy]
trusted = ["unix"]
headers = ["x-forwarded-for", "x-forwarded-proto", "x-forwarded-host"]
```

| Address | The socket |
| --- | --- |
| `unix:NAME` | `NAME` in the directory `l` of the daemon's runtime directory: `/run/muru/l/http.sock` for a system daemon. A name is 1 to 29 characters of `a` to `z`, `0` to `9`, `.`, `_` and `-`, and does not start with a dot |
| `unix:/absolute/path` | that path, in a directory that exists already |

Any other relative path is refused, and so is a path longer than a
socket's address holds, 103 bytes on macOS and 107 on Linux.

Three keys beside the address say who may connect:

| Key | Default | Meaning |
| --- | --- | --- |
| `owner` | the service user, or the daemon's own user when it is not root | the user that owns the socket, as a name or a number |
| `group` | the owner's group | the socket's group: the one the proxy's user is in |
| `mode` | `"0660"` | the socket's mode, in octal |

A daemon that is not running as root sets a group it belongs to and a
mode, and refuses another `owner`. The keys are refused on a listener
with an `IP:PORT` address, and `tls` is refused on a Unix socket.

Wherever Muru names the listener it gives `unix:` and the socket's whole
path, which is what the proxy's configuration needs:

```console
$ muructl status
serving  unix:/run/muru/l/http.sock
```

`muructl daemon start`, the daemon's log, `muructl status --json` and
`muructl instance list` show the same, and `muructl daemon config show
--full` shows the address as written with the socket it is beside it.
For nginx:

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ""      "";
}

upstream muru {
    server unix:/run/muru/l/http.sock;
    keepalive 64;
}

server {
    listen 80;

    location / {
        proxy_pass http://muru;
        proxy_http_version 1.1;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

The `upstream` block with `keepalive` has each nginx worker process keep
up to 64 idle connections to the socket open and send requests on them.
Connections are kept only with `proxy_http_version 1.1` and a
`Connection` header that is empty, which the `map` gives every request
but a WebSocket's: that one is passed its `Upgrade` and `Connection:
upgrade` headers. Without the `upstream` block nginx opens a connection
to the socket for every request and closes it after the response.

The proxy has to close an idle connection before Muru does, so that it
never sends a request on a connection Muru is closing. Muru keeps an
idle connection on a Unix socket listener, or from a peer in `trusted`,
for [`keep_alive_timeout_proxy`](connections.md), 75 seconds unless
set. nginx keeps an idle connection to an upstream for its
`keepalive_timeout`, 60 seconds unless set in the `upstream` block, so
the two defaults fit. When either is changed, keep nginx's the shorter.
A proxy that reaches Muru over TCP and is not in `trusted` has its idle
connections closed after `keep_alive_timeout`, 20 seconds, and sooner when
[connections run short](connections.md#when-connections-run-short).

**Trust.** `unix` in `trusted` is every connection that arrives on a
Unix socket listener. `loopback`, `private`, an address and a range are
TCP peers alone, so `trusted = ["loopback"]` does not trust a socket's
peers, and nothing is trusted until `unix` is listed. `unix:` with a
colon is refused. Who can connect at all is decided by the socket's
owner, group and mode.

**What the application sees.** A connection on a socket has no address.
When its headers are trusted, the client is what they give and
`muru.proxy_addr` is the listener's name, `unix:/run/muru/l/http.sock`.
When they are not, `REMOTE_ADDR` is `127.0.0.1` with `REMOTE_PORT` `0`
(ASGI: a `client` of `("127.0.0.1", 0)`), and the access log's client is
`127.0.0.1`. The socket has no port either: `SERVER_PORT` (ASGI: the
port of `server`) is the port a trusted `X-Forwarded-Port` gives, and
otherwise the default port of the request's scheme, `443` for `https`
and `80` for `http`. `SERVER_NAME`, when the request matched no virtual
host, is the request's host without its port.

**Rules by address.** A client that is a socket's peer, its headers not
trusted or giving no client, is `unix` to the rules that match a
client's address too: `addresses` and `address_list` of a [client
class](client-classes.md), and `exempt_addresses` of a [maintenance
window](error-pages.md). `loopback`, `127.0.0.1` and a range do not
match it. Under a [rate limit](client-classes.md)'s `address` key such
clients share one bucket of their own.

**Connections.** Every connection on a Unix socket listener has a
proxy's [share of connections and keep-alive timeout](connections.md),
whether or not its headers are trusted.

**HTTP/2.** A listener's `h2c` key takes `unix` for a socket's peers:
left out, a proxy may speak HTTP/2 without TLS; `h2c = []` serves
HTTP/1.1 alone.

**The socket file.** The daemon makes the socket when it starts and
keeps it across `muructl daemon restart`, an upgrade and a replacement
of the edge, so the proxy's connections are not refused while the daemon
is away. `muructl daemon stop --shutdown` removes it, and so does a
`muructl daemon reload` after the listener is taken out of the file. A
socket file left by a daemon that was killed is replaced at the next
start. A socket something still answers on is not taken: the daemon
refuses to start and names it. A file at the path that is not a socket
is never removed.

A Unix socket listener gives an application no URL of its own: `muructl
open` and the URLs `muructl status` lists come from the `IP:PORT`
listeners.

Under `muructl serve`, `--listen unix:/PATH` does the same for a proxy
in the same pod, as the [containers guide](containers.md#a-proxy-in-the-same-pod)
shows.

`muructl daemon reload` applies a changed `[proxy]` table and a changed
`proxy` table of a listener to the requests that arrive from then on.

A `[proxy]` table in a file given to `muructl apply` is refused; it
belongs in the daemon's own file, and a daemon whose table does not
parse refuses to start and says which entry is wrong.
