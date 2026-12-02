---
status: accepted
date: 2026-12-01
---

# ADR 0103: A release that becomes current brings its services before the operation answers

## Context and problem statement

A project's services are those of its application's current release
(section 9, "A project's services"). The daemon made them so only on its
one-second check, `sync_app_services`, so that every way a release
becomes current was followed by one piece of code. A deploy answers once
the release is current, so for up to a second after it, longer when a
service's settings could not be resolved, `muructl service list --app
APP` printed `no services`, and the status, the dashboard and `muructl
logs --service` showed the same gap. Should the services be made where
the release becomes current instead? Issue 1111.

## Decision drivers

- What a command reports as soon as a deploy has answered should match
  what the deploy did.

- One source of truth for an application's services, read the same way
  by `service list`, the status, the dashboard and the logs.

- A deploy, a promotion, a rollback and a restore should behave alike.

- A service whose settings cannot be resolved must not fail the
  operation that made its release current.

## Considered options

- Run `sync_app_services` and start the services' first instances where
  a release becomes current, after a deploy, a promotion, a rollback and
  a restore, with the one-second check kept for everything else.

- List the current release's declared services that are not yet made as
  `pending` in `ListServices` only.

## Decision outcome

Chosen option: the first, because the services exist, starting, as soon
as the operation answers, for every reader at once, and it is the work
the next check would have done a second later.

### Consequences

- Good: `muructl service list`, `muructl status`, the dashboard and
  `muructl logs --service` name a just-deployed, promoted, rolled-back or
  restored release's services at once.

- Good: the one-second check stays, so an apply and an overlay's
  promotion, which change the current release elsewhere, are followed
  within a second, and a service whose settings fail is tried again.

- Bad: the operation's answer waits for each service's settings
  (environment and secrets) to be resolved and its first instances to be
  started.

## More information

Issue 1111; section 9 of the specification, "A project's services".
`muructl deploy --wait-services` still waits for the services to be
running.
