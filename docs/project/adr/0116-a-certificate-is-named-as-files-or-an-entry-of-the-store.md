---
status: accepted
date: 2026-12-05
---

# ADR 0116: A certificate is named as files or as an entry of the store

## Context and problem statement

Under the daemon a certificate belonged to a virtual host, as two
paths, and a listener had only `tls = true`, which serves the
certificates of the hosts on it; a TLS listener with no host that has a
certificate refused every handshake. HTTPS under a user daemon in
development therefore took three steps that existed only to get a
certificate: a `muructl run --https` to issue one, a TLS listener in
the daemon's file, and a host naming the files by absolute path. The
daemon could not use the certificate store (ADR 0115), and a project
deployed with no hosts could not be reached over TLS at all. How is a
certificate of the store named, and what does a listener with no host
certificate serve? Section 4.3 and appendix C; issue 1195.

## Decision drivers

- One way to name a certificate, wherever one is named.

- Nothing that works today changes.

- A user daemon serves its applications over HTTPS at their automatic
  names (ADR 0114) with nothing declared.

- A reference is as checkable, and as renewable, as a path.

## Considered options

- `"certs:NAME"` beside the `{ certificate, key }` table, on a host, a
  listener and `muructl run`.

- `tls = "development"` on a listener, or a separate
  `default_certificate` key.

- `certs:NAME.pem` as a place reference for each file.

## Decision outcome

Chosen option: "`certs:NAME` beside the table, in every place", because
a listener's `tls` taking the forms a host's takes is one way of naming
a certificate where the others are two. A certificate is always a pair,
so naming the entry once is simpler than a reference for each file, and
it leaves room for an entry that is not two files Muru was handed, such
as one obtained with ACME (issue 133).

A host's `tls` is `"certs:NAME"` or the table. A listener's `tls` is
`true`, `false`, `"certs:NAME"` or the table; with a certificate TLS is
on, and the certificate is the listener's own. The edge chooses, among
the hosts on the listener: the host the name asks for, the host that
names the address, the default host, then the listener's own, then the
first host's. The listener's comes after the default host because the
default host claims every name no other does. Before this decision a
connection that reached the listener's certificate was refused, or was
given the first host's, which is still what a listener with `tls =
true` does.

The store is the daemon's (ADR 0115). An entry that is not there is
refused where a missing file is: by an apply for a host, by the
daemon's start and reload for a listener. It is read again when files
are read again. Views and exports give the reference as written.

On a user daemon `certs:localhost` is the development certificate and
need not be there. While a host or a listener names it, the daemon asks
the store for `APP.localhost` and `*.APP.localhost` for every
application it has, when the set of applications differs from the one
it last asked for and at each reload. The store issues again only when
a name is missing, and the daemon then reads the pair again and sends
it to the edge. The system daemon refuses the reference, since it never
issues the development certificate.

`muructl run --tls-cert certs:NAME`, and `tls_cert` in the run table,
serve an entry of the user's store; `--tls-key` with it is refused.

### Consequences

- Good: a user daemon needs one line in its file for HTTPS, and a
  second project nothing more.

- Good: a listener can carry a certificate for clients that connect by
  address, with no host declared for it.

- Bad: asking the store runs `mkcert -CAROOT` and may issue a
  certificate inside the daemon's loop, when an application is added.

- Neutral: `tls` on a listener is no longer a boolean in the schema.

## More information

Related: [ADR 0056](0056-a-tls-connection-is-given-a-certificate-as-routing-chooses-its-host.md) for the order
certificates are chosen in, [ADR 0114](0114-a-user-daemon-answers-each-application-at-app-localhost.md)
and [ADR 0115](0115-certificates-are-kept-in-a-store-in-the-state-directory.md).
