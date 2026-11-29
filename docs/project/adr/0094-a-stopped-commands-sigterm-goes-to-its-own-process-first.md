---
status: accepted
date: 2026-11-29
---

# ADR 0094: A stopped command's SIGTERM goes to its own process first

## Context and problem statement

A command runs in a session of its own (specification section 9.12),
and when it was stopped, at its timeout, by a signal to muructl, by its
caller going away or by a shutdown, its whole session got SIGTERM at
once; a detached run's relay was started with `--stop-group` to the
same end. A background worker with a pool of child processes is a
command that runs until it is stopped, as a Kubernetes Deployment's
container with `muructl command run worker`. Its main process stops its
pool itself: a warm shutdown lets the task in flight finish. Celery's
prefork pool processes reset SIGTERM to its default action and RQ's
work horse sets `SIG_DFL` for it, so the SIGTERM sent to the session
killed the task at once, and the grace after SIGTERM that issue 997
makes a command's own (`stop_timeout`) was of no use to it (issue
1016).

## Decision drivers

- A worker run as a command stops as it does when it is a container's
  only process, where the runtime signals PID 1 alone.

- A command that is a shell, or any program that does not pass a stop
  on to what it started, still has its session asked to stop before the
  kill.

- One model of stopping for what Muru supervises: services already send
  the stop signal to an instance's own process unless `stop_group` is
  set, and the stop signal to what is left of its group once that
  process has gone (section 9.17).

- No new setting unless a command needs one that the model cannot give.

## Considered options

- Keep SIGTERM to the whole session, and document that a pool's
  processes die with it.

- Add `stop_group` to commands, as services have, leaving the default
  the whole session.

- SIGTERM to the command's own process; once it has been reaped,
  SIGTERM to what is left of its session; SIGKILL to the session at the
  end of the grace, as before.

## Decision outcome

Chosen option: SIGTERM to the command's own process first, because a
worker's warm shutdown then works with nothing to set, and a shell's
children are still asked to stop as soon as the shell has gone, so the
commands that the whole session's SIGTERM served stop as they did, a
moment later.

- **In the process that runs the command** (the daemon, `muructl run`,
  `muructl serve` and muructl itself): the command's process gets
  SIGTERM; when it has been reaped, during the stop, whatever is left in
  its session gets SIGTERM, unless it has been killed already; at the
  end of the grace the session gets SIGKILL. The run ends once nothing
  is left of the session, as before.

- **In a detached run's relay**: the relay is started without
  `--stop-group`, so SIGTERM to the relay sends SIGTERM to the command's
  process alone, and a relay asked to stop sends the stop signal to what
  is left of the process's group once it has reaped the process. The
  relay does this for every process it is the parent of without
  `--stop-group`, a managed server's or a service's instance as well,
  whose supervisor sends the same signal to what is left of the group
  when it sees the exit.

### Consequences

- Good: a Celery, RQ or other pooled worker finishes the work in flight
  within its grace, under every way a command runs.

- Good: commands and services stop the same way by default.

- Bad: a program that ignores SIGTERM and waits for children it started
  without passing the stop on keeps them running until the kill at the
  end of the grace, where before they were asked to stop at once.

- Bad: a detached run that a daemon from before this change started
  keeps its relay's `--stop-group` until it ends.

## More information

Specification sections 9.12 and 9.17. Issues 997, 998 and 1016. ADR
0060 (the relay as a process's parent), ADR 0091 (services).
