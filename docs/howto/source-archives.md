# Packing a project's source

`muructl source pack` writes the files of a project as one archive, for
a deploy to a machine the project's directory is not on. `muructl source
list` shows what would go in. Neither needs a daemon. On the daemon's
own machine, [`muructl deploy --snapshot`](local-development.md#deploying-a-snapshot)
packs the same files and deploys the copy.

```console
$ muructl source list
.gitignore
manage.py
pyproject.toml
shop/__init__.py
shop/templates/index.html
uv.lock
$ muructl source pack -o shop.tar
muru: packed 6 file(s), 48211 bytes, into /home/shop/site/shop.tar (57344 bytes)
muru: digest sha256:9f2c5c0f4a6d8e1b3a7c9d0e2f4a6b8c0d1e3f5a7b9c1d3e5f7a9b0c2d4e6f80
muru: metadata commit = 4be1c0a9d2f3e4b5a6c7d8e9f0a1b2c3d4e5f6a7
muru: metadata ref = refs/heads/main
```

Both take the project's directory as an argument, and use the current
directory without one.

## What goes in

The project's files and symbolic links, without:

- `.git`;

- virtual environments: a directory named `.venv`, or one that holds a
  `pyvenv.cfg`;

- bytecode: `__pycache__` directories, and `.pyc` and `.pyo` files;

- the project's `muru.local.toml`;

- what the project's `.gitignore` files leave out.

The first four are never packed. The `.gitignore` files are read
whether or not the directory is a git checkout, and files that are not
committed are packed like the rest. A directory with no file in it is
not packed.

A project adds to and takes from the list in its settings, in a
`[tool.muru.pack]` table, or `[pack]` in a `muru.toml`:

```toml
[tool.muru.pack]
include = ["staticfiles/**"]    # packed although .gitignore leaves it out
exclude = ["tests", "docs/**", "*.md"]
```

Each pattern is a glob against a path relative to the project, and one
that matches a directory takes everything in it. `exclude` is applied
after `include`. For one command, `--include GLOB` and `--exclude GLOB`
add to the table's, and `--include-ignored` packs everything
`.gitignore` leaves out.

A symbolic link is packed as a link. One that leads out of the project,
by an absolute path or by `..`, stops the pack with an error naming it:
leave it out with `exclude`.

## The archive

The archive is a tar file, not compressed. The same files give the same
bytes on any machine: the entries are in the order of their paths, none
has an owner, each has the time 2000-01-01T00:00:00Z, and a file's mode
is 644, or 755 when its owner may execute it. Packing a tree twice, or
on two machines, gives archives with the same digest, and the digest
changes when a file's name, content or executable bit does.

`-o FILE` names the archive. It may be inside the project, where it is
not packed into itself. `-o -` writes the archive to standard output,
and what the command says to standard error:

```
muructl source pack -o - | gzip > shop.tar.gz
```

## The digest and the commit

`--json` prints what was packed as JSON:

```console
$ muructl source pack -o shop.tar --json
{
  "project": "/home/shop/site",
  "archive": "/home/shop/site/shop.tar",
  "format": "tar",
  "digest": "sha256:9f2c5c0f4a6d8e1b3a7c9d0e2f4a6b8c0d1e3f5a7b9c1d3e5f7a9b0c2d4e6f80",
  "size": 57344,
  "files": 6,
  "files_size": 48211,
  "metadata": {
    "commit": "4be1c0a9d2f3e4b5a6c7d8e9f0a1b2c3d4e5f6a7",
    "ref": "refs/heads/main"
  }
}
```

`digest` is the SHA-256 of the archive. `metadata` holds what
[`muructl deploy` records](daemon.md#where-a-release-came-from) of a git checkout: `commit`,
`ref`, and `dirty` when the checkout has changes that are not
committed. It is empty outside a checkout and with `--no-git-metadata`.

`muructl source list --json` prints each file with its `size`, its
`mode` and, for a symbolic link, the `link` it holds.


## Sources the daemon stores

[`muructl deploy --snapshot`](daemon.md#a-snapshot-of-the-source) packs
a project as `muructl source pack` does and deploys the copy the daemon
stores, with no archive written by hand.

A daemon takes an archive through the `StoreSource` call of its
[admin API](admin-api-client.md), unpacks it into its state directory
and makes releases from that copy. The call's first message names the
application, the archive's digest and its size, and the messages after
it carry the archive's bytes. The daemon checks the digest before it
unpacks anything, and answers with the stored source. A deploy then
names the source by its digest, in `stored_source`, where it would name
a directory in `source`.

The copy is read-only, for the release as for everyone else. A release
keeps the files it writes in its [data directory](data-directory.md).

An archive whose digest the daemon already holds for the application
is not stored again, so an upload may be repeated. The daemon refuses
an archive that is compressed, that is larger than its
[`max_source_size`](disk-space.md#stored-sources), or that holds an
absolute path, a path with `..`, a link that leads out of the tree, or
anything that is not a file, a directory or a symbolic link. A refused
archive leaves nothing behind.

In a file given to `muructl apply`, a release names a stored source
with a table in place of the directory:

```toml
[app.shop.release.r7]
source = { stored = "sha256:9f2c5c0f4a6d8e1b3a7c9d0e2f4a6b8c0d1e3f5a7b9c1d3e5f7a9b0c2d4e6f80" }
```

`muructl source stored` lists the sources a daemon holds, and
[Disk space](disk-space.md#stored-sources) says when they are removed.
