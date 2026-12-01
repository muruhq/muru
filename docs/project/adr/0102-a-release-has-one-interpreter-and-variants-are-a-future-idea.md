---
status: accepted
date: 2026-12-01
---

# ADR 0102: A release has one interpreter, and release variants are a future idea

## Context and problem statement

The specification designed release variants (section 7.1): one release
with several hosts, each with its own interpreter, environment build and
environment variables, chosen by path, so that a release could serve its
CPU-heavy paths on a free-threaded build and the rest on a regular one
while traffic, readiness, canaries and rollback treated it as one unit.
Sections 3, 6.2, 6.11, 8, 9.11, 10.4 and appendix C relied on them or
mentioned them. Nothing builds them: a release runs one interpreter, and
the configuration schema has no `variants` table. Should the
specification keep them as current design? Issue 1070, found while
working on issue 1069.

## Decision drivers

- The specification is the current intended design, so what it describes
  as part of a release should be what a release is meant to be now.

- Nobody has asked for variants, and they cost one preloaded application
  per variant, plus hosts, path matching and readiness across variants.

- Mixed interpreters by path, and comparing a whole application on another
  build, must stay possible with what exists.

- Nothing in the design should foreclose variants if they are wanted
  later.

## Considered options

- Keep variants in the current design, as section 7.1 describes them.

- Take them out of the current design and keep their design as a future
  idea.

## Decision outcome

Chosen option: take them out and keep them as a future idea, because
nothing builds them and what they offer can be had another way.

A release has one interpreter and one environment. Mixed interpreters by
path are given by two applications from the same source, each with its
own interpreter, and a route sending some paths to the second. Comparing
a whole application on another build, free-threaded for instance, is done
with a second release and a traffic policy between the two. The design of
section 7.1's variants moves to section 20.16, with issue 1071, and every
other section that mentioned them now says what holds without them.

### Consequences

- Good: the specification describes a release as it is built, with one
  host, one interpreter and one environment, and the sections on builds,
  bytecode, readiness and planning no longer carry cases nothing reaches.

- Good: nothing changes for a release, since none has variants, and
  adding them later changes nothing for a release without them.

- Bad: two applications from the same source are deployed, canaried and
  rolled back separately, so their deploys are not atomic across the two,
  and for a while a page and the API calls it makes can come from
  different code versions unless the operator moves both together.

- Bad: two applications each preload the application, as two variants
  would have, and each needs its own release settings and route.

## More information

Issues 1070 and 1071. Specification sections 3.1, 6.2, 6.11, 6.12, 7.1,
8.1, 8.2, 9.11, 10.4, 14 and 20.16, and appendix C.

Amends ADR 0013, whose outcome said that running regular and free-threaded
builds for one application at once uses release variants: that is now two
releases, or two applications with a route. The rest of ADR 0013 stands.
