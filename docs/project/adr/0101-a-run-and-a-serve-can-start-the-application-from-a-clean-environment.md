---
status: accepted
date: 2026-11-30
---

# ADR 0101: A run and a serve can start the application from a clean environment

## Context and problem statement

Under the daemon a release's processes start from a clean environment:
a small base, what `[daemon] pass_env` names, what the release declares
and what Muru sets (section 8.7). `muructl run` kept the whole
environment of the shell that started it, and `muructl serve` the
container's. An application that quietly reads a variable of the
developer's shell works in development and fails at its first deploy,
and nothing in the project says which variables it takes from outside.
Should a run and a serve be able to start the application as a daemon
does, and how does a project say what it lets through? Sections 8.7,
13.1 and 13.9; issue 1052.

## Decision drivers

- A project can state, in a file that is committed, what it takes from
  the environment outside it.

- A development run can be made to behave as the release will under a
  daemon, so a missing variable is found on the laptop.

- A run that works today keeps working: nothing changes until a project
  asks.

- A container filled by its orchestrator (`envFrom`, a Compose
  `environment`) needs no list.

- One implementation of the base and of the patterns, the daemon's.

## Considered options

- Leave it: a run and a serve keep the environment they were started
  with.

- Always clean under a run, as under the daemon.

- A setting, off by default, with a list of what is let through.

- The setting, and a list of variables the application requires,
  checked at start (`expects_env`).

## Decision outcome

Chosen option: a setting, off by default, with a list of what is let
through, because it lets a project opt in to the daemon's behaviour
without breaking a run that depends on the shell today, and the
documentation can recommend it.

**The settings.** `clean_env = true` and `pass_env = [...]` in
`[tool.muru.run]` (`[run]` in a muru.toml and in `muru.local.toml`),
with `--clean-env`, `--no-clean-env` and a repeatable `--pass-env NAME`
on `muructl run`. A flag is over `muru.local.toml`, which is over the
project's table, for `clean_env`; `pass_env` is a list and adds across
the three, as the run table's other lists do, so a developer's debugger
and tool variables stay in the file that is not committed. The same two
keys are in `[tool.muru.serve]`, with `--clean-env`, `--pass-env`,
`MURU_SERVE_CLEAN_ENV` and `MURU_SERVE_PASS_ENV` (names separated by
commas), in serve's layers, where a list given at one layer replaces
the one below as serve's other lists do. Both are off by default.

**What is cleaned.** The processes of the application: the host and its
workers, the project's commands that muructl runs itself (`muructl
command run` and `muructl exec` with no application named, through a
run's admin socket or on their own) and the run's services. They start
from, later entries over earlier ones:

1. The base a daemon gives a release: `PATH`, `HOME`, `USER`,
   `LOGNAME`, `LANG`, `LC_*`, `TZ` and `TMPDIR`, from muructl's own
   environment when set there.

2. What `pass_env` names.

3. What the project declares in `env`, and the run's `.env` file over
   it.

4. What Muru sets.

Nothing else of the shell or the container reaches them. muructl's own
process is not cleaned: it reads its environment for its own work
(finding uv, the `MURU_*` location variables, proxies for a download,
the debugger and the certificate tools it starts), as a daemon reads
its own. The environment a build runs in is muructl's too.

**`pass_env`.** Names and `PREFIX*` patterns, in the daemon's form and
with its rules: a name Muru sets (`MURU_*`) and `*` alone are refused
when the run or the serve starts. It has an effect only with
`clean_env`. A list given without it is no error, since it records
what the project expects, and `--print-config` says it is not applied.
What a list passes is not checked: a name the environment does not hold
passes nothing.

**Templates.** `${env:NAME}` in a template is a variable of the
environment the process starts with (section 8.7.1), so under
`clean_env` one that refers to a variable of the shell that `pass_env`
does not name is refused at start, as a daemon would refuse it.

**A command run on its own** takes the run's settings, the project's
table with `muru.local.toml` over it, and `MURU_SERVE_CLEAN_ENV` and
`MURU_SERVE_PASS_ENV` over those, as it takes its places and its vars
(section 13.8).

**Under serve** the two variables serve sets for everything it runs,
`UV_OFFLINE` and `UV_PYTHON_DOWNLOADS` (section 13.9), are set in a
clean environment too.

**The daemon is unchanged.** Its `pass_env` stays the operator's, in
the daemon's file, and a project's list does not feed it: what a node
lets through to the applications on it is the node's to say.

**What shows it.** `--print-config` gives `clean_env` and `pass_env`
with the layers they came from. The start-up lines say when the
environment is clean and how many variables were passed. `muructl debug
inspect` shows the values of the base and of what was passed, as it
does under a daemon (section 11.7).

**One code path.** The base and the patterns are the daemon's:
`commands::passed_from_daemon` filters muructl's environment,
`commands::check_pass_env` refuses a malformed entry for the daemon's
file and for a run alike, and `commands::environment` lays the base
under a command's and a service's variables, by the step
(`commands::over_base`) that lays it under the host's. The host is
started with `HostSpec::clean_env`, the field the daemon sets.

### Consequences

- Good: a project can say what it takes from outside, and a run can
  find a variable the release would not have before a deploy does.

- Good: nothing changes for a project that sets neither key.

- Good: no second implementation of the base or the patterns.

- Bad: off by default, so the protection depends on the project turning
  it on; the guides recommend it.

- Bad: a tool the application starts that reads a variable of the
  shell (an SSH agent, a debugger's settings) needs the variable in
  `pass_env`, which `muru.local.toml` is for.

- Bad: a serve's list replaces across layers where a run's adds, which
  follows each command's own rule for lists and so differs between
  them.

## More information

Issue 1052. Sections 8.7, 13.1, 13.8 and 13.9, appendices C and D.

A list of variables the application requires, checked at start
(`expects_env`), was considered and left out: checking that a variable
is there leads to whether an empty value counts, and from there to
validating values, which is the application's own work.
