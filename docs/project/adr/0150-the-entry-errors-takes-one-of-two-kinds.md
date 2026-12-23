---
status: superseded by ADR 0152
date: 2026-12-23
---

# ADR 0150: The entry `errors` takes one of two kinds, `4xx` or `5xx`

## Context and problem statement

`errors` matches 4xx and 5xx responses and failed WebSockets together. On
a public server the 404s of bots and the 401s of expired sessions can
outnumber the failures of the application by far, and it is those that
someone watching for a broken application wants. A filter with
`status = "5xx"` says so, but it has to be defined on each server first,
which a reader of the stream cannot do. [ADR
0148](0148-a-request-filter-has-a-name-and-what-chooses-requests-takes-lists-of-them.md)
lets only `slow` and `path` take a value in an entry (issue 1438).

## Decision drivers

- What is asked for often should need no configuration.

- An entry must not become a language inside a string.

- A name must mean the same on every server.

## Considered options

- Leave it to a filter that each server defines.

- More filters of Muru's own, such as `client-errors` and
  `server-errors`.

- A value for `errors`: any status, a range or a class, as the `status`
  key takes.

- A value for `errors`: `4xx` or `5xx` and nothing else.

## Decision outcome

Chosen option: "a value for `errors`: `4xx` or `5xx` and nothing else".
Two fixed words need nothing to be explained that the status codes do not
say already, and are no language. More names would each be one that no
filter may have any more, which a server may have defined.

- **`errors:4xx` and `errors:5xx` are of HTTP statuses alone.** Muru's
  own responses are among them, such as the 503 of a queue timeout. How a
  WebSocket closed is not: `websocket-errors` has that. One whose
  handshake was refused matches by the status it was refused with.

- **`errors` alone is what it was,** so it is more than the two together.

- **Any other value is refused,** with a message that names the two and
  the `status` key of a filter, which says anything finer.

- **They go wherever an entry goes,** the lists of a filter among them,
  and what uses one uses `errors`, as `slow:2s` is a use of `slow`.

### Consequences

- Good: the failures of an application can be asked for on any server.

- Bad: three entries take a value, and the next that is asked for has
  this one to point to. It has to be a fixed word that is asked for often.

## More information

Sections 11.2 and 11.12, issue 1438. Amends what ADR 0148 says of the
entries that take a value.
