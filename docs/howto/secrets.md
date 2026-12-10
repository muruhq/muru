# Secrets

Applications need credentials. A project names each secret it needs and
the variable that takes it, and each way of running the application
binds the name to where the value is kept. The value is never part of
the project, and never in an export, an event, a log or a dry run.

## Naming a secret

```toml
[tool.muru.env]
DJANGO_SETTINGS_MODULE = "shop.settings"
DB_PASSWORD = { secret = "db_password" }
API_KEY = { secret = "api_key", as = "file" }
```

`db_password` and `api_key` are the project's own names: lowercase
letters, digits and underscores. A name belongs to the application, so
two projects may each name a secret `db_password` and read two values.
The same form is taken by the `env` table of a
[command](commands.md) and of a [service](services.md) of the project.

By default the value is delivered as the variable. With `as = "file"`
the application is given `API_KEY_FILE`, the path of a file that holds
the value.

A secret is the whole of a variable's value. A
[template](environment.md#templates) cannot refer to a variable that
holds one.

A project's settings name a secret and never a store: `{ secret = {
store = "...", key = "..." } }` in `[tool.muru.env]` is refused.

## Binding a name

A name is bound by the layer for the one application or by the
operator's, as [the layers in each
mode](../how-it-works/configuration.md#the-layers-in-each-mode) sets
out:

| Run by | The name is bound by | With no binding |
| --- | --- | --- |
| `muructl run` | `[secrets]` in `muru.local.toml`; `--secret NAME=env:VARIABLE` or `NAME=file:PATH` | The variable of the same name in the environment `muructl run` has, the `.env` file's among it; `NAME_FILE` for `as = "file"` |
| `muructl serve` | `[secrets]` in `muru.serve.toml` and in the serve file; `MURU_SERVE_SECRET_NAME`; `--secret` | The container's variable of the same name; `NAME_FILE` for `as = "file"` |
| A daemon | `[app.NAME.secrets]` in `muru.deploy.toml` or an applied file; `muructl deploy --secret NAME=STORE:KEY`; `muructl app set --secret` | `[secrets.default]` in the daemon's file, when it sets one |

A secret that has no value by any of these is refused: `muructl run`
and `muructl serve` do not start, and a daemon refuses the deploy or
the apply before a release is made.

```
muru: error: secret db_password (DB_PASSWORD) is not bound: set DB_PASSWORD, or bind it in muru.local.toml [secrets]
```

### Under `muructl run` and `muructl serve`

A binding is another variable or a file:

```toml
# muru.local.toml, muru.serve.toml or the serve file
[secrets]
db_password = { env = "SHOP_DB_PASSWORD" }
api_key = { file = "/run/secrets/api-key" }
```

A relative file is taken from the directory of the file that names it.
The same is written `--secret db_password=env:SHOP_DB_PASSWORD`,
`--secret api_key=file:/run/secrets/api-key`, and under `serve` as the
variable `MURU_SERVE_SECRET_API_KEY=file:/run/secrets/api-key`. An
option is over a `MURU_SERVE_SECRET_NAME` variable, which is over the
serve file, which is over `muru.serve.toml`.

| Delivered | Bound to a variable | Bound to a file |
| --- | --- | --- |
| As the variable | The variable's value | The file's contents, less a newline at its end |
| `as = "file"` | Refused: bind it to a file | `NAME_FILE` is the file's path |

With no binding, the value is the variable of the secret's own variable
name: `DB_PASSWORD` for `DB_PASSWORD = { secret = "db_password" }`, and
`API_KEY_FILE` for one delivered as a file. It reaches the application
when its environment is [clean](environment.md) too. The start says
where each value comes from, and `--print-config` lists the same:

```
muru: secret db_password (DB_PASSWORD): from the environment
muru: secret api_key (API_KEY): the file /run/secrets/api-key (muru.serve.toml)
```

`muructl serve` has no stores. A container platform delivers a secret
as a variable or as a mounted file, and the [containers
guide](containers.md#secrets) shows both.

### Under a daemon

A binding is a store of the daemon's and a key in it:

```toml
# muru.deploy.toml, or any applied file
[app.shop.secrets]
db_password = { store = "vault", key = "prod/shop/db" }
api_key = { store = "local", key = "shop.api_key" }
```

`muructl deploy --secret db_password=vault:prod/shop/db` binds one name
for that deploy, and `muructl app set shop --secret
db_password=vault:prod/shop/db` records it in the application's
settings on the node. `muructl app show` lists each binding the
settings hold, whichever of the two set it, and `muructl app unset`
removes one by the secret's name:

```console
$ muructl app show shop
secrets.api_key = local:shop.api_key
secrets.db_password = vault:prod/shop/db
$ muructl app unset shop secrets.api_key
```

`muructl app show shop --json` gives the bindings as `secrets`, by the
secret's name with a `store` and a `key`, and the Admin API's
`SetAppSettings` takes them in the same form. `muructl app set
--secret` records a binding when NAME is written as a secret's name
is, in lower case, with no `:file` after the key; any other NAME is a
variable that takes the store's value.

The daemon's file may give a default, which binds every name nothing
else does:

```toml
# the daemon's file
[secrets.default]
store = "local"
key = "${app:name}.${secret:name}"
```

`${app:name}` is the application's name and `${secret:name}` the
secret's, so `db_password` of `shop` is the key `shop.db_password`.
The key is a template: it takes those two references, `$$` is a
literal `$`, and anything else that begins with a `$` refuses the
file. The key needs `${secret:name}`. A file store's key is one file's
name and has no `/`; a store such as Vault takes
`${app:name}/${secret:name}`. No default is set unless the file sets
one.

`muructl deploy`, `deploy --dry-run` and `muructl release show` name
each secret, its variables, the store and key and what bound it:

```
muru: note: secret db_password (DB_PASSWORD): vault:prod/shop/db ([app.shop.secrets] in muru.deploy.toml)
muru: note: secret api_key (API_KEY): local:shop.api_key (the daemon's [secrets.default])
```

## Stores

```toml
[secrets.store.local]
kind = 'file'                       # a directory of files, one per key

[secrets.store.ci]
kind = 'env'                        # variables of the daemon's own environment

[secrets.store.vault]
kind = 'exec'                       # a command that prints the value for a key
command = ['/usr/local/bin/vault-read', '${store:key}']
timeout = '5s'
```

A file store keeps each secret in a file named for its key, under the
daemon's state directory as `secrets/NAME` unless `path` names another
directory, readable only by the daemon's user. `muructl secret` manages
it, reading the value from standard input so that it never appears on a
command line or in a shell history:

```
printf '%s' "$PASSWORD" | muructl secret set local shop-db-password
muructl secret list local
muructl secret remove local shop-db-password
```

The daemon sets and removes the values of any file store whose
directory its user can write. A store whose directory something else
fills, such as a mounted Kubernetes Secret, the files a Vault Agent
renders or the output of a sync job, is kept from Muru's writes by the
directory itself: mount it read-only, or have it owned by another user
with no write permission for the daemon's. Muru reads such a store and
refuses a change to it, naming the store and the directory:

```console
$ printf '%s' "$PASSWORD" | muructl secret set mounted shop-db-password
muru: error: secret mounted/shop-db-password: the directory of the secret store mounted, /run/secrets/shop, cannot be written by the daemon's user (Read-only file system (os error 30)): Muru sets and removes values only in a directory that user can write
```

Muru creates a store's directory when it first sets a value there, for
the daemon's user alone. A directory that exists keeps the permissions
its owner has on it, and loses any its group and others have. The
values of an env or exec store are not Muru's to set.

An env store takes the value from the daemon's environment, for
container and CI deployments where the platform injects it. An exec
store runs the command with `${store:key}` replaced by the key and
takes its output, which is how Vault, a cloud secret manager or the
1Password command line are adapted; the command's exit status and the
timeout decide whether the value counts. In each word of the command
`$$` is a `$`, any other `$` is refused when the daemon reads its file,
and braces are text, so a shell's variable in an argument of `sh -c` is
written `$$NAME`.

The stores are read from the daemon's configuration file when the daemon
starts and again on `muructl daemon reload` (or SIGHUP), so a store added
or changed is there for the next release to start; a release already
running keeps the secrets it was given. The [daemon
guide](daemon.md#reloading-the-configuration) lists what else a reload
applies.

## Setting values

`muructl secret set`, `list` and `remove` ask the daemon when it is
running, so they work with `--instance` and on a daemon on another
machine. With no daemon running they work on the store's files, on the
machine that holds them, and give the same answers: a directory the
user running the command cannot write is refused the same way.

A secret is named by its store and key, or by the application and the
name its project gives it. For the second the daemon finds the store
and key as a deploy does, from the application's binding and then the
default:

```console
$ printf '%s' "$KEY" | muructl secret set --app shop stripe_key
muru: secret local/shop.stripe_key set
$ muructl secret remove --app shop stripe_key
muru: secret local/shop.stripe_key removed
```

A secret can be set before the application's first deploy.

A value is text. The ends of lines after it are removed, and it is not
empty and is at most 65536 bytes. It replaces the old value in one
step, so a release that starts at that moment reads the old value or
the new one. A key is not empty, has no `/` and does not start with a
`.`, for a removal as for a write. The running releases keep the value
they started with: [a new release](#delivery-under-a-daemon) reads the
new one.

`muructl secret list STORE` lists the keys that have a value, when each
was set and the applications' secrets that read it, and each key a
secret reaches that has no value:

```console
$ muructl secret list local
shop.db_password: shop's db_password (DB_PASSWORD); set 2026-12-08T09:14:02Z
shop.stripe_key: shop's stripe_key (STRIPE_KEY); not set
spare-key: set 2026-11-30T17:40:11Z
```

`muructl secret list --app APP` lists the application's secrets and
where each is kept: those its serving release names, those its
settings bind, and those set under the default:

```console
$ muructl secret list --app shop
db_password (DB_PASSWORD), bound by the daemon's [secrets.default]: local:shop.db_password, set 2026-12-08T09:14:02Z
stripe_key (STRIPE_KEY), bound by the daemon's [secrets.default]: local:shop.stripe_key, not set
```

No listing shows a value. A key of an exec store is listed as `read
when a release starts`, since its command is not run to list it. Each
change is an event, `secret.set` or `secret.removed`, that names the
store and the key.

`muructl deploy` and `deploy --dry-run` refuse a release while a secret
it names is bound to a key of a file or env store that has no value,
and name each one:

```
muru: error: secret stripe_key (STRIPE_KEY) has no value: the key shop.stripe_key of the store local is not set; set it with muructl secret set local shop.stripe_key
```

A program that works through the Admin API calls `SetSecret`,
`RemoveSecret` and `ListSecrets`, with a store and key or an
application and a secret's name. No call gives a value back.

## An operator's file

A declared release's `env` table and `[app.NAME.env]`, in a file given
to `muructl apply`, are the operator's, and may name a store and key
themselves beside plain values:

```toml
[app.shop.release.r42.env]
DJANGO_SETTINGS_MODULE = 'shop.settings'
DB_PASSWORD = { secret = { store = 'local', key = 'shop-db-password' } }
API_KEY = { secret = { store = 'vault', key = 'shop/api-key' }, as = 'file' }
```

`muructl deploy` takes the same with `--secret VARIABLE=STORE:KEY`, or
`--secret VARIABLE=STORE:KEY:file`, where VARIABLE is not the name of a
secret the project names. A [service of the
node](services.md) names its secrets this way.

## Delivery under a daemon

A secret delivered as a file is written to a file in the daemon's state
directory, under `run/h/NUMBER/secrets` for the release's number, that
only its owner can read, and `NAME_FILE` holds the path. The file
is removed when the release's host stops, and written again when it
starts; a release that fails to start leaves none. A command run with
the release gets files of its own, removed
when it ends, and a command that is refused before it starts leaves
none. Values are resolved when the release starts, from the stores as they are then;
rotating a secret therefore means deploying a new release, which gets
the usual drain and rollback. A key that loses its value after the
deploy, or a failing command of an exec store, fails the release with
a message naming the store and key, and never the value.

## Handling

Values are held only as long as needed and never written to the state
store, exports, events, logs or dry-run output, nor passed on a command
line. `muructl deployment export` and `deployment diff` show the name
or the store and key; `muructl secret list` and the events of a change
show the store and key only;
`--print-config`, `deploy --dry-run` and `release show` name where each
binding came from.

## Scenarios

**One project, three modes.** The project names `db_password`. On a
laptop the developer's shell or `.env` file sets `DB_PASSWORD`, and
`muructl run` takes it. In Kubernetes the Deployment sets `DB_PASSWORD`
from a Secret, and `muructl serve` takes it. On a daemon whose file has
the default above, `muructl secret set local shop.db_password` gives
the value and `muructl deploy` binds it. The project's file is the same
in all three.

**A mounted file.** `muru.serve.toml` binds `api_key = { file =
"/run/secrets/api-key" }`, the path the platform mounts the Secret at,
and the application reads the path from `API_KEY_FILE`.

**A shared node with Vault.** The operator's applied file, or the
project's `muru.deploy.toml`, binds `[app.shop.secrets] db_password = {
store = "vault", key = "prod/shop/db" }`. The application reads that
key and no other.
