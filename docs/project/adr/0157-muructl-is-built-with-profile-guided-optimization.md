---
status: accepted
date: 2026-12-29
---

# ADR 0157: muructl is built with profile-guided optimization

## Context and problem statement

The edge spends its time on many small pieces of code: hyper, tokio, the
frame codec, routing, metrics. With profile-guided optimization the compiler
is told which of them requests run, from a build that recorded it under a
load, and lays out and inlines those. A test of it took about a quarter off
the edge's CPU time for a request (issue 1504). How are the releases to be
built with it (section 17.3)?

## Decision drivers

- What is published is what was measured, on every platform.

- A release never falls back to a plain build without anybody noticing.

- The load can be run by a release's builds, which should download as little
  as they can, and by a developer.

- Code the load never runs is made small instead of fast, so what the load
  leaves out may become slower.

## Considered options

- Each platform's build records its own profile, with `maturin build --pgo`
  and a training load in the repository.

- One profile kept in the repository, recorded now and then, that every
  build uses.

- The same for the runtime library's extension.

## Decision outcome

Chosen option: each platform's build records its own profile. maturin has
the three steps already: it builds `muructl` to record, installs it in a
temporary environment and runs the `pgo-command` of
`packages/muructl/pyproject.toml`, then merges the recordings and builds
again. A step that fails fails the build.

A profile in the repository would go stale as the code changes, belongs to
one version of the compiler, and says nothing about the functions that no
longer match but a warning.

**The load.** `packaging/pgo/train.py` runs the application beside it under
`muructl run`, over WSGI and then over ASGI, for about a minute in all. It is
written with Python's standard library alone, and it builds the runtime
library from the same source. It sends HTTP/1.1 with and without TLS, over
connections kept open and new ones, HTTP/2, WebSockets, posted forms, static
files and a few compressed responses. Every response is checked.

**Where it runs.** The builds are in `muructl.yml`, which `release.yml`
calls. Each platform builds on a runner of its own architecture, since the
training runs what was built. A pull request that changes the training or the
builds runs them too.

**The documentation's figures** come from such a build, which `just pgo`
makes, since it is what users install.

The extension is left as it is. Profiling it as well added 2 to 5% to a hello
world's requests a second, for 42 builds against 6 (issue 1505).

### Consequences

- Good: on the machine of the benchmarks, with 64 connections and 4 workers,
  a hello world went from 37,400 to 43,500 requests a second over WSGI, from
  48,600 to 55,700 over ASGI with uvloop, and from 35,200 to 41,500 over
  HTTPS. The edge's CPU time for each fell by 22 to 26%, and at 1,000
  requests a second the responses were 7 to 8% shorter.

- Good: nothing measured became slower. Over HTTP/2 a hello world gained 17%.
  Static files, uploads and compressed responses gained 8 to 10%, WebSocket
  messages 4%, and a response streamed in pieces 1%. A load without those
  gave HTTP/2 9%, and static files, uploads and gzip 2 to 3%.

- Neutral: a request with a millisecond of Python gains nothing that can be
  measured in requests a second. The edge's own memory is the same.

- Bad: `muructl` is compiled twice for each platform, so its builds take
  about twice as long.

- Bad: the load has to keep up with what the edge does. What a busy site
  does on every request belongs in it.

- Bad: a developer's `cargo build --release` is slower than a release, so it
  is no measure of one.

## More information

Issues 1504 and 1505. Sections 15.4, 16.1 and 17.3 of the specification.
