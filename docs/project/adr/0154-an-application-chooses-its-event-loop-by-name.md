---
status: accepted
date: 2026-12-27
---

# ADR 0154: An application chooses its event loop by name, and one that is not there fails the release

## Context and problem statement

Section 6.6 gave each worker an event loop, "uvloop when installed and
enabled", and did not say how it is enabled or what happens when it is not
installed. The runtime only ever made asyncio's loop (issue 1446). Other
servers come with uvloop or use it whenever it can be imported, so some
applications already run on it and expect to be able to here.

## Decision drivers

- Which loop an application runs on must be the same on every machine it
  is deployed to, and visible in its configuration.

- uvloop is a compiled package. An application that does not use it should
  not have to install it.

- What works on asyncio's loop today must go on working, an event loop
  policy of the application's own included.

- How much uvloop helps depends on the application. In the measurements on
  issue 1446 it took 50 to 70 microseconds of CPU time off each request, which
  was 38% more throughput for a handler that returns at once and 6% for one
  that computes for a millisecond.

## Considered options

- Use uvloop whenever it can be imported.

- `loop = "auto" | "asyncio" | "uvloop"`, with `auto` the default.

- `loop = "asyncio" | "uvloop"`, with `asyncio` the default.

- No setting: an application sets uvloop's event loop policy itself.

## Decision outcome

Chosen option: "asyncio or uvloop, with asyncio the default", because the
loop then depends on the configuration alone.

- **There is no `auto`.** It would make the loop depend on what else brought
  uvloop into the environment, and adding a package would change how an
  application runs.

- **The project depends on uvloop, not Muru.** Muru has no dependency on it
  and no extra for it. The project's lock file then holds its version, as it
  holds that of any package the application needs.

- **A release that asks for uvloop and cannot import it fails.** It says
  what to install and never runs on asyncio's loop instead. Under the daemon
  the release before it goes on serving. Only a worker that needs an event
  loop looks for uvloop, so a release of WSGI alone accepts the setting and
  needs nothing.

- **The setting is a worker group's,** taken at every layer that takes
  `sync_threads`. A worker has one loop, so a mount cannot have its own.

- **uvloop's loop is made directly,** with `uvloop.new_event_loop()`.
  asyncio's is still made with `asyncio.new_event_loop()`. Event loop
  policies are deprecated since Python 3.14, and setting one for the whole
  process would replace the application's own.

### Consequences

- Good, because the configuration says which loop an application runs on,
  and the same configuration runs on the same loop everywhere.

- Good, because nothing changes for an application that does not set it.

- Bad, because an application that would gain from uvloop has to be told
  about it. The guide on ASGI applications describes the setting.

- Neutral, because the tests of ASGI, WebSockets and gRPC run on both loops,
  which takes longer.
