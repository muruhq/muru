---
status: accepted
date: 2026-12-05
---

# ADR 0117: muructl cert manages the certificate store

## Context and problem statement

The certificate store (ADR 0115) holds the development certificate, and
a host, a listener and a run can name any entry of it as `certs:NAME`
(ADR 0116). Nothing put an entry there but Muru's own issuing of
`localhost`: a certificate for another name, such as `shop.test` for an
OAuth callback, meant running mkcert by hand and copying its files
under the right names. Nothing said what the store held, and nothing in
Muru said when any certificate expires, the files hosts name in
production included. How are the store's entries made, seen and
removed, and whose store does a command work on? Section 13.1,
appendices A and B; issue 1196.

## Decision drivers

- The daemon is the one writer of its own store, and the edge serves
  what the store holds.

- A developer with no daemon manages the store `muructl run` uses.

- Muru never rewrites a certificate it did not issue.

- An entry obtained with ACME (issue 133) fits later with no change to
  the commands or the references.

## Considered options

- A `muructl cert` command over the admin API's certificate resource,
  falling back to the files when no daemon runs.

- A command that only ever works on the files, as `muructl secret`
  does.

- No command: the store is a directory, and certificates are files.

## Decision outcome

Chosen option: "a command over the certificate resource, falling back
to the files", because the daemon holds the certificates the edge
serves in memory, and a change made behind it would be served only
after the next reload. `muructl cache` already works this way on the
daemon's re-creatable data.

Entries have a kind, kept in the entry's record. `managed` is the
development certificate. `created` is issued by `muructl cert create`
for exactly the names given, by the mkcert authority when there is one
and self-signed otherwise, valid for a year and not renewed: issuing it
again is the same command. `added` is a copy of a chain and key the
user has, checked to go together, which Muru never rewrites; a pair
with no record is `added`, so files copied in by hand before this
command existed are safe. `create` replaces only a created entry and
`add` only an added one, and both refuse `localhost`.

`remove` is refused while a host or a listener names the entry, since
the daemon would otherwise fail its next reload. `localhost` may be
removed: it is issued again when next asked for.

`list` gives the store's entries and also the certificates hosts and
listeners name by their files, so that one command answers "what is
served, and when does it expire" for a node whose certificates are all
outside the store. A certificate within 30 days of expiry is marked,
the window the development certificate is renewed in.

The commands are local-only: `add` reads files on this machine, and the
fallback works on this machine's files.

### Consequences

- Good: a certificate for a name of the developer's choosing is one
  command and one line of configuration.

- Good: expiry is visible for every certificate a daemon serves.

- Bad: a created entry is not renewed by Muru; it is marked when it is
  near expiry and created again by hand.

- Bad: an added entry is a copy and goes stale when the original is
  renewed, which the command says, pointing at naming the files
  instead.

- Neutral: three RPCs are added to the admin API, which a development
  run answers as needing the daemon.

## More information

Related: [ADR 0115](0115-certificates-are-kept-in-a-store-in-the-state-directory.md)
and [ADR 0116](0116-a-certificate-is-named-as-files-or-an-entry-of-the-store.md).
