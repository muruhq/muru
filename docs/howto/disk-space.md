# Disk space

Every `muructl deploy` adds a release, and a release keeps files: usually
an environment under the state directory, its bytecode, its static
directory and a log. Muru removes these only when asked. The
application's [data directory](data-directory.md), which every release
shares, is not a release's and goes only with the application, when
asked.

## Room on the file systems

`muructl status` has a `disk` line for each file system that the
daemon's directories are on, with where it is, what of Muru's is on it,
and its room:

```console
$ muructl status
...
disk     /var/lib/muru (state, run, log, cache, envs, uv-cache, sources, spool) 4.1GB free of 10.0GB
disk     /srv/site/data (data:site) 1.2GB free of 20.0GB, low
```

The daemon asks each directory it writes to which file system it is
on: the state, run, log and cache directories, the directories `envs`,
`uv-cache`, `python`, `sources`, `static` and `spool` in the state
directory, and each application's [data directory](data-directory.md)
as `data:APP`, with its media and uploads parts as `media:APP` and
`uploads:APP` where they are outside it. Directories on one file system
are one line, so a volume mounted on a directory inside the state
directory has a line of its own. A directory that does not exist yet is
on no line.

The figures are read when the status is asked for, so a volume that was
resized shows its new size at once. The room is what the daemon's user
may write, without the part a file system keeps for root. Where a
directory is not on a volume of a fixed size, the figures are those of
the file system it is on: for a Kubernetes `emptyDir` with a
`sizeLimit` that is the node's disk, not the limit.

With `--json` the file systems are `file_systems`, each with `device`,
`path`, `dirs`, `size_bytes`, `avail_bytes`, `inodes`, `inodes_avail`
and `low`. The admin API gives the same on `GetStatus`, and the
[metrics](metrics.md#what-is-reported) carry them as
`muru_filesystem_size_bytes`, `muru_filesystem_avail_bytes`,
`muru_filesystem_inodes` and `muru_filesystem_inodes_avail`. A
development run and `muructl serve` list theirs in `muructl status`: the
run directory, a run's files as `state`, the upload spool and the data
directory.

### A warning before one fills

`disk_warning` in the `[daemon]` table of the daemon's configuration
file is the room a file system must have left: a share of its size,
which holds for its inodes too, or a size.

```toml
[daemon]
disk_warning = "10%"
```

It is `10%` unless set, and `1GB` is a size. The daemon checks as it
starts and once a minute. A file system that goes under the threshold
is marked `low` in the status and raises the [event](events.md)
`disk.low`, a warning that names the file system, what of Muru's is on
it and the room left. Its subject is the first of the directories on
the file system, as the `disk` line lists them:

```
   412 09:14:02 warning  disk.low             data:site                the file system at /srv/site/data (data:site) has 1.2GB free of 20.0GB and 1310210 inodes free of 1310720, under the 10% of [daemon] disk_warning
```

When the file system has a tenth more than the threshold again, the
daemon raises `disk.recovered`. A file system that stays low raises
`disk.low` once, and once more each time the daemon starts while it is
low. `0%` turns the warning off, and `muructl daemon reload` takes a
changed value at the next check. [`muructl doctor`](doctor.md) warns of
each file system under the threshold.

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
not counted, unless the daemon stores it.

## Stored sources

A release [deployed as a snapshot](daemon.md#a-snapshot-of-the-source)
runs from a copy of its source that the daemon stores, under `sources`
in the state directory. `muructl release list` shows
`stored` and the start of the source's digest in the `SOURCE` column of
such a release, and counts the copy in its `DISK`. Releases made from
the same files share one copy.

`muructl source stored` lists what the daemon holds, for one application
or for all:

```console
$ muructl source stored shop
APP   DIGEST               FILES  SIZE    STORED                RELEASES
shop  sha256:9f2c5c0f4a6d  214    3.1MB   2026-12-06 09:12 UTC  shop@r4, shop@r5
shop  sha256:0b7e41c2d9aa  212    3.1MB   2026-12-05 17:40 UTC  shop@r3
total 6.2MB in /home/me/.local/state/muru/sources
```

A stored source is removed with the last release made from it, by any
of the ways a release is removed below, and what it took is part of
what that removal frees. One that no release was made from is removed
by the daemon an hour after it was stored. No command removes a stored
source on its own.

The daemon refuses to store an archive larger than `max_source_size`,
or one whose files come to more than that. The limit is 1GB unless the
`[daemon]` table sets it, and `muructl daemon reload` reads a change:

```toml
[daemon]
max_source_size = "4GB"
```

## Keeping a set number of releases

`keep_releases` has the daemon remove old releases itself. It is the
number of releases kept beside the one that serves and the one a
rollback restores. Set in the `[daemon]` table of the daemon's
configuration file, it holds for every application:

```toml
[daemon]
keep_releases = 3
```

An application's own number stands over the daemon's. It is set with
`muructl app set shop --keep-releases 5`, or as `keep_releases` in the
application's table of an applied file or of the
[`muru.deploy.toml` beside its source](daemon.md#the-file-beside-the-source):

```toml
[app.shop]
keep_releases = 5
```

After a release takes all of an application's traffic, by a deploy, a
promotion, a rollback or an apply, and again as each release it replaced
stops, the daemon removes what `muructl release prune --keep N` would,
and never the releases that command never takes (see
[removing old releases](#removing-old-releases)). The logs and log
archives of the removed releases go with them, and so do those of
releases that were already gone, as `muructl logs prune --orphaned`
removes them. A `release.retention` event says what was removed and how
much space it gave back, and a removal that fails is a
`release.retention_failed` warning event that changes nothing else.

With no `keep_releases` set, the daemon removes no release.
`muructl deployment show --effective` lists each application's number
with where it is set, and a change to the daemon's takes effect with
`muructl daemon reload`.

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
A [stored source](#stored-sources) goes with the last release made from
it. A source directory that the daemon does not store is never touched,
nor is the application's data directory.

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
static directory and logs, the output of its command runs, and the
sources the daemon stores for it. It keeps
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
own included.

### Having the daemon prune

`prune_cache` in the `[daemon]` table of the daemon's configuration
file has the daemon prune its own data itself, as `muructl cache prune
daemon` does:

```toml
[daemon]
keep_releases = 3
prune_cache = true
```

It is off unless set. With it, the daemon prunes at the two moments its
data goes stale:

- **When it starts as another version of Muru** than the daemon that
  last ran on its state directory, after an upgrade in place or a
  restart on a new package. The runtime libraries of the version before
  stay while a release still runs with them.

- **After releases are removed,** by `keep_releases`, `muructl release
  prune`, `muructl release remove`, `muructl app remove` or `muructl
  apply --prune`. One prune follows each of those, however many
  releases it removed.

What goes is what the command removes: runtime libraries of other
versions and downloaded Pythons that no release uses. What a release
uses stays, whatever the release's state, a stopped one included.

A prune that removed something raises the [event](events.md)
`cache.pruned`, which names what went, the space given back and why the
prune ran. A prune by hand through the daemon raises it too:

```
   431 10:02:41 notice   cache.pruned         cache                    removed runtime libraries 1.0.0/cp313; Pythons cpython-3.12-linux-x86_64-gnu, giving back 122.7MB, after releases were removed
```

A prune that fails raises the warning `cache.prune_failed` and changes
nothing else: the start or the removal before it stands.

`muructl deployment show --effective` lists `prune_cache` with where it
is set, and `muructl daemon reload` reads a change. The user cache is
pruned only by hand, and a development run and `muructl serve` have no
such setting.

### Clearing an area

`muructl cache clear user` or `muructl cache clear daemon` removes
everything in the area, and says that it is re-created on demand and that
a runtime library is fetched again, which needs the network or a wheel
directory (`MURU_WHEEL_DIR`, or `tools.wheel_dir`). Certificates are
not cache: the [certificate store](https.md#certificates) is in the
state directory, and neither command touches it.

Both commands ask first, with `--yes` and `--dry-run` as for releases.
What is in use is left and reported: a runtime library in use by a running
`muructl run` or release, and, while a release is being built or started,
uv's build cache, the Pythons and the current runtime library.
