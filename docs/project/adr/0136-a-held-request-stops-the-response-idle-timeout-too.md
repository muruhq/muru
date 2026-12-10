---
status: accepted
date: 2026-12-10
---

# ADR 0136: A held request stops the response idle timeout too

## Context and problem statement

ADR 0135 has the worker tell the edge, with a HOLD frame, when a
debugger holds a request, and the edge stop the request deadline's
clock meanwhile. It sent the frame only before the response head,
because the deadline bounds only the wait for the head, and listed what
that left as a cost: a breakpoint in code that streams a response body,
after the head, was still under the response idle timeout. So a
generator that yields a piece and then reaches `breakpoint()`, or a
session that steps from before the head into the body, had its response
cut when no body frame came for `response_idle_timeout`, 60 seconds by
default, and the client saw a truncated body while the worker waited on
(issue 1283). The idle timeout is the same kind of clock as the
deadline, the edge's judgement that the application has gone quiet, and
a person at a debugger is not that.

## Decision drivers

- One rule for a held request: none of the edge's clocks on the
  application runs while a debugger holds it.

- No new frame and no new negotiation.

## Considered options

- Send HOLD after the head as well, and have the edge wait for the next
  body frame with no idle timeout while the request is held.

- Leave it, and document that a breakpoint in streaming code needs a
  longer `response_idle_timeout`.

## Decision outcome

Chosen option: "send HOLD after the head as well", because the frame,
its negotiation and the worker's bookkeeping are all there already.

- **The worker sends HOLD until the response ends.** Before the head
  and after it, on a response that is not an upgrade and not answered
  with a path or descriptor hint, which has no body from the worker to
  wait for.

- **The edge keeps what it was told across the head.** A request held
  when its head arrives is still held as its body is read, so a session
  that steps through `start_response` into the body is covered.

- **No idle timeout while held.** The edge's wait for the next body
  frame has no timeout while the request is held, and the timeout
  starts afresh, whole, when the request is let go: it is a bound on
  each wait, not a budget, so there is nothing to give back.

- **A response the edge has stopped reading ignores the frame.** One
  being drained after the client went away takes a HOLD frame for
  nothing.

### Consequences

- Good: a breakpoint anywhere in a WSGI request, streaming code
  included, answers its request in full.

- Bad: the client's connection is kept for as long as the hold, now
  after the head too. The worker bounds it as before: the breakpoint's
  timeout, then the session's limits.

## More information

Sections 5.2, 5.5, 7.6 and 11.7. Issue 1283.
[ADR 0135](0135-the-worker-tells-the-edge-when-a-debugger-holds-a-request.md)
for the frame; its "only before the head" and the consequence that
names the response idle timeout are what this record replaces.
