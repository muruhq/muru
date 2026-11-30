---
status: accepted
date: 2026-11-30
---

# ADR 0100: An error page template is a MiniJinja template

## Context and problem statement

A custom error page given as a `template` (section 4.12) had its
`{status}`-style placeholders filled by a small function of the edge
that left anything it did not know as written. A mistyped placeholder
was sent to clients as text, nothing checked a template before it was
in use, and a page could not say "only when there is a Retry-After" or
"this text for maintenance, that for anything else". What is the
language of an error page template, what may it do, and when is it
checked? Issue 1043.

## Decision drivers

- A mistake in a template is found when the configuration is applied,
  with the page and the line, never by a client.

- A page can test a value: a status, a reason, whether there is a
  Retry-After.

- A host's operator and a release's author write these texts, and the
  edge renders them for any client that causes an error. A template
  reads no file, reaches no other template, calls nothing, and its
  rendering is bounded.

- Rendering an error page costs the request path nothing new: a
  template is compiled once and rendered for each error.

- The syntax is one people already know, and one Muru already carries.

## Considered options

- Keep the single-brace filler and add a check of names to it.

- Give the filler conditionals of its own.

- MiniJinja, which the edge already uses to draw the development
  toolbar's panels (ADR 0063), with the whole of its defaults.

- MiniJinja with an environment of its own for each page, holding only
  what a page needs.

- The typed references of ADR 0098, `${page:status}`.

## Decision outcome

Chosen option: "MiniJinja with an environment of its own for each page,
holding only what a page needs". A check of names alone leaves a page
unable to test anything, a filler with conditionals is a template
language written again, and typed references are for putting one value
into a line of configuration, not for a text with branches. MiniJinja
is Jinja's syntax, is already a dependency of the edge, analyses a
template for the names it looks up, and bounds a render's work.

**Syntax.** `{{ name }}`, `{% ... %}` and `{# ... #}`. The single-brace
form is not read: a single brace is text, so a stylesheet in a page
needs no care. There is no compatibility form and no hint for a page
still written the old way, which renders with its braces as they are
(Muru is in alpha).

**Values.** A template has these and no others:

| Name | Value |
| --- | --- |
| `status` | the status, a number |
| `title` | the status's standard phrase |
| `reason` | the reason, from Appendix C.3 |
| `description` | one sentence saying what happened |
| `request_id` | the request identifier |
| `retry_after` | the seconds of the response's Retry-After, a number, or none when it has no such header |
| `host` | the host the client asked for, without a port |
| `path` | the path the client asked for |
| `method` | the request's method |
| `scheme` | `http` or `https`, as the application would see it |
| `query` | the query string without its question mark, empty when there is none |
| `url` | the scheme, the host as the client sent it with any port, the path, and the query when there is one |
| `app` | the application, or none when the error came before one was chosen |
| `release` | its release, or none likewise |

Every name is always given, so a template never meets an undefined
one; a value that is none is false in a test and is written as nothing.
The traceback of development mode, the client's address and the
request's headers are never given. Headers by an allowlist, maintenance
details and operator values are issues 1044, 1045 and 1046.

**What a template may use.** The block tags `if` (with `elif` and
`else`), `for`, `set`, `with`, `filter` and `raw`; the filters
`capitalize`, `escape` (`e`), `int`, `length`, `lower`, `replace`,
`string`, `title`, `trim`, `upper` and `urlencode`; the tests `none`,
`startingwith` and `endingwith`; and MiniJinja's expressions, with
their literals, comparisons, arithmetic, `and`, `or`, `not`, `in`, `~`
and the inline `if`. Everything else is off:

- `include`, `extends`, `import` and `from`, with `block`, `macro` and
  `call`, which exist to build one template from another: a template is
  one text, and its environment holds that one template and has no
  loader.

- `autoescape` and the `safe` filter, so a value in an HTML page is
  always escaped.

- `do`, every function (`range`, `dict`, `namespace`, `debug` and the
  rest) and every other filter and test. `default` is left out with
  them: no name is ever undefined, so it would do nothing.

The lists are closed. The environment is built empty and given each
filter and test by name, so a filter a later MiniJinja adds is not in a
page until Muru adds it.

**Escaping.** A value is escaped for HTML when the page's content type
is `text/html`, and written as it is otherwise, by MiniJinja's own
escaping.

**When it is checked.** A template is compiled when the configuration
that carries it is applied: a release's when the release is created,
`muructl run`'s at start, a host's, a route's and an overlay's when
applied, and the daemon's own when its file is read, at start and on a
reload. It is refused, naming the page and the line, when:

- it is larger than 64 KiB;

- it is not well formed;

- it uses a tag, a filter or a test outside the lists above, found by
  reading the template's tokens, since MiniJinja reports an unknown
  filter only when the expression using it is reached;

- it looks up a name that is not a value above, found by MiniJinja's
  analysis of undeclared variables over the whole text, so a name used
  only inside a branch is found, and a name the template sets itself
  with `set`, `with` or `for` is not counted. A function call is refused
  this way, its name being one a page does not have;

- it fails to render with either of two sets of sample values, one with
  a Retry-After, an application and a query and one without, which
  finds what the text alone does not show, such as an attribute asked of
  a value that has none.

**One function.** The edge is a process apart from the controller, and
takes a template as text in its snapshot. Compiling and rendering are
one function in `muru-common` (`pages::Template`), which
`muru_config::check_error_pages` calls for every `error_pages` table of
every kind and which the edge calls when it takes the snapshot. What
the controller accepted, the edge compiles, from the same text by the
same code, both being one build of Muru.

**Bounds.** A render has 20,000 units of MiniJinja's fuel, about one
for each instruction and for each 64 bytes written, and a nesting depth
of 64. A template that passes the checks and still fails for a request
(it ran out of fuel on a long path, say) is answered with the built-in
page for that error, and the failure is logged once for that page, not
once a request, until the configuration is next applied.

**A file is not a template.** A page given as a `file` is sent as it
is.

### Consequences

- Good: a mistyped name, an unclosed block and a use of something a
  page does not have are refused at apply with the page and the line.

- Good: a page can branch on its values, and one page can serve several
  reasons.

- Good: a template cannot read a file, reach another template or run
  without bound, whoever wrote it.

- Bad: a page written with single braces is no longer filled in, and is
  sent with its braces as text until it is rewritten. Workshops with a
  template page are a follow-up in muru-workshops.

- Bad: the check of tags, filters and tests reads MiniJinja's tokens
  through its `unstable_machinery` feature, which carries no promise of
  stability. A release of MiniJinja that changes it fails Muru's build,
  not a page.

- Bad: the closed lists mean a filter someone wants is a change to
  Muru.

## More information

Section 4.12 has the behaviour, the error pages guide and the error
reference what a user writes. ADR 0063 is the other use of MiniJinja,
the toolbar's panels, whose templates are Muru's own and use its whole
defaults. Issue 1043; the follow-ups are issues 1044, 1045 and 1046.
