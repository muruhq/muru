---
status: accepted
date: 2026-12-07
---

# ADR 0124: A request body without a length, or with a content coding, reaches an application only where it asks for it

## Context and problem statement

Two kinds of request body are not what most applications expect, and
section 4.6 of the specification passed both on as though they were.

A body sent without a length (chunked over HTTP/1.1, or with no
`content-length` over HTTP/2 and HTTP/3) was read whole into memory by
the edge, which then gave the application a `CONTENT_LENGTH` for it. The
specification named a `chunked_body` setting of `buffer`, `stream` or
411, with `buffer` the default, and only the default was built. Every
such request held up to `max_body_size` of memory for as long as the
client took, with no idle timeout (issue 1230).

A body with a `Content-Encoding` went to the application as the client
sent it: the encoded bytes, their length and the header. Few frameworks
decode a request's content coding, so a compressed form was misread
with nothing to say why; `max_body_size` bounded the encoded size, so an
application that did decode had no protection from a small body that
expands; and an upload the edge stored (section 4.11) was the encoded
bytes with digests of them. The specification had one line, in the
section on response compression, for a route's `decompress_requests`.

What should the edge do with each, by default and when asked?

## Decision drivers

- An application is never given a body in a form it has not said it
  reads. A body it cannot read is refused with a status that says why.

- The edge holds no body in memory on a client's behalf beyond what
  streaming needs, and a decoded body least of all, since a few hundred
  kilobytes can decode to the whole of `max_body_size`.

- A WSGI application has to be able to trust that a body it read to the
  end was the whole body.

- An HTTP upstream decides for itself what it takes; the edge is a
  proxy there.

## Considered options

- Keep buffering a body without a length, and add the idle timeout.

- Refuse a body without a length unless the application asks for it,
  and then pass it on as it arrives, with no length.

- Buffer to disk above a threshold, and give a length.

- For a content coding: a boolean that decodes, as the specification
  had it; or a setting with three values, refuse, decode and pass.

## Decision outcome

Chosen: refuse by default, and stream or decode where the application
asks.

- **`chunked_body`** (issue 1231) is a key of a requests rule and of a
  route to an application, the route's in place of the rules'. `reject`,
  the default, answers 411 `length_required` before any of the body is
  read. `stream` sends the body to the worker as it arrives: no
  `CONTENT_LENGTH`, `wsgi.input_terminated` true, ASGI's `more_body`
  until the end; `max_body_size` is counted on the way and the idle
  timeout applies. There is no buffering value. An upload rule or route
  receives a body without a length into its spool as before, and
  refuses the key.

- **A body cut short is an error to a WSGI application** (issue 1234).
  When a body stops before its end (the client went away or stopped
  sending, the chunked encoding broke, or a streamed body passed
  `max_body_size`), a read of `wsgi.input` raises `OSError` where it
  used to return the end of the body. The edge's answer (408, 400 or
  413) replaces whatever the application made of the part it had.
  Without this, streaming with no length could not be offered: there
  would be nothing to tell a truncated body from a whole one.

- **An upstream route** (issue 1232) passes a body without a length to
  the upstream as it arrives, chunked to an HTTP/1.1 upstream, with no
  setting.

- **`request_encoding`** (issue 153) is a key of a requests rule and of
  a route to an application. `reject`, the default, answers 415
  `unsupported_encoding` with `Accept-Encoding: identity`. `decode` has
  the edge decode one coding of gzip, zstd or br, with `max_body_size`
  bounding the decoded size; the decoded body reaches the application
  as a streamed one does, or is what an upload stores and hashes.
  `pass` gives the application the body and the header as sent, for one
  that decodes its own. An upstream route always passes.

### Consequences

- Good: the default is safe. An application gets 411 or 415 answered
  for it instead of a body it would misread, and the edge holds no
  whole body in memory for a request to an application.

- Good: `max_body_size` bounds what the application is given, decoded
  or not, so a decompression bomb stops at the limit.

- Bad: behaviour changes. Clients that sent chunked or compressed
  bodies to an application that never asked for them are refused until
  it does.

- Bad: a framework that reads only `CONTENT_LENGTH` (Django under WSGI)
  cannot take a streamed or a decoded body except through an upload
  rule. Buffering to disk above a threshold, which would serve it, is
  left until something needs it.

- Neutral: an internal redirect with `X-Muru-Redirect-Method: preserve`
  kept a body only because the edge had buffered it. With nothing
  buffered the header is removed (issue 1235): a redirect's sub-request
  is always a GET with no body, and redirection that keeps the body is
  left to rewriting done before the application is called (issue 1173).

## More information

Sections 4.6, 4.11 and 4.13 of the specification. Issues 153, 1230,
1231, 1232, 1233, 1234 and 1235.
