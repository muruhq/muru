---
status: superseded in part by ADR 0128 and ADR 0132
date: 2026-12-07
---

# ADR 0123: The configuration model: what a project defines is its application's, each mode binds it, and the operator's layer is above

## Context and problem statement

Muru's configuration varies along three axes. Who writes it: the
application's author (`[tool.muru]`), whoever deploys it in one mode
(muru.local.toml, muru.serve.toml, the `[app.NAME]` table of
muru.deploy.toml), and the operator of the machine (the daemon's file,
the serve file named by `--config`, flags). Where it runs: `muructl
run`, `muructl serve` in a container, or a daemon several projects
share. What it reaches: one application, or every application on the
node.

Places and values line the three up. The project declares a name with a
default, each mode binds it, a higher layer replaces it by name, and
nothing one project declares reaches another. Client classes, secrets
and the ownership of what commands make were built another way, at node
level or under one shared owner:

- A project can name a client class or a secret but not define one.
  Under `run` and `serve`, where there is no operator's layer, a worker
  group that matches a class takes no request without a word (issue
  1172), and a secret reference stops the application from starting
  (issue 1185).

- On a shared daemon projects reach each other. A class one project's
  file applies classifies every application's requests. Two files with
  no `deployment` key are one owner, so the second replaces the first's
  class in silence, and `apply --prune` from one project's file plans
  to remove the other's application (issue 1222). Everything `muructl
  deploy` makes shares the deployment `default` (issue 1223). A secret
  reference names the operator's store and key, so a project reads any
  key of any store by naming it.

The question is the rule that settles all four, and what each layer may
say in each mode. Sections 4.14, 10.3, 10.8, 10.13 and 13.8; issue 1224.

## Decision drivers

- One `pyproject.toml` works under `run`, `serve` and a daemon, with
  nothing outside the project needed to start.

- Projects that share a daemon stay apart, whatever their deployments
  are called.

- The operator has the last word, and decides what an application can
  reach.

- Classification before routing does not change for the classes routes
  and rate limits name.

- Nothing is accepted and then ignored, and nothing is replaced without
  a line that says so.

## Considered options

- Leave classes and secret stores at node level, and have each mode's
  file define them. A project that runs in three modes keeps three
  copies, and still names what it cannot define.

- Deployments as namespaces, so that names need be unique only within
  one. Every route, overlay, traffic policy and command that names an
  application would need its deployment too (ADR 0080 turned this down
  for the same reason).

- One model of nine principles, below, with client classes, secrets and
  ownership made to follow the rule places and values already follow.

## Decision outcome

Chosen option: the nine principles, because they are the rule places
and values already obey, and each of the four faults is one place where
it was not followed.

1. **Anything a project names, it can define,** as a default for its
   own application, so the project works in every mode with nothing
   outside it.

2. **What a project defines belongs to its application.** Only that
   application's requests and settings see it, so two projects can use
   one name and never meet, however their deployments are named.

3. **Each mode has a layer for one application that replaces or adds by
   name:** muru.local.toml under `run`, muru.serve.toml under `serve`,
   the `[app.NAME]` table (of muru.deploy.toml or any applied file)
   under the daemon.

4. **The operator's layer is above that and may be node-wide:**
   listeners, hosts, routes, secret stores, node-wide client classes,
   rate limits. A name the operator defines replaces the application's
   definition of that name, and the replacement is reported.

5. **The operator decides what a project can reach.** A project names a
   secret; the operator's layer binds the name to a store and key. A
   project cannot read another application's key by naming it.

6. **Everything a command or file creates has a specific owner.** An
   application deployed by `muructl deploy`, or declared alone in a
   file with no `deployment` key, belongs to a deployment of its own
   name; `default` holds only what nothing else claims. An apply, a
   prune and the ownership checks therefore cannot reach another
   project's objects by accident.

7. **Names stay node-wide.** A deployment groups objects and is not
   part of their names (ADR 0080). One application name is one
   application on the node, whichever checkout or file deploys it; two
   copies side by side need two names.

8. **A release is fixed:** its code, its settings and the files they
   name are captured together, so a rollback restores them all (ADR
   0120, issue 1206).

9. **Nothing happens silently.** A name used but not defined in a mode
   is reported at start; a replacement by a higher layer is reported;
   `--dry-run`, `release show` and `--print-config` name the layer each
   setting came from; a deploy from another directory than the serving
   release's says so.

### The layers, by mode

| | The project | One application, this mode | The operator |
| --- | --- | --- | --- |
| `muructl run` | `[tool.muru]`, `[tool.muru.run]` | muru.local.toml | flags |
| `muructl serve` | `[tool.muru]`, `[tool.muru.serve]` | muru.serve.toml | the serve file (`--config`), `MURU_SERVE_*`, flags |
| daemon | `[tool.muru]` in the release's source | `[app.NAME]` in muru.deploy.toml or an applied file, `muructl app set` | the daemon's file; node-wide tables in applied files |

Each column replaces the one to its left by name.

### Ownership (principle 6; issues 1223 and 1222)

- A `muructl deploy` whose file has no `deployment` key, or that reads
  no file, uses the application's name as its deployment. A key wins,
  `deployment = "default"` included.

- An application another named deployment owns stays there when the
  deploy has no key, and the deploy says so, so files may declare an
  application while `deploy` makes its releases. With a different key
  the deploy is refused, as before.

- An application in `default` moves to the deployment of its name, with
  the note an apply gives.

- A file given to `muructl apply` with no key that declares exactly one
  application follows the same rule, so `deploy` and `apply` of one
  muru.deploy.toml agree. Its hosts, routes and node-wide tables go
  with the application. A keyless file with no application, or
  several, stays in `default`.

- Each object of `default` records the file that last declared it, and
  an apply of another file that changes it warns, naming that file.

- `--prune` reaching only `default` is refused unless `--prune=default`
  or `--prune=all` asks, with a list of what would go.

- A deploy whose source directory is not the serving release's warns,
  naming both, and is not refused. The directory compared is the one
  the source was read or packed from.

Building it settled five points the issues left open:

- **A deployment `muructl deploy` named for an application holds it
  only until a file claims it.** A file with another `deployment` key
  that declares the application takes it, with the note an object
  leaving `default` gets. Otherwise an application made by command
  could never be moved into a deployment of several, since nothing
  moves an object between two named deployments (ADR 0080).

- **`muructl app set` works on an application whose deployment a
  deploy chose.** ADR 0080 refuses it on an application a named
  deployment owns because that deployment's files state its table. No
  applied file states the table of an application a deploy placed, and
  the refusal would have left `app set` working only before the first
  deploy. An apply that declares the application ends this. A file
  with no key that declares one application is a file that states the
  table, so `app set` is refused there.

- **An application a file declared in `default` stays in `default`**
  when a deploy with no key, or a file with no key that declares it
  alone, comes later. Without this a deploy would move the application
  out and the next apply of the first file would move it back.

- **A prune that does not name `default` is refused whenever
  `default` would lose an object**, not only when the files belong to
  `default` alone. The other reading, a prune that reaches `default`
  for files that also belong to a named deployment, keeps the fault
  for anyone who applies a directory.

- **An export writes `deployment = "default"` for `default`**, since
  the same tables with no key and one application would apply back as
  that application's deployment. With no name, export writes the one
  deployment that holds anything, and is refused when several do.
  An overlay that stands for an application's schedule, or that
  `muructl scale` made, goes with its application's deployment where
  it was counted as `default`'s.

One limit follows from choosing a file's deployment by what it
declares: a file with no key that grows from one application to two,
or loses its one, changes deployment, and its apply is then refused
while its objects belong to the first. The refusal says to give the
file a `deployment` key.

### Client classes (principles 1 to 4 and 9; issue 1172)

Three levels in every mode:

| Level | `run` | `serve` | daemon | Matched |
| --- | --- | --- | --- | --- |
| 1. Node-wide | none | `[[client_class]]` in the serve file | the daemon's file; top-level `[[client_class]]` in applied files | first, before routing |
| 2. One application, this mode | `[[client_class]]` in muru.local.toml | `[[client_class]]` in muru.serve.toml | `[[app.NAME.client_class]]` | after routing, for the application's requests |
| 3. The project's | `[[tool.muru.client_class]]` | the same | the same, from the release's source | after level 2 |

- A request takes its class from level 1. Only a request that level
  left `default`, and that is routed to an application, is tried
  against that application's level 2 rules and then its level 3 rules.

- A name at a higher level replaces the same name below it whole, and
  the replacement is reported.

- Levels 2 and 3 are not names on the node. A route, rate limit,
  traffic policy, overlay or condition acts before or outside one
  application and may name only a level 1 class; naming an
  application's class there is refused.

- A class that a group or request rule names and nothing defines is a
  warning, not a refusal, so one project works where the operator
  defines the class and where nobody does.

- Lists of level 3 are read from the project (under the daemon, the
  release's source, fixed with a snapshot). Lists of levels 1 and 2 are
  read from the directory of the file that names them and read again
  when they change.

Building it settled these points:

- **A condition is not checked against the levels.** It reads a metric
  whose label carries the class a request ended with, an application's
  own included, with the application beside it.

- **A rate limit of the daemon's file that names a class only
  applications define** is refused on reload and by an apply, and is a
  warning when the daemon starts, so that a daemon whose applications
  changed still starts.

- **Level 3 lists are read from the release's source as it is,** and
  read again when they change, where the record first had them fixed
  only with a snapshot; a release run from a directory follows the
  directory, as its code does.

- **A deploy names `[[app.NAME.client_class]]` as the level,** without
  the file that holds it.

### Secrets (principles 1, 3, 5 and 9; issue 1185)

- A project names a secret: `DB_PASSWORD = { secret = "db_password" }`,
  with `as = "file"` as before. The name follows a place's rule and
  belongs to the application. The `{ store, key }` form is refused in a
  project's settings; an operator's file (a release's `env` table, or
  `[app.NAME.env]`) keeps it.

- `run` binds with `[secrets]` in muru.local.toml and `--secret`;
  `serve` with `[secrets]` in muru.serve.toml and the serve file,
  `MURU_SERVE_SECRET_NAME` and `--secret`. A binding there is `{ env =
  "VARIABLE" }` or `{ file = "PATH" }`. With no binding the variable of
  the same name is taken from the environment (`NAME_FILE` for a
  secret delivered as a file), and the start says so.

- The daemon binds with `[app.NAME.secrets]`, `muructl deploy --secret
  NAME=STORE:KEY` and `muructl app set --secret`, and falls back to
  `[secrets.default]` in the daemon's file, a store and a key template
  of `${app}` and `${name}`, which is unset by default.

- A secret with no binding is refused in every mode: at start under
  `run` and `serve`, by `deploy` and `apply` under the daemon.

- `serve` has no stores. A container platform delivers variables and
  files.

- Commands and services follow the application's rule in every mode.

Building it settled these points, three of them departures from what
issue 1185 proposed:

- **`run` and `serve` write no copy of a secret.** The issue had a
  secret delivered as a file reach the application as a private copy,
  as under the daemon. Here `NAME_FILE` is the bound file's own path,
  and a secret delivered as a file that is bound to a variable is
  refused. `serve` runs under an arbitrary user ID with no directory
  whose owner it can set, often on a read-only root, and a platform's
  mount carries its own mode; a second copy on disk would be one more
  place the value is kept.

- **A file store's key has no `/`,** so the default the issue shows,
  `${app}/${name}`, is refused for a file store with a message that
  gives `${app}.${name}`. A store such as Vault takes the first. The
  key must hold `${name}`, so that two secrets are two keys.

- **`--secret NAME=STORE:KEY` binds a secret when NAME is one the
  project names,** and is a variable's reference otherwise, as before.
  One option serves both, since a secret's name is lowercase and a
  variable's is conventionally not.

- **A binding is found when the release is resolved and recorded in its
  spec,** with what bound it. A start reads the stores with no further
  lookup, a rollback has the bindings the release was made with, and a
  change to `[app.NAME.secrets]` or `[secrets.default]` reaches the
  next release.

- **An export writes the name,** with `[app.NAME.secrets]` in the
  application's table. A binding a `--secret` option gave one deploy is
  that release's alone and is not in an export.

### Amendments to earlier records

- ADR 0080 said files with no key, and what commands make, belong to
  `default`. That now holds only for what nothing else claims: a
  keyless file with no application or several, and an application
  first made by `muructl app set` until a deploy moves it. `--prune`
  gains `--prune=default`, and plain `--prune` no longer reaches
  `default` alone.

- ADR 0079 said node-wide definitions (client classes, rate limits,
  conditions) are the one overlap between the daemon's file and
  deployments, and that references point one way. Client classes gain
  two levels below the node's, which are settings of one application
  and no part of that overlap. ADR 0079 also said `run` and `serve`
  have no deployments and take their settings from the project, flags
  and the environment; they now have the levels above as well.

- ADR 0112 had `muructl deploy` refuse every table of muru.deploy.toml
  but the application's. `[[app.NAME.client_class]]` and
  `[app.NAME.secrets]` are in that table, so they are read; top-level
  `[[client_class]]` stays refused there.

- ADR 0118 left client classes and secret bindings for `serve` to this
  record.

### Consequences

- Good: a project with classes and secrets starts under all three
  modes from one file.

- Good: two projects on one daemon share no name by accident, and one
  project's prune cannot remove the other's application.

- Good: the operator binds each secret an application may read.

- Bad: a request left `default` by the node's rules is classified a
  second time, after routing, when its application defines classes.

- Bad: a class name can mean two things on one node, one for each
  application that defines it. The access log and metrics carry the
  application beside the class.

- Bad: the project form `{ secret = { store, key } }`, a keyless
  `--prune` of `default`, and `default` as the home of deployed
  applications go without a compatible form. There are no users in
  alpha.

## More information

Sections 4.14, 10.3, 10.8, 10.13 and 13.8. Issues 1224 (this record),
1223, 1222, 1172 and 1185. Amends
[ADR 0079](0079-the-daemons-configuration-and-deployments-are-separate-documents.md),
[ADR 0080](0080-named-deployments.md),
[ADR 0112](0112-muructl-deploy-reads-the-applications-table-of-the-file-beside-its-source.md)
and
[ADR 0118](0118-muru-serve-toml-holds-the-images-settings.md).

The form of the key of `[secrets.default]`, `${app}` and `${name}`
replaced as plain text, is superseded by
[ADR 0128](0128-the-key-of-the-secret-default-is-a-template.md): the key
is a template of `${app:name}` and `${secret:name}`. The default
itself, where it is set and what it binds, stands.

The last clause of principle 9, that a deploy from another directory
than the serving release's says so, is superseded by
[ADR 0132](0132-a-deploy-does-not-compare-its-directory-with-the-serving-releases.md):
a deploy does not compare directories. The rest of the principle
stands.
