---
status: accepted
date: 2026-12-23
---

# ADR 0151: What a stream keeps from sampling is a part with its own limit and count

## Context and problem statement

A reader of `WatchRequests` (section 11.12) that shows a busy server asks
for a sample, which is even, so the few requests that matter most are
left out as often as any other. `mark` counts them and does not send
them, and `any_of` sends them and nothing else. A list `keep` names
requests that are not sampled with the rest (issue 1439). What is sent is
then no even sample of what matched, and a reader has to be able to undo
that.

## Decision drivers

- A reader must be able to work out the rate of both parts from each
  batch, also from one cut short.

- A burst of errors must not take the place of the traffic, nor the
  traffic that of the errors.

- A stream without the list must send what it did.

- A reader must be able to tell a Muru that does not know the list.

## Considered options

- Two streams, which the reader matches up.

- A weight on each request sent.

- One list whose requests are a part with a limit and a count, and a flag
  on each of them.

## Decision outcome

Chosen option: "one list whose requests are a part with a limit and a
count". A weight would have to be worked out for each batch, and an
interval of which none was sent would have nothing to carry it.

- **A request is of one part,** and stays of it: one that the limit of
  the kept has no room for is not offered to the sample.

- **`one_in` counts the others alone,** so that every Nth of them is sent
  whatever comes between them.

- **The count of the kept has presence.** It is in every batch of a call
  that has the list, so its absence says that the list was not known.

- **A limit of 0 is none,** as for `max_per_second`. A batch that such
  requests fill is sent early and none is left out.

- **A batch sent early has its time's share of the limits,** and so has
  the one that ends the interval. Each would otherwise have the whole
  quarter of a second's, and the rate would go over what was asked for.

- **Where two limits do not fit in a batch,** the others are left out
  before the kept, down to none.

### Consequences

- Good: every error is sent beside a picture of the traffic, on one
  stream.

- Good: no cost could be measured. In a Linux virtual machine, one worker
  at about 18,000 requests a second and a stream with `max_per_second` of
  250, the CPU time of the server for each request with `keep` was 0.97 of
  that without it when 1% of the requests matched, and 1.01 when half did,
  of which 78,000 were sent in 11 seconds. These are medians of 20 pairs,
  whose middle halves ran from 0.88 to 1.10, so a cost under a few percent
  would not show. What the reader spends on more records is not in them.

- Bad: an estimate that takes `matched` over all that was sent, as a
  reader without the list makes it, is wrong with it.

- Bad: without `keep_per_second`, a server that answers nothing but
  errors sends them all.

## More information

Section 11.12, issues 1439 and 1435, and [ADR
0148](0148-a-request-filter-has-a-name-and-what-chooses-requests-takes-lists-of-them.md)
for the lists.
