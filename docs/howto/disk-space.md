# Disk space

Every `muructl deploy` adds a release, and a release keeps files: usually
an environment under the state directory, its bytecode, its static
directory and a log. Muru removes these only when asked. The
application's [data directory](data-directory.md), which every release
shares, is not a release's and goes only with the application, when
asked.

## Seeing what releases take

```console
$ muructl release list shop
RELEASE                  STATE      SERVING  WORKERS          COMMIT             DISK SOURCE
shop@r5                  ready      yes      4 (4x8)          -                14.0MB /srv/shop
shop@r4                  retained            1 (4x8)          -                14.0MB /srv/shop
                         warm until 09:36 UTC; a rollback to it is instant
shop@r3                  stopped             - (4x8)          -                14.0MB /srv/shop
                         superseded again
shop@r2                  failed              - (4x8)          -                14.0MB /srv/shop
                         the host exited with exit status: 1 before its workers were ready: cannot load app:nope: AttributeError: module 'app' has no attribute 'nope'
shop@r1                  stopped             - (4x8)          -                14.0MB /srv/shop
                         superseded again
```

`DISK` counts a release's environment, bytecode, static directory, log
and log archives,
with each hard-linked file counted once. With `--json`, `disk_freed_bytes`
says what removing the release would give back, which is less when uv's
cache also holds its environment's files. A release's source directory is
not counted.

## Removing old releases

`muructl release prune` removes old releases of one application, or of
every application when none is named. `--keep` says how many to keep:

```console
$ muructl release prune shop --keep 1
  shop@r1 (stopped, 14.0MB)
  shop@r2 (failed, 14.0MB)
Remove 2 releases, freeing 28.1MB? [y/N]
```

It lists each release it would remove with its state and what it would
free, then asks. `--yes` answers without asking, and without a terminal the
command is refused unless given `--yes`. `--dry-run` lists what would go,
what stays and why, and changes nothing.

`--keep N` keeps the N newest releases that have not failed, in addition
to these, which prune never takes:

- the release that serves

- the release a rollback restores

- any release that is still running, a retained one among them, or on
  its way to running

- a release a route's traffic split names, or the candidate of a rollout
  under way

`--keep 0` therefore still leaves the serving and rollback releases.

A failed release may still be needed for its logs, so prune keeps it until
both the serving and the rollback release were created after it. An
application with only one of those, or neither, keeps its failed releases.
Past that point a failed release is removed whatever N is, so a run of
failed deploys does not push out good releases.

A release that applied files declare stays unless `--force` is given,
since the next `muructl apply` would create it again. To remove one for
good, take it out of the files and apply them with `--prune`.

With the release go its environment, its bytecode, its static directory
and its log and log archives. `--keep-logs` leaves the log and archives.
A release's source directory is never touched, nor is the application's
data directory.

## Removing one release

`muructl release remove` removes the one release named:

```console
$ muructl release remove shop@r2
  shop@r2 (failed, 14.0MB)
Remove 1 release, freeing 14.0MB? [y/N]
```

It asks in the same way, with `--yes`, `--dry-run` and `--keep-logs`. A
failed release named this way goes at once, without waiting for the serving
and rollback releases to be newer. The releases prune never takes are
refused:

```console
$ muructl release remove shop@r5
muru: error: shop@r5 cannot be removed: it serves the application's traffic
```

So is a release that applied files declare, unless `--force` is given:

```console
$ muructl release remove shop@r3
muru: error: shop@r3 cannot be removed: applied files declare it, so the next apply creates it again: take it out of the files and apply them with --prune, or --force takes it
```

## Removing an application

`muructl app remove` removes a whole application: it drains whatever is
running and removes every release, with its environment, bytecode,
static directory and logs, and the output of its command runs. It keeps
the application's data directory and says where it is; `--data` removes
that too, with every database and file the releases shared:

```console
$ muructl app remove shop
  shop@r5 (ready, 14.0MB)
  shop@r4 (retained, 14.0MB)
  shop@r3 (stopped, 14.0MB)
Remove application shop and its 3 releases, freeing 42.1MB? [y/N] y
muru: removed, freeing 42.1MB
muru: the data directory /var/lib/muru/data/shop is kept; muructl app remove shop --data removes it too
```

A part of the data directory kept elsewhere, by `media_dir` or
`uploads_dir` or through a symbolic link, is not removed with it, and
the command says where it is.

It asks in the same way, with `--yes` and `--dry-run`. It is refused while
a route still sends traffic to the application, while a rollout of it is
under way, while a release of it is being built and while a run of one of
its commands is under way.

`muructl apply -f config/ --prune` removes the releases the files do not
declare in the same way, logs included.

## Caches

Muru keeps data that can be re-created in two places: the user cache,
which `muructl run` fills, and the daemon's state directory. `muructl
cache list` shows what each takes, with what uses it:

```console
$ muructl cache list
USER CACHE in /home/me/.cache/muru
  1.0.0/cp313                                 4.7MB  in use by the development run of shop
  1.0.0/cp314t                                4.7MB
  certs                                       4.0KB
  total 9.4MB
DAEMON DATA in /home/me/.local/state/muru
  1.0.0/cp313                                 4.7MB  in use by the release shop@r5
  uv-cache/shop                             412.0MB
  python/cpython-3.13-linux-x86_64-gnu      130.2MB  in use by the release shop@r5
  total 546.9MB
```

Name `user` or `daemon` to show one. The user cache is the one `muructl
run` uses; `--cache-dir` names another. The daemon's data comes from the
running daemon, and with none running from the state directory, which
`--state-dir` names.

### Pruning what is stale

`muructl cache prune` removes runtime libraries for versions other than
muructl's own, and downloaded Pythons no release uses:

```console
$ muructl cache prune
USER CACHE in /home/me/.cache/muru
  0.9.0/cp313 (4.7MB)
DAEMON DATA in /home/me/.local/state/muru
  python/cpython-3.12-linux-x86_64-gnu (118.0MB)
Remove 2 items, freeing 122.7MB? [y/N]
```

Name `user` or `daemon` for one area. `--version` or `--tag` removes
just the runtime libraries of that version or interpreter tag, muructl's
own included. Muru never prunes on its own.

### Clearing an area

`muructl cache clear user` or `muructl cache clear daemon` removes
everything in the area, and says that it is re-created on demand and that
a runtime library is fetched again, which needs the network or a wheel
directory (`MURU_WHEEL_DIR`, or `tools.wheel_dir`). The development
certificates stay unless `--certs` names them, since a browser or the
system may trust them.

Both commands ask first, with `--yes` and `--dry-run` as for releases.
What is in use is left and reported: a runtime library in use by a running
`muructl run` or release, and, while a release is being built or started,
uv's build cache, the Pythons and the current runtime library.
