# Developing locally with Muru

This guide is the recommended way to use Muru on your own machine.
Development is done with `muructl run`. A user daemon holds the work
that is finished: each piece is deployed to it as a snapshot, a fixed
copy that stays up while the next piece is written in the same
directory. The guide says what each command is for, what the
applications are called and where they listen, how they get HTTPS,
which file each command reads, and how a project moves from a
development run to a release on the daemon.

## Developing, and holding what is done

| You want | Use | What you get |
| --- | --- | --- |
| To edit an application and see each change | `muructl run` | One application in your terminal, with reload on change, tracebacks, the toolbar and the dashboard |
| To see the change you are making under the daemon's hosts, routes and client classes | `muructl detour run` | The same development run, which the daemon routes to in place of the deployed release; closing it puts the deployed release back |
| To keep a finished piece of work running, to try it, show it and go back to it | A user daemon and `muructl deploy` with `snapshot = true` | A release made from a copy of the project as it was, with its environment built from the lock, which does not change while you go on editing |

The daemon on your machine is used as a staging environment is. A
deploy is made when a piece of work is ready, and goes through all
that a release needs: its files are packed, its environment is built,
its commands are run and its workers are started. The release then
stays as it was deployed. Several projects are deployed side by side,
each under its own name.

`muructl serve` runs one application in a container and is not for
development: see [containers](containers.md).

## Names and ports

| | HTTP | HTTPS |
| --- | --- | --- |
| `muructl run` | 8080 | 8443, with `--https` |
| The user daemon | 9080 | 9443, with a [TLS listener](#certificates) |

The ports differ, so a run and the daemon are up at once.

Every application has a name of its own. An application named `shop` is
at `shop.localhost`, and at every name one label under it, such as
`api.shop.localhost`, with nothing declared:

```console
$ muructl run
...
muru: shop is at http://shop.localhost:8080/
```

```console
$ muructl deploy
muru: release shop@r1 is ready and serving
muru: shop is at http://shop.localhost:9080/
```

Browsers resolve every `.localhost` name to your own machine. The
application's name is `app` in the project's `[tool.muru]` table, else
the project's name, else the entrypoint's top-level module.

A browser keeps cookies by host name and not by port. Each project
therefore has cookies of its own, and a run of `shop` and the daemon's
release of `shop` share theirs: a session started at
`shop.localhost:9080` is still there at `shop.localhost:8080`.

The daemon answers the names on its loopback listeners. A request for
`localhost:9080` itself goes to the one application when one is
deployed, and with several is answered with a page listing each
application's address. [Virtual hosts](virtual-hosts.md#automatic-names)
has the rules, and the hosts and routes to declare when you want other
names.

## Certificates

One development certificate serves every project. It is the entry
`localhost` of the certificate store in your user state directory, and
covers `localhost` and, for each application, `APP.localhost` and
`*.APP.localhost`. With [mkcert](https://mkcert.dev) installed and
`mkcert -install` run once, browsers trust it; otherwise it is
self-signed and browsers warn.

A run serves it with `--https`:

```console
$ muructl run --https
...
muru: shop is at https://shop.localhost:8443/
```

The user daemon serves it on a TLS listener that names it, in the
daemon's configuration file:

```toml
[[listener]]
address = "127.0.0.1:9080"

[[listener]]
address = "127.0.0.1:9443"
tls = "certs:localhost"
```

After `muructl daemon restart`, every application the daemon serves is
at `https://APP.localhost:9443/`, and the certificate is issued again
with a new application's names when one is deployed.

For a name that is not under `.localhost`, such as `shop.test` in
`/etc/hosts`, create a certificate and name it on a host:

```console
$ muructl cert create shop-test --name shop.test --name '*.shop.test'
```

```toml
[host.shop]
names = ["shop.test"]
tls = "certs:shop-test"

[[route]]
host = "shop"
app = "shop"
```

[HTTPS in development](https.md) covers the certificate and trusting
it, and [managing certificates](certificates.md) the `muructl cert`
commands.

## Which file each command reads

| File | Read by | Committed | Holds |
| --- | --- | --- | --- |
| `[tool.muru]` in `pyproject.toml`, or `muru.toml` | Every command | Yes | The application: its entrypoint, worker groups, mounts, static entries, commands, and the places and values it declares |
| `[tool.muru.run]` | `muructl run`, `muructl detour run` | Yes | How every developer runs it: ports, reload, the toolbar |
| `muru.local.toml` | `muructl run`, `muructl detour run` | No | Your machine's settings over the run table: your ports, your places and values. `muructl deploy` reads only its `instance` key |
| `[tool.muru.serve]` | `muructl serve` | Yes | What is true of the application in any image |
| `muru.serve.toml` | `muructl serve` | Yes | The image's settings: where its volumes are mounted, its defaults |
| `muru.deploy.toml` | `muructl deploy`, `muructl apply` | Yes | The application's settings on a daemon: its `[app.NAME]` table, with its environment, secrets, places and values |

`muructl run --print-config`, `muructl serve --print-config` and
`muructl deploy --dry-run` each print the settings the command would
use and the file or flag each came from.
[Settings for muructl run](run-settings.md), [containers](containers.md#settings)
and [the daemon](daemon.md#the-file-beside-the-source) describe each
file.

## From a run to the daemon

Start the user daemon, if it is not running, and deploy the project
from its directory:

```console
$ muructl up
$ muructl deploy --snapshot
muru: snapshot of /Users/you/shop: 214 file(s), 3.1MB, sha256:9f2c5c0f4a6d8e1b3a7c9d0e2f4a6b8c0d1e3f5a7b9c1d3e5f7a9b0c2d4e6f80, stored
muru: release shop@r1 is ready and serving
muru: shop is at http://shop.localhost:9080/
```

`muructl deploy` with no arguments deploys the project in the current
directory, as the application it names. The release takes the
application's settings from `[tool.muru]`. A snapshot needs a
`uv.lock` in the project, which `uv lock` writes. What `muructl run`
takes from elsewhere does not carry over:

| Under `muructl run` | Under the daemon |
| --- | --- |
| The run table and `muru.local.toml` | Not read. The daemon's listeners, hosts and routes take the place of the ports, and a release has no reload or toolbar |
| The project's `.venv` | Not used by a snapshot. The daemon builds the release's environment from `uv.lock` |
| Places and values bound in `muru.local.toml` or the run table | Bound in the `[app.NAME.places]` and `[app.NAME.vars]` tables of `muru.deploy.toml`; one the project declares with no default must be bound there |
| Variables from `.env` | Set in `[app.NAME.env]` of `muru.deploy.toml`, or with `muructl app set` |
| Secrets the project names, taken from your shell or `.env` | Bound in `[app.NAME.secrets]` of `muru.deploy.toml` to a store and key, or by `[secrets.default]` in the daemon's file |
| The data directory, `runs/NAME-HASH/data` in your user state directory | The application's own under the daemon, `data/APP` in the daemon's state directory. The data of your development runs is not in it |

A `muru.deploy.toml` beside the project records the daemon's side, and
`snapshot = true` in it makes every `muructl deploy` of the project a
snapshot:

```toml
# muru.deploy.toml
snapshot = true

[app.shop]
processes = 2
keep_releases = 3

[app.shop.env]
SHOP_DEBUG = "1"

[app.shop.places]
datasets = "/Users/you/data/shop"
```

A relative path in the file, such as `datasets = "data/shop"`, is taken
from the file's directory, which is your working directory, and not
from the release's copy. A path the project's own `[tool.muru]` gives,
such as a place's default, is taken from the copy.

### Secrets on your user daemon

A [secret](secrets.md) the project names needs a store and key on the
daemon. One table in your user daemon's file binds every secret of
every project you deploy, each under its application's name:

```toml
# the user daemon's muru.toml
[secrets.store.local]
kind = "file"
writable = true

[secrets.default]
store = "local"
key = "${app:name}.${secret:name}"
```

```console
$ muructl daemon reload
$ printf '%s' "$DB_PASSWORD" | muructl secret set local shop.db_password
$ muructl deploy
muru: note: secret db_password (DB_PASSWORD): local:shop.db_password (the daemon's [secrets.default])
```

`[app.shop.secrets]` in `muru.deploy.toml` binds one name to another
key. A deploy is refused while a secret the project names is bound by
neither.

`muructl deploy --dry-run` changes nothing, and prints each setting,
variable, secret, place and value the release would have with where it comes
from, what the snapshot would hold, and why the deploy would be refused
when it would be.

## One name, one application

An application's name is what it is on the daemon, whichever directory
it is deployed from; [configuration](../how-it-works/configuration.md#names-and-deployments)
has the whole of how names and deployments work. Each application `muructl deploy` makes is in a
deployment of its own name, so the projects on your user daemon stay
apart:

```console
$ cd ~/work/shop && muructl deploy
muru: shop: deployment shop (automatic: the application's name)
$ cd ~/work/blog && muructl deploy
muru: blog: deployment blog (automatic: the application's name)
```

A second checkout of a project names the same application, so a deploy
from it makes the next release of that application, and says so:

```console
$ cd ~/work/shop-feature && muructl deploy
muru: warning: shop's serving release r7 came from /Users/you/work/shop; this deploy is from /Users/you/work/shop-feature, and makes a release of the same application
```

To run the second copy beside the first, give it a name of its own,
on the command line or in that checkout's `[tool.muru]`:

```console
$ muructl deploy shop-feature
```

```toml
[tool.muru]
app = "shop-feature"
```

It is then a separate application, with its own deployment, releases
and `shop-feature.localhost` name.

## Deploying a snapshot

Every `muructl deploy` makes a new release and starts it beside the one
serving, which keeps serving until the new one is ready. With
`snapshot = true`, or `--snapshot`, the deploy packs the project's
files and the daemon stores them, and the release runs from that copy:

- **The release does not change when the directory does.** Code,
  templates and static files are read from the copy. Edit, then
  `muructl deploy` again when the next piece of work is ready.

- **A rollback returns to the earlier code.** `muructl rollback` goes
  back to the previous release, with its settings, its environment and
  the files it was deployed with.

- **Files that have not changed are stored once.** A second deploy of
  the same files makes a new release from the copy the daemon already
  holds.

`muructl release list` shows `stored` and the start of the copy's
digest as each release's source, and its commit in the `COMMIT` column,
with `+` when the checkout had changes that were not committed when it
was deployed.

A snapshot deploy checks the project as a release, away from your
working directory:

- **Everything the release needs is packed.** A snapshot holds what
  [`muructl source pack`](source-archives.md#what-goes-in) packs, so
  what `.gitignore` leaves out is not in it. Built assets are made by a
  command when the release starts, or named in `include` of the
  project's `[tool.muru.pack]` table. `muructl source list` shows what
  goes in.

- **The environment builds from `uv.lock`.** A package installed by
  hand into `.venv` and missing from the lock is missing from the
  release.

- **Assets are built for the release.** A command with
  `before_fork = true` runs once for each release before its workers
  start; [Flask and Django](flask-and-django.md#django) has
  `collectstatic` as one.

- **Migrations are run with the release they belong to.**
  `muructl deploy --hold` starts the release without giving it the
  traffic, `muructl command run shop@r5 migrate` runs the command in
  it, and `muructl rollout bluegreen shop@r5` moves the traffic.
  [Database migrations](migrations.md#running-the-migration) has the
  steps.

- **Nothing writes into the source.** The copy is read-only. A
  database or an upload directory beside the code fails at the first
  write, and belongs in the [data directory](data-directory.md) or a
  [place](places.md) bound outside the project.

`muructl deploy --no-snapshot` deploys the directory in place for one
deploy, and a project with no `snapshot` key is deployed that way. Such
a release reads its files from the directory as they are at the time: a
template or a static file changes as soon as it is edited, a rollback
returns to the earlier settings and the present files, and
`muructl restart shop --all` runs edited code when the application is
not preloaded. [The daemon](daemon.md#a-snapshot-of-the-source) has
both.

## A detour when you need more

A deployed release has no reload, toolbar or tracebacks. When a change
needs them and also needs the daemon around it, its hosts and TLS, the
other applications under the same host, rate limits and client classes,
open a detour from the project:

```console
$ muructl daemon config set daemon.detours true --restart
$ muructl detour run --toolbar --open-preview
```

The detour is a development run that the daemon routes to as a release
of the application. It runs from your working directory, whatever the
deployed release runs from, so the next piece of work is seen under the
daemon's names while the last one stays deployed as its snapshot. It
takes only the browsers you put in preview until you send it more, and
the deployed release serves everyone else. The run reloads on change.
Ctrl-C closes it, and every request goes back to the deployed release
at once. The daemon still does the routing, TLS, compression and static
files; the run uses its own data directory unless `--app-data` gives it
the application's.
[Develop behind a local daemon with a detour](detours.md) has the
detail, and [the tutorial](../tutorials/developing-behind-a-daemon.md)
walks through one.

## Keeping the disk in check

Every deploy adds a release. A snapshot release takes an environment,
under `envs/APP/RELEASE` in the daemon's state directory, its bytecode,
a log, and the copy of its source under `sources/APP`, which releases
made from the same files share. `muructl source stored` lists the
copies.

Set `keep_releases` and the daemon removes old releases itself, with
their environments and logs, after each new release takes the traffic.
A stored copy goes with the last release made from it.
In the user daemon's configuration file it holds for every project:

```toml
[daemon]
keep_releases = 3
```

A project sets its own number in its `muru.deploy.toml`:

```toml
[app.shop]
keep_releases = 5
```

The number is of releases kept beside the one serving and the one a
rollback restores, which are never removed, nor is a release that is
running.

Set `prune_cache` beside it and the daemon also removes the runtime
libraries of other versions of Muru and the downloaded Pythons that no
release uses, after Muru is upgraded and after releases are removed:

```toml
[daemon]
keep_releases = 3
prune_cache = true
```

The daemon builds with a uv cache of its own under its state directory,
beside the uv cache your own commands use. `max_size` in
`[daemon.uv_cache]` puts a ceiling on what it holds that no environment
shares, and the daemon cleans the cache whole when it goes over:

```toml
[daemon.uv_cache]
max_size = "10GB"
```

By hand:

| Command | Does |
| --- | --- |
| `muructl release list shop` | Shows each release with the disk it takes |
| `muructl release prune shop --keep 3` | Removes old releases with their environments, and each stored copy no release left uses |
| `muructl source stored shop` | Shows the copies the daemon stores, their size and the releases made from each |
| `muructl logs prune --orphaned` | Removes the logs of releases that are gone |
| `muructl cache prune` | Removes runtime libraries of other versions and downloaded Pythons no release uses |
| `muructl cache prune daemon --uv` | Has the daemon clean from its uv cache the packages no kept release was built with; `--uv=all` cleans all of it |

None of them touches your working directory or a data directory.
[Disk space](disk-space.md) covers each.
