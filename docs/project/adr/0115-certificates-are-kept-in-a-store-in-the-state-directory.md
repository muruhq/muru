---
status: accepted
date: 2026-12-05
---

# ADR 0115: Certificates are kept in a store in the state directory

## Context and problem statement

`muructl run --https` issued a development certificate as
`certs/dev.pem` in the user cache directory, for `localhost`,
`127.0.0.1`, `::1` and the `--host` names. Three things were wrong. A
certificate a browser or the system trusts is not cache, which `muructl
cache clear` admitted by keeping it unless `--certs` named it, and the
certificates to come, those a user creates or adds and those a daemon
obtains, cannot be re-created on demand at all. It covered no name of
the application, so `https://shop.localhost:8443/` failed its check
without `--host`, and every project was shown at `localhost`, where
they share one set of cookies. And nothing but a run could use it.
Where are certificates kept, what does the development certificate
cover, and who may rewrite it? Sections 13.1, 13.8 and 4.3; issue 1194.

## Decision drivers

- What is trusted is not removed by clearing a cache.

- One place for every kind of certificate, which a run and a daemon
  both read.

- A project's run works over HTTPS at its own name with no flag.

- Two users of the development certificate never undo each other's
  work.

## Considered options

- A certificate store in the state directory, with one development
  certificate whose names grow.

- A certificate for each user of it (`dev.pem` for runs, `daemon.pem`
  for a user daemon).

- Keeping the certificates in the cache.

- A `*.localhost` wildcard in the development certificate.

## Decision outcome

Chosen option: "a store in the state directory, with one development
certificate whose names grow". A pair for each user needs two files
and two reserved names and gains nothing over one certificate. The
cache is meant to be removable. A wildcard directly under `localhost`
is a wildcard over a top-level name, which browsers do not reliably
accept and mkcert warns of, while `*.shop.localhost` is accepted
everywhere.

The store is `certs/` in a state directory, beside `secrets/`: the
user state location for `muructl run` and a user daemon, a daemon's
own state directory for any other, a named instance's for that
instance. An entry is `NAME.pem` (the chain, leaf first) and
`NAME-key.pem`, with `NAME.toml` recording its kind. This decision adds
the kind `managed`; `created` and `added` come with `muructl cert`
(issue 1196). Muru rewrites only entries it issued.

The development certificate is the entry `localhost`, a reserved name.
It carries `localhost`, `127.0.0.1` and `::1` and the names its users
ask for. A run asks for `APP.localhost` and `*.APP.localhost`, the
application named as the edge labels it, and its `--host` names. It is
issued by the mkcert authority when there is one and self-signed
otherwise.

It is reused while it carries every name asked for. When a name is
missing, or the authority has changed, it is issued again with every
name it had and the new ones. When it is within 30 days of its expiry
it is issued for the names asked for then and those asked for in the
last 90 days: the record keeps when each name was last asked for,
written again at most once a day so that most runs write nothing. An
exclusive lock on `certs/.lock` is held from reading the record to
writing the files, which are replaced by rename.

A run on a loopback or wildcard address is shown and opened at
`APP.localhost`, after a `--host` name and before `localhost`. Cookies
are kept by host name and not by port, so each project has its own.

The cache holds no certificates: `muructl cache list` does not list
them and `muructl cache clear` has no `--certs`. A `certs` directory
left in the cache is not moved, since a certificate is issued on first
use; a clear removes it with the rest. The system daemon never issues
the development certificate.

### Consequences

- Good: HTTPS works at `shop.localhost` and under it with no flag, and
  projects stop sharing cookies.

- Good: a user daemon can serve the same certificate (issue 1195).

- Bad: the certificate is issued again the first time each project is
  run, and a self-signed one must then be trusted again; with mkcert
  nothing is asked of the user.

- Bad: a certificate trusted from the cache directory is left behind
  and a new one issued.

- Neutral: the 90 days are a constant, not a setting.

## More information

Related: [ADR 0024](0024-ring-tls-provider.md) for the keys.
Issue 133 plans its ACME certificates and account keys in the same
store.
