---
status: accepted
date: 2026-12-16
---

# ADR 0144: Serving processes raise their soft limit on open files, and what they start inherits it

## Context and problem statement

The edge holds a descriptor for every client connection and another for
each connection to a worker (section 4.18). Started from a login shell
or in a container it is often given a soft limit of 1024 open files with
a hard limit far above, and at that limit `accept()` failed and ended
the edge, which dropped every connection it held (issue 1356). The edge
now survives a failed accept, but 1024 is still about 500 event streams.

Two questions follow. Whether Muru raises the soft limit itself, and how
far. And what the processes Muru starts are given: the raised limit, or
the one Muru was started with.

## Decision drivers

- A server should serve what the administrator's hard limit allows
  without a setting, as it does under the packaged systemd units, whose
  `LimitNOFILE=1048576` applies to the whole service.

- A worker needs descriptors as the edge does: one for each request it
  has, and an ASGI worker takes 1000 requests at once by default, a
  worker that holds event streams many more.

- The soft limit is kept low by systems for the sake of programs that
  use `select()`, which cannot take a descriptor past 1023, and a very
  high one costs programs that close every possible descriptor or size
  a table by the limit. Application code runs in the workers, and
  starts programs of its own.

- The same behaviour under the daemon, `muructl serve` and `muructl
  run`, in which the edge is a process of its own in the first and a
  part of the process that starts the hosts in the other two.

- No `unsafe` outside the reviewed modules.

## Considered options

- Leave the limit alone and document that the operator raises it.

- Raise the soft limit in the edge alone, and give every process Muru
  starts the original limit back, as Go's runtime does for the programs
  a Go program starts.

- Raise the soft limit in every serving command before it starts
  anything, and let everything it starts inherit it, with no bound but
  the hard limit.

- The same, with the raise stopping at 1,048,576.

## Decision outcome

Chosen option: "Raise the soft limit in every serving command before it
starts anything, stopping at 1,048,576, and let what it starts inherit
it".

`muructl daemon run`, `serve`, `run`, `detour run`, `serve-static` and
the edge process call `muru_common::open_files::raise` in `main`, after
the command line is read and before the runtime or any process is
started. It uses rustix's safe `getrlimit` and `setrlimit`, rustix being
in the dependency tree already. A change is logged; a limit that cannot
be raised is left.

Giving the original limit back to what Muru starts was rejected for the
workers because they need the descriptors: with the edge raised and the
workers at 1024, the failure of issue 1356 moves from the edge to the
worker's link listener at about 1000 requests in flight in one worker.
Giving it back to everything but the hosts would mean a `pre_exec`
closure, which is `unsafe` and forces fork and exec, at each of the
dozen places a process is started, for tools (uv, git, hooks, commands,
services) that are either short-lived or the operator's own servers. And
a worker's application starts programs too, which would inherit the
worker's raised limit whatever Muru did for its own children. One rule,
that everything under a serving command has the raised limit, is also
what the systemd units have always given.

The harm a raised soft limit can do is bounded instead by the ceiling. A
descriptor past 1023 only exists in a process that has more than 1023
files open, which under the old limit would have failed with `EMFILE`
instead, so `select()` is no worse off. Closing every descriptor up to
the limit one `close()` at a time takes a tenth of a second at 1,048,576
(measured in the Linux VM) and so about 100 seconds at the 1,073,741,816
some container runtimes give as a hard limit, so the
raise stops at 1,048,576: what the units set, and sixteen times a
listener's default `max_connections`. A soft limit already above the
ceiling is not lowered.

macOS reports an unlimited hard limit while the kernel bounds a
process's files at `kern.maxfilesperproc`. Current releases accept a
soft limit above that bound and apply the bound; where `setrlimit`
refuses, the documented `OPEN_MAX` of 10,240 is tried, and failing that
the limit is left.

### Consequences

- Good: Muru serves what the hard limit allows wherever it is started,
  with no setting, and behaves alike under systemd, in a container and
  from a shell.

- Good: no new `unsafe`, and no `pre_exec` on the paths that start
  processes.

- Bad: application code and the programs it starts see a soft limit of
  up to 1,048,576 where they saw 1024. A program that needs the low
  limit has to be started with it by the application.

- Bad: the hard limit is still the operator's to raise where it is low.

## More information

Section 4.18 of the specification ("Open files and a failed accept"),
issue 1356. `muru_common::accept` holds what a failed accept means for
every listener.
