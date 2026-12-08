---
status: accepted
date: 2026-12-08
---

# ADR 0125: One set of keys for a request the edge makes, and names that say what they describe

## Context and problem statement

An application sometimes receives a request the client did not send,
because the edge made it: the sub-request of an internal redirect
(section 4.10), a request for an error page (section 4.12), or an
authentication check (section 4.16). Each said so in its own words. A
redirect and an error page request carried `muru.internal` with the CGI
names `REDIRECT_URL`, `REDIRECT_QUERY_STRING` and `REDIRECT_STATUS`,
the last meaning two things. An authentication check carried
`muru.internal` and `muru.auth_request`, with `muru.original_method`,
`muru.original_uri` and `muru.original_host`, and the same values as
`X-Original-*` headers whether the handler was an application or an
upstream. Since issue 1235 a redirect turns a POST into a GET, and
nothing told the target what the method had been. Path rewriting from
configuration (issue 1173) would have added a fourth vocabulary.

Five other keys did not say what they were about when read in an
application's code: `muru.mode`, `muru.precheck`, `muru.deadline`,
`muru.state` and `muru.received_length`.

What should an application be told, and under which names?

## Decision drivers

- One meaning for each key, in every case it appears.

- A name that can be read without the reference page.

- Nothing in Muru needs the CGI names, and no application is likely to
  depend on them. There are no users to keep compatible with.

- An upstream is not written for Muru and has no environ.

## Considered options

- Keep the `REDIRECT_*` names and add to them.

- `muru.internal` kept beside a second key for the kind of request.

- One key for the kind, whose presence says the edge made the request,
  and one set of `muru.original_*` keys for the client's request.

## Decision outcome

Chosen option: the third.

- `muru.subrequest` is `redirect`, `error_page` or `auth_check`, and is
  absent on a client's own request. It replaces `muru.internal` and
  `muru.auth_request`. The specification already called these
  sub-requests.

- `muru.original_method`, `muru.original_path`, `muru.original_query`
  and `muru.original_host` are set with it, and always describe the
  request as the client sent it, however many hops came between. The
  path and the query are separate, as `PATH_INFO` and `QUERY_STRING`
  are, so `muru.original_uri` goes.

- `muru.original_status`, an integer, is set on an error page request
  alone, beside `muru.error_reason`. The status of the response that
  carried a redirect is nearly always 200 and tells the target nothing,
  so it is not passed on.

- `REDIRECT_URL`, `REDIRECT_QUERY_STRING` and `REDIRECT_STATUS` are
  removed. No aliases are kept.

- `muru.is_internal()` becomes `muru.is_subrequest()`, true for all
  three kinds.

- The `X-Original-Method`, `X-Original-URI` and `X-Original-Host`
  headers are added only to an authentication check sent to an
  upstream. They keep those names: `X-Muru-*` headers are removed from
  every request to an upstream (section 4.13), and an authentication
  service may read the common names already. A client's own copies are
  removed as before.

- The ASGI scope's `extensions["muru"]` changes the same way, without
  the `muru.` prefix.

- `muru.mode` becomes `muru.site_mode`, `muru.precheck` becomes
  `muru.upload_precheck`, `muru.deadline` becomes
  `muru.request_deadline`, `muru.state` becomes `muru.asgi_state` and
  `muru.received_length` becomes `muru.encoded_length` (issue 1238).

### Consequences

- Good: a handler reads one set of keys whatever the reason it was
  asked, and the target of a redirect can tell what the client's method
  was.

- Good: a request rewritten from configuration can use the same
  `muru.original_*` keys.

- Bad: every application and workshop that read the old keys changes.

## More information

Issues 1237 and 1238. Sections 4.10, 4.12, 4.16 and 6, and appendix D.
