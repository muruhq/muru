# Developing locally with Muru

This guide is the recommended way to use Muru on your own machine. It
says which of Muru's ways of running an application fits which part of
the work, what the applications are called and where they listen, how
they get HTTPS, which file each command reads, and how a project moves
from a development run to a daemon that keeps it running.

## Three ways to run

| You want | Use | What you get |
| --- | --- | --- |
| To edit an application and see each change | `muructl run` | One application in your terminal, with reload on change, tracebacks, the toolbar and the dashboard |
| To keep projects running while you work on something else | A user daemon and `muructl deploy` | Each project as an application of the daemon, under its hosts, routes and client classes, several side by side, each release kept until you deploy the next |
| To work on a project in the place of its deployed release | `muructl detour run` | A development run, with reload and the toolbar, that the daemon routes to under its own hosts and routes; closing it puts the deployed release back |

`muructl serve` runs one application in a container and is not for
development: see [containers](containers.md).

A day's work usually uses the first two together. The project being
edited is under `muructl run`, and the projects it talks to, or that
you want to keep open in a browser, are deployed to the user daemon.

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
$ muructl deploy
muru: release shop@r1 is ready and serving
muru: shop is at http://shop.localhost:9080/
```

`muructl deploy` with no arguments deploys the project in the current
directory, as the application it names. The release takes the
application's settings from `[tool.muru]`. What `muructl run` takes
from elsewhere does not carry over:

| Under `muructl run` | Under the daemon |
| --- | --- |
| The run table and `muru.local.toml` | Not read. The daemon's listeners, hosts and routes take the place of the ports, and a release has no reload or toolbar |
| Places and values bound in `muru.local.toml` or the run table | Bound in the `[app.NAME.places]` and `[app.NAME.vars]` tables of `muru.deploy.toml`; one the project declares with no default must be bound there |
| Variables from `.env` | Set in `[app.NAME.env]` of `muru.deploy.toml`, or with `muructl app set` |
| Secrets | Named by reference in `[app.NAME.env]`, from a secret store the daemon's configuration file defines |
| The data directory, `runs/NAME-HASH/data` in your user state directory | The application's own under the daemon, `data/APP` in the daemon's state directory. The data of your development runs is not in it |

A `muru.deploy.toml` beside the project records the daemon's side:

```toml
# muru.deploy.toml
[app.shop]
processes = 2
keep_releases = 3

[app.shop.env]
SHOP_DEBUG = "1"

[app.shop.places]
datasets = "/Users/you/data/shop"
```

`muructl deploy --dry-run` changes nothing, and prints each setting,
variable, place and value the release would have with where it comes
from, and why the deploy would be refused when it would be.

## Deploying from the working directory

Every `muructl deploy` makes a new release and starts it beside the one
serving, which keeps serving until the new one is ready. A release runs
from its source directory in place: nothing is copied. Deploying your
working directory therefore has these effects:

- **Code imported when the release starts changes at the next
  deploy.** Edit, then `muructl deploy` again.

- **Files read on demand change at once.** A template read for each
  request, a static file, or a module first imported after you edited
  it is read from the directory as it is now, by the release that is
  serving.

- **A rollback restores the settings, not the files.** `muructl
  rollback` goes back to the previous release, with its settings,
  environment and worker counts. Both releases read the same directory,
  so the code is the code that is there now.

- **`muructl restart` reads edited code only without preload.**
  `muructl restart shop --all` replaces every worker of the serving
  release. With the application preloaded, which is the default when
  its import check passes, each new worker is forked from the release's
  host, which imported the code when the release started, so the new
  workers run the code as it was then. With `preload = "false"` each
  new worker imports the application itself and runs the code as it is
  now. `muructl deploy` picks up edited code in both cases.

`muructl release list` shows each release's commit in its `COMMIT`
column, with `+` when the checkout had changes that were not committed
when it was deployed.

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
of the application. It takes only the browsers you put in preview until
you send it more, and the deployed release serves everyone else. The
run reloads on change. Ctrl-C closes it, and every request goes back to
the deployed release at once. The daemon still does the routing, TLS,
compression and static files; the run uses its own data directory
unless `--app-data` gives it the application's.
[Develop behind a local daemon with a detour](detours.md) has the
detail, and [the tutorial](../tutorials/developing-behind-a-daemon.md)
walks through one.

## Keeping the disk in check

Every deploy adds a release. A project deployed with its own `.venv`
adds bytecode and a log for each. A project deployed from a `uv.lock`
with no `.venv` also gets an environment built for each release, under
`envs/APP/RELEASE` in the daemon's state directory.

Set `keep_releases` and the daemon removes old releases itself, with
their environments and logs, after each new release takes the traffic.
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

By hand:

| Command | Does |
| --- | --- |
| `muructl release list shop` | Shows each release with the disk it takes |
| `muructl release prune shop --keep 3` | Removes old releases with their environments |
| `muructl logs prune --orphaned` | Removes the logs of releases that are gone |
| `muructl cache prune` | Removes runtime libraries of other versions and downloaded Pythons no release uses |

None of them touches a source directory or a data directory.
[Disk space](disk-space.md) covers each.
