---
status: accepted
date: 2026-12-22
---

# ADR 0148: A request filter has a name, and what chooses requests takes lists of them

## Context and problem statement

The access log (section 11.2) chose what to write with a mode, a
threshold and a list of path globs that did not combine: `errors` took
the slow requests too, `slow` did something under one mode alone, and a
path was matched another way than everywhere else in Muru. The stream of
finished requests (section 11.12) needed the same choices and had none.
Six issues each asked for one more option, with rules of its own for
combining (issue 1422 takes their place).

## Decision drivers

- The log and the stream must say which requests in one way, and a
  request must match in both or in neither.

- What is asked for often should need no configuration.

- A mistake in what is looked at must never stop a start or a deploy.

- Nothing secret in a request may be read to choose it.

## Considered options

- Options one by one, each with its rule for combining.

- Entries with a key and a value, such as `status:502`.

- Filters with names, defined in configuration, and lists of names.

## Decision outcome

Chosen option: "filters with names, and lists of names". An entry with a
key and a value grows into a language inside a string, where a filter
says the same in the configuration's own form and can be used again.

- **A filter is a set of keys that must all hold,** read from the
  request's record alone: its path, method, host, client class,
  application, virtual host, worker group, status, reason, time, and how
  a WebSocket closed, and `any_of`, `all_of` and `none_of` over other
  filters. Paths, methods, hosts and classes are compared by the code
  that compares them for a requests rule.

- **Muru defines `errors`, `http-errors`, `websocket-errors` and
  `slow`,** and nobody can define them again, so they mean the same on
  every server. Only `slow` and `path` take a value in an entry.

- **Filters are defined at the three levels client classes have**
  ([ADR 0123](0123-the-configuration-model.md)), and the outermost
  definition of a name is the one in force. A project names its own
  filters and Muru's, so that it is whole by itself; what is for the node
  names the operator's and Muru's; what an operator writes for one
  application names any.

- **The path compared is the application's where the list or filter is
  tied to an application,** and the client's where it is tied to none.

- **A name nothing defines is a warning.** It matches no request and
  takes effect when something defines it. A rollback to a release that
  lacks a filter must not be stopped for a log line. Only a reader who
  asks for `strict` is refused, and only when its stream starts.

- **The edge resolves names, and the controller warns of them,** by one
  piece of code in `muru-common`. The controller could have sent the edge
  what each list comes to, but then each stream would have to be sent
  again whenever a definition changed.

- **`muructl logging access` is removed.** It changed for a while a log
  that others read, where `muructl requests --follow` shows one person
  what they ask for and changes nothing.

- **A reader of the requests in flight is told of changes,** not given
  the whole list in each batch: long responses would otherwise take every
  place in it.

### Consequences

- Good: one vocabulary for the log and the stream, and the errors of a
  busy server can be asked for before any sampling.

- Good: each filter in use is tried once for a request, whoever uses it.

- Bad: the access log's settings change form, with nothing kept of the
  old one. `access_log = 'errors'` stays valid and no longer has the slow
  requests.

- Bad: a path glob on part of a segment, such as `*.png`, can no longer
  be said.

- Bad: nobody can make the log write more for a while without changing
  its configuration, and a reader of the stream that falls behind misses
  records.

## More information

- Issue 1422. Sections 4.6, 4.14, 11.2 and 11.12 of the specification.

- [ADR 0109](0109-a-requests-rule-says-what-some-requests-may-do.md)
  for the path patterns.
