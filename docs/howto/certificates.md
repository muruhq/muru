# Managing certificates

`muructl cert` manages the certificate store: it lists every
certificate that is served and when each expires, issues certificates
for names of your choosing, and copies certificates you already have
into the store. A certificate in the store is named `certs:NAME`
wherever a certificate is named: a virtual host's `tls`, a listener's
`tls`, and `--tls-cert` of `muructl run`.

## The store

The store is the `certs` directory of a state directory. Each entry is
a pair of PEM files, `NAME.pem` (the certificate chain, leaf first) and
`NAME-key.pem`, with a record of its kind in `NAME.toml`.

With a daemon running, the commands work on that daemon's store,
through the daemon. With none, they work on the store in your user
state directory (`~/.local/state/muru` on Linux, `~/Library/Application
Support/muru` on macOS, or `MURU_STATE_DIR`), which `muructl run` and a
user daemon share. `--system`, `--instance` and `--state-dir` choose
another daemon's, as they do for other commands.

An entry has one of three kinds:

| Kind | What it is |
|---|---|
| `managed` | The development certificate, the entry `localhost`, which Muru issues and reissues itself |
| `created` | A certificate `muructl cert create` issued for the names it was given |
| `added` | A certificate copied in by `muructl cert add`, or a pair of files put in the directory by hand; Muru never rewrites it |

## Listing what is served

```console
$ muructl cert list
certificate store /home/dev/.local/state/muru/certs
NAME               NAMES                                                    ISSUER             EXPIRES                    KIND     USED BY
localhost          localhost,127.0.0.1,::1,shop.localhost,*.shop.localhost  mkcert dev@laptop  2027-12-05                 managed  listener 127.0.0.1:9443, muructl run
shop-test          shop.test,*.shop.test                                    mkcert dev@laptop  2027-12-05                 created  host shop
/etc/tls/blog.pem  blog.example.com                                         R11                2026-12-20 (expires soon)  files    host blog
```

The list has the store's entries, then every certificate a host or a
listener names by its files, with no entry name and the kind `files`.
`USED BY` gives the hosts and listeners that name the certificate, and
`muructl run` for the development certificate of your own store. A
certificate within thirty days of its expiry is marked `(expires
soon)`, and one past it `(expired)`. A certificate that cannot be read
is listed with the reason.

`muructl cert show NAME` gives one entry in full:

```console
$ muructl cert show shop-test
name         shop-test
kind         created
names        shop.test, *.shop.test
subject      O=muru development certificate, CN=muru development certificate
issuer       O=mkcert development CA, OU=dev@laptop, CN=mkcert dev@laptop
valid from   2026-12-05
expires      2027-12-05
certificate  /home/dev/.local/state/muru/certs/shop-test.pem
key          /home/dev/.local/state/muru/certs/shop-test-key.pem
used by      host shop
```

A certificate with a chain has a `chain` line for each certificate
after the first. Both commands take `--json`.

## Creating a certificate for other names

`muructl cert create` issues a certificate for names other than
`APP.localhost`: a name in `/etc/hosts`, a callback address an OAuth
provider has registered, or a domain whose cookies are shared across
its subdomains.

```console
$ muructl cert create shop-test --name shop.test --name '*.shop.test'
created shop-test for shop.test, *.shop.test, issued by the mkcert authority in /home/dev/.local/share/mkcert
```

The certificate is issued by the local mkcert authority when one is
installed, and is self-signed otherwise, as the development certificate
is; [HTTPS in development](https.md#trusting-the-certificate) covers
trusting it. It is valid for a year. Name it where it is served:

```toml
[host.shop]
names = ["shop.test", "*.shop.test"]
tls = "certs:shop-test"
```

Creating an entry again issues it again, for the names given then.
When a host or a listener of the daemon names the entry, the daemon
gives the edge the new certificate at once, and the command says so.
The names of an entry are lower-case letters, digits, hyphens and dots.

## Adding a certificate you have

`muructl cert add` copies a certificate and its key into the store:

```console
$ muructl cert add partner --certificate partner.pem --key partner-key.pem
added partner, a copy of partner.pem
```

The files are refused when they cannot be read or do not go together.
Adding an entry again replaces it. The entry is a copy, and does not
change when the original does. For a certificate that an ACME client
such as certbot renews in place, name its own files instead, with `tls
= { certificate = "...", key = "..." }`, and the daemon picks up each
renewal at its [reload](virtual-hosts.md#renewed-certificates).

## Removing a certificate

```console
$ muructl cert remove partner
removed partner
```

An entry that a host or a listener names is kept, and the command names
them:

```console
$ muructl cert remove shop-test
muru: error: the certificate shop-test is named by host shop; name another there first
```

The development certificate may be removed, and is issued again when a
run or a daemon next needs it.

## The reserved name

`localhost` is the development certificate's name. `create` and `add`
refuse it, and Muru keeps the names it covers itself:
[HTTPS in development](https.md#certificates) has how.
