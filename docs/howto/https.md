# HTTPS in development

```
muructl run app:application --https
```

serves HTTPS on port 8443 next to HTTP on 8080. The TLS connection also
carries HTTP/2, which browsers only use over TLS, so this is the way to
test HTTP/2, Secure cookies, `wsgi.url_scheme == "https"` and anything
that behaves differently behind TLS. Every flag on this page has a key in
the project's run table, `https`, `https_only`, `https_port`, `hosts`,
`tls_cert` and `tls_key`, so a project that is always served over TLS
needs no flag; [settings for muructl run](run-settings.md) has the table.

Under the daemon, certificates belong to virtual hosts and TLS listeners
serve them by name: see [virtual hosts and TLS](virtual-hosts.md). A user
daemon serves the development certificate too: see [HTTPS under a user
daemon](#https-under-a-user-daemon). [Developing locally with
Muru](local-development.md) has the names, ports and certificates of a
run and a user daemon together.

## Certificates

With no certificate given, muructl issues one development certificate
and keeps it in the certificate store, `certs/` in your user state
directory (`~/.local/state/muru` on Linux, `~/Library/Application
Support/muru` on macOS, or `MURU_STATE_DIR`), as `localhost.pem` and
`localhost-key.pem`. The certificate is not cache: a browser or the
system may trust it, and no `muructl cache` command removes it.

It covers `localhost`, `127.0.0.1` and `::1`, and for each application
that is run its own name and every name one label under it:
`shop.localhost` and `*.shop.localhost` for an application named
`shop`. The application's name is the one the run is labelled with:
`app` in the project's `[tool.muru]` table, else the project's name,
else the entrypoint's top-level module.

The one certificate is shared by every run. A run of another project
adds its names to it, and no run reissues it while it carries the names
that run asks for, so two projects never replace each other's
certificate. It is issued again when a name is missing, when the
authority changes, and within thirty days of its expiry, when it is
issued for the names asked for in the last ninety days.

`muructl cert list` shows the certificate with its names and its
expiry, and `muructl cert create` issues a certificate for names other
than these: [Managing certificates](certificates.md) has both.

## The address of a run

A run is shown at its application's own name:

```
muru: shop is at https://shop.localhost:8443/
```

`--open` and `muructl open` open that address, and `muructl open --list`
lists `localhost` beside it. Browsers resolve every name ending in
`.localhost` to this machine with no `/etc/hosts` entry, and they keep
cookies by host name and not by port. At `shop.localhost` a project has
cookies of its own, where every project served at `localhost` shares
one set, so that a session or CSRF cookie of one is sent to the next. A
run and a daemon that serve the same application share its name and so
its cookies.

`https://alice.shop.localhost:8443/` reaches the run too, under the
same certificate, for an application that serves a site for each
subdomain. No certificate covers `*.localhost`: browsers do not reliably
accept a wildcard directly under `localhost`.

## Trusting the certificate

**Trusted, with mkcert.** If [mkcert](https://github.com/FiloSottile/mkcert)
is installed and `mkcert -install` has been run, the certificate is issued
by its local authority and browsers and curl trust it with no warning. The
terminal says so:

```
muru: certificate for localhost, 127.0.0.1, ::1, shop.localhost, *.shop.localhost issued by the mkcert authority in /Users/you/Library/Application Support/mkcert (created, /Users/you/Library/Application Support/muru/certs/localhost.pem)
```

muructl finds the authority through `CAROOT` in the environment, then
`mkcert -CAROOT`, then mkcert's default location.

**Self-signed, without.** Otherwise the certificate signs itself and the
browser warns until it is trusted; the terminal says how:

```
muru: self-signed certificate for localhost, 127.0.0.1, ::1, shop.localhost, *.shop.localhost (created, ...); browsers will warn until it is trusted
muru: for a trusted certificate install mkcert (https://mkcert.dev), run mkcert -install and start again
```

For curl, `--cacert ~/.local/state/muru/certs/localhost.pem` trusts it
directly.

**Extra names.** `--host api.test` adds a name to the certificate;
repeat it for more. The first `--host` name is the one shown and opened,
ahead of the application's own.

**Your own certificate.** `--tls-cert cert.pem --tls-key key.pem` serves
those files instead, and implies `--https`. A relative path is taken from
the project (`--chdir` or the directory given), not from where `muructl`
runs.

**A certificate of the store.** `--tls-cert certs:NAME` serves the entry
`NAME` of the certificate store, the pair `NAME.pem` and `NAME-key.pem`
in `certs/` of the user state directory. The entry holds both files, so
`--tls-key` is not given with it. In the run table it is `tls_cert =
"certs:NAME"`.

## HTTPS under a user daemon

A user daemon serves the same development certificate on a TLS listener
that names it, in the daemon's file:

```toml
[[listener]]
address = "127.0.0.1:9080"

[[listener]]
address = "127.0.0.1:9443"
tls = "certs:localhost"
```

After `muructl daemon restart`, every application the daemon serves is
reached over HTTPS at its own name, with no host declared:

```console
$ muructl deploy shop
muru: release shop@r1 is ready and serving
muru: shop is at https://shop.localhost:9443/
```

The daemon asks for `APP.localhost` and `*.APP.localhost` for each of
its applications, so the one certificate covers a run of the project
and the daemon's release of it alike, and the two share the
application's name and its cookies. A deploy of an application the
certificate does not yet cover issues it again with the new names.
[Virtual hosts](virtual-hosts.md#tls) has the forms a listener's and a
host's `tls` take.

## HTTPS only

```
muructl run app:application --https-only
```

keeps the HTTP listener but answers every plain request with a `307` to
the same path on the HTTPS port. The redirect is temporary and never
cached, so a later run without TLS on the same port is unaffected.

## Ports

`--https-port` changes the port, and `--port auto` picks free ports for
both and prints them.

## What the application sees

Over HTTPS the environ has `HTTPS = "on"`, `wsgi.url_scheme = "https"`,
and `muru.tls` with the protocol version, cipher, the name the client
asked for, the negotiated application protocol and the JA4 fingerprint
of the client's TLS ClientHello; the
[environ reference](../reference/wsgi-environ.md) lists them.

Do not send `Strict-Transport-Security` from the application in
development. Browsers apply it per host name, so an HSTS header on
`localhost` affects every other local server for its `max-age`. Muru warns
once if it sees one.
