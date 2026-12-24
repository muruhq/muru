---
status: accepted
date: 2026-12-24
---

# ADR 0152: `http-errors` takes a class or one status, and `errors` leaves out 404

## Context and problem statement

[ADR 0150](0150-the-entry-errors-takes-one-of-two-kinds.md) gave the entry
`errors` two values, `4xx` and `5xx`, both of HTTP statuses alone. But
`errors` is `http-errors` and `websocket-errors` together, so it was more
than its two kinds, and each page had to say so. No single status could be
named without defining a filter, not even 404, the one most often in the
way. And `errors`, which someone names to see what is wrong, was on a
public server mostly the 404s of bots (issue 1442).

## Decision drivers

- A value should narrow the filter it is written on, with nothing to
  explain.

- What is asked for often should need no configuration.

- An entry must not become a language inside a string.

- `errors` should be worth reading as it is.

## Considered options

For the value:

- Leave `4xx` and `5xx` on `errors`.

- `http-errors` with `4xx`, `5xx` and a few chosen statuses, such as 404.

- `http-errors` with `4xx`, `5xx` or any one status from 400 to 599.

- `http-errors` with all that the `status` key takes, ranges too.

For `errors`:

- Every HTTP error and every WebSocket error.

- The same without 404.

- The same without 404 and other statuses that are often noise, such as
  401 and 429.

## Decision outcome

Chosen options: "`http-errors` with `4xx`, `5xx` or any one status from
400 to 599" and "the same without 404".

- **The value is of `http-errors`,** which is of HTTP statuses alone, so
  `http-errors:5xx` is a part of it and nothing else. `errors` takes no
  value.

- **Any one error status is taken.** 401, 403, 405, 429, 502, 503 and 504
  each have someone who wants them, so a list of chosen ones would have to
  be learned and would lack one. A number is no language. A range is
  refused, with a message that names the `status` key of a filter.

- **`errors` leaves out 404 and no other status.** A 401, a 403 or a 429
  can be the first sign of something broken, and each more that is left
  out makes `errors` harder to predict. Who has no use for one names it in
  the list of what to leave out.

- **`errors` is made of other entries:** `any_of` `http-errors` and
  `websocket-errors`, and `none_of` `http-errors:404`. `muructl filters`
  shows that.

- **`http-errors` stays every 4xx and 5xx,** so the literal set has a name
  as well.

### Consequences

- Good: `access_log_exclude = ["http-errors:404"]` works on every server.

- Good: with `keep = ["errors"]` a stream's limit on what it keeps is not
  used up by the 404s of bots.

- Bad: a 404 that is a fault, as after a wrong route or of a file that an
  application named and that is not there, is not in `errors`. It is still
  counted in the metrics, and `["errors", "http-errors:404"]` has it.

- Bad: `access_log = "errors"` writes less than it did.

## More information

Sections 11.2 and 11.12, issue 1442. Supersedes ADR 0150, and amends what
[ADR 0148](0148-a-request-filter-has-a-name-and-what-chooses-requests-takes-lists-of-them.md)
says of `errors` and of the entries that take a value.
