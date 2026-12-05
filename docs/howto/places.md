# Named places

An application often needs directories that are neither its source nor
its [data directory](data-directory.md): data sets, generated reports,
model files, a library of reference material. A project declares each
one by name, each way Muru runs says where it is, and settings and the
application refer to it by that name.

```toml
[tool.muru.places]
datasets = {}
reports = "media:reports"
archive = "reports:archive"
fixtures = "tests/fixtures"

[tool.muru]
sendfile_roots = ["reports:", "archive:"]

[[tool.muru.static]]
path = "/datasets/"
dir = "datasets:public"
```

The application reads where each is from its environment:

```python
REPORTS = os.environ["MURU_PLACE_REPORTS"]
```

## Declaring a place

Each entry of `[tool.muru.places]`, or of `[places]` in a `muru.toml`,
declares one place:

| Written as | Means |
| --- | --- |
| `datasets = {}` | A place with no default. Every way the project runs must bind it. |
| `reports = "media:reports"` | A default inside a place Muru provides: `media:`, `data:`, `uploads:`, `static:` or `source:`, with a directory in it after the colon. |
| `archive = "reports:archive"` | A default inside another named place. |
| `fixtures = "tests/fixtures"` | A default in the project's source, the same as `source:tests/fixtures`. |
| `reports = { default = "media:reports", create = "dir" }` | The table form, which also says whether Muru [makes the directory](#making-the-directory). |

A name is lower-case letters, digits and underscores, starting with a
letter. `source`, `media`, `static`, `data`, `uploads`, `header` and
`unix` cannot be used as names.

A default is never an absolute path, and a relative one may not leave
the source with `..`. Where a place really is on one machine is said by
a binding.

## Binding a place

A binding gives a place's directory and replaces its default. It is an
absolute path, a relative path, or a reference to another place:

```toml
[places]
datasets = "/Volumes/research/datasets"
reports = "var/reports"
archive = "datasets:archive"
```

Where it is written depends on how the project runs.

### Under muructl run

| Written in | May hold |
| --- | --- |
| `[tool.muru.run.places]` in the project's file (`[run.places]` in a `muru.toml`) | a directory in the project |
| `[places]` in `muru.local.toml` | a directory in the project, or an absolute path |
| `--place NAME=DIR`, which may be repeated | a directory in the project, or an absolute path |

Each replaces the one above it. A relative path is taken from the
project in all three, whichever directory the command runs in, and has
no `..` in it: a directory outside the project is given as an absolute
path. `[tool.muru.run.places]` is committed with the project, so an
absolute path there is refused. It gives a place that has no default a
directory for development:

```toml
[tool.muru.places]
datasets = {}

[tool.muru.run.places]
datasets = "tests/sample-datasets"
```

Every checkout then runs with the sample data, `muructl serve` and the
daemon still refuse to start until `datasets` is bound, and
`muru.local.toml` or `--place` names the real directory on a machine
that has it:

```
muructl run --place datasets=/Volumes/research/datasets
```

`muructl command run` and `muructl exec` with no run up use the same
bindings from `[tool.muru.run.places]` and `muru.local.toml`.

### Under muructl serve

| Written in | May hold |
| --- | --- |
| `[tool.muru.serve.places]` in the project's file | a directory in the project |
| `[places]` in the [serve file](containers.md#the-serve-file) that `--config` or `MURU_SERVE_CONFIG` names | a directory in the project, or an absolute path |
| `MURU_SERVE_PLACE_NAME`, the place's name in upper case | a directory in the project, or an absolute path |
| `--place NAME=DIR`, which may be repeated | a directory in the project, or an absolute path |

Each replaces the one above it. A relative path is taken from the
project in all four and has no `..` in it. The serve table is
committed with the project, so an absolute path there is refused. A
volume is bound where the image's layout is written, with the serve
file, the variable or the option:

```dockerfile
ENV MURU_SERVE_PLACE_DATASETS=/datasets
```

```
docker run -v research:/datasets registry.example.com/shop
```

A command run in the image with `muructl command run` binds its places
the same way when it takes [`muructl serve`'s
places](commands.md#the-places-of-a-command-muructl-runs-itself), as it
does in an image `muructl build --deployment` made; otherwise it binds
them as `muructl run` does, from the run table and `muru.local.toml`.

### Under the daemon

An application's bindings are in its `[app.NAME.places]` table, in a
file `muructl apply` reads. They are the application's, shared by every
release of it, as its data directory is:

```toml
[app.shop.places]
datasets = "/srv/research/datasets"
reports = "reports"

[app.shop.release.r1]
source = "site/app"
```

A relative path is taken from the file's own directory, as a release's
`source` is, so `reports` here is the directory `reports` beside the
file. A change applies to the releases started after it.

Places every application on the node may use go in `[places]` in the
[daemon's configuration file](daemon.md#the-daemons-configuration-file),
where a relative path is taken from that file's directory:

```toml
[places]
research = "/srv/research"
```

An application's own binding replaces a machine-wide one of the same
name, and may refer to one: `datasets = "research:datasets"`. `muructl
daemon reload` applies a change to the releases started after it.

A file may bind a place the project does not declare, for a static
entry or an `env` value that the file itself adds:

```toml
[app.shop.places]
handbook = "/srv/handbook"

[app.shop.env]
HANDBOOK_DIR = { place = "handbook" }
```

A file states an application's bindings in full: a binding the file
no longer has is removed. The apply is refused when a release of the
application still needs it, saying which release and which place.

`muructl deployment export` writes an application's bindings with its
table, and its releases' settings with the place references as they
were written.

## A place that is not bound

A place with no default and no binding stops the release from starting,
and the message says how to bind it:

```
place datasets has no directory: bind it with [places] in muru.local.toml or --place datasets=DIR
```

Under the daemon the deploy or the apply fails with the same message,
naming `[app.NAME.places]`.

A binding for a name that the project does not declare and no setting
uses is refused too, with the closest declared name:

```
place "dataset" is bound but nothing declares or uses it; did you mean "datasets"?
```

Under the daemon a name in `[app.NAME.places]` is refused only when no
release of the application declares or uses it, so a binding that an
older release still needs stays while a newer one is deployed. The
machine-wide `[places]` are not checked this way.

## Referring to a place

`NAME:` is the place's directory and `NAME:SUBDIR` a directory in it,
wherever a release names a directory: `sendfile_roots`,
`--sendfile-root`, a static entry's `dir` and `--static`. What follows
the colon stays inside the place: `..` and an absolute path are
refused.

A lower-case name followed by a colon is always read as a place. One
that names no place is an error, with the closest name there is. A
directory whose name really has a colon in it is written with `./` in
front, as in `./archive:2026`.

References are resolved when a release starts, in any order: `archive =
"reports:archive"` may be written before `reports`, and binding
`reports` somewhere else moves `archive` with it. Places that refer to
each other in a circle are refused, naming the chain:

```
place archive refers to itself: archive -> reports -> archive
```

A default in the source belongs to each release's own source, so a
canary and a rollback each have their own.

## Absolute paths

In the settings a project shares between every way it runs, a file hint
root, a static entry's directory and a place's default are a place
reference or a relative path in the source. An absolute path there is
refused:

```
[tool.muru] sendfile_roots: "/srv/shop/reports" is an absolute path; declare a place in [tool.muru.places] and bind it where the project runs
```

Declare the place and give the path in a binding:

```toml
# pyproject.toml
[tool.muru.places]
reports = {}

[tool.muru]
sendfile_roots = ["reports:"]
```

```toml
# muru.local.toml
[places]
reports = "/srv/shop/reports"
```

The same holds for `--sendfile-root` on `muructl run`, `muructl serve`
and `muructl deploy`, for `--static` on `muructl deploy`, and for a
release's table in a file `muructl apply` reads. A static entry that
[one machine writes](static-files.md#one-machines-entries), `--static`
on `muructl run` and `muructl serve` among them, may name an absolute
path. An [upstream's](upstreams.md)
`sendfile_roots` are absolute paths, or name one of the daemon's
machine-wide places.

## What is served

Naming a place does not serve it. Files in a place reach a client only
when `sendfile_roots` or a static entry's `dir` refers to it.

A place may be in the data directory or the uploads part, such as
`models = "data:models"`, and the application is given it. Such a place
is refused as a file hint root and as a static directory, as [the data
directory itself is](data-directory.md#what-is-served).

## In the application

Every process of the application, its workers, its
[commands](commands.md) and its [services](services.md), has one
variable for each place: `MURU_PLACE_` and the place's name in upper
case, holding the directory's absolute path.

| Place | Variable |
| --- | --- |
| `datasets` | `MURU_PLACE_DATASETS` |
| `reports` | `MURU_PLACE_REPORTS` |

Muru alone sets these variables. Under `muructl run` and `muructl
serve` a `MURU_PLACE_` variable in the environment they were started
with does not reach the application.

A library that reads a variable of its own is given a place through an
`env` value, a table with `place` in place of text:

```toml
[tool.muru.env]
HF_HOME = { place = "models" }
NLTK_DATA = { place = "datasets:nltk" }
```

The value is the place's absolute path, or that of the directory in
it. It is allowed wherever an `env` table is: `[tool.muru.env]`, an
application's `[app.NAME.env]`, a release's, a service's and a
command's. The places
Muru provides may be named too: `data`, `media`, `uploads`, `static`
and `source`.

A value that needs more than the path is a
[template](environment.md#templates), with the place inside it:

```toml
[tool.muru.env]
MODEL_CACHE = { template = "${place:models}/cache" }
PATH = { template = "${place:tools}/bin:${env:PATH}" }
```

A [command line](environment.md#command-lines) names a place the same
way, in any argument of a command's `run`, a service's `command` or a
managed server's `command`:

```toml
[tool.muru.services.thumbnailer]
command = ["thumbnailer", "--cache", "${place:data}/thumbs"]
```

A place named there counts as used, like one an `env` value names.

## Making the directory

A place's directory must exist when the release starts. A missing one
stops the start, naming the place and the directory:

```
place reports: the directory /srv/state/data/shop/media/reports does not exist; make it, or set create on the place
```

A place may ask Muru to make it:

```toml
[tool.muru.places]
reports = { default = "media:reports", create = "dir", mode = 0o750 }
archive = { default = "reports:archive", create = "parents" }
```

| `create` | What Muru does at start |
| --- | --- |
| `"no"` | Nothing. A missing directory stops the start. This is the default. |
| `"dir"` | Makes the directory. Its parent must exist. |
| `"parents"` | Makes the directory and every missing directory above it. |

`mode` is the permissions each directory Muru makes is given, as an
octal number. Without it a new directory has the permissions the
process's umask leaves. A directory that already exists is left as it
is, mode and owner both.

A binding may say the same in its table form, with `path` for the
directory, and what it says replaces the declaration's:

```toml
[app.shop.places]
reports = { path = "/srv/reports", create = "dir" }
```

Under a daemon whose applications run as [their own users](users.md),
the directory is made as the application's user, so the user must be
able to write the directory it is made in.

Muru makes the media and uploads parts of the data directory itself.

## Seeing the places

`muructl run` and `muructl serve` print each place when they start,
beside the data directory's lines:

```
place datasets  /Volumes/research/datasets
place reports   /Users/me/Library/Application Support/muru/runs/shop-3f9a1c2e7b40/data/media/reports
```

`muructl run --print-config` and `muructl serve --print-config` show
the bindings in force and where each came from. A place given through
another keeps its reference beside the directory:

```text
# place datasets is /Volumes/research/datasets ([places] in ./muru.local.toml).
# place reports is /srv/shop/data/media/reports (its default in [tool.muru.places]; as media:reports).
# place archive is /srv/shop/data/media/reports/archive (its default in [tool.muru.places]; as reports:archive).
```

Under the daemon, `muructl release show` lists a release's places with
the directory a start of it resolves for each now and where each came
from: Muru for `data`, `media`, `uploads` and `static`, the project's
default, `[app.NAME.places]` or the daemon's `[places]`. A place given
through another says so:

```console
$ muructl release show shop@r3
...
places
  data      /var/lib/muru/data/shop (Muru)
  media     /var/lib/muru/data/shop/media (Muru)
  uploads   /var/lib/muru/data/shop/uploads (Muru)
  static    /var/lib/muru/static/shop/r3 (Muru)
  datasets  /srv/research/datasets ([app.shop.places]; as research:datasets)
  reports   /var/lib/muru/data/shop/media/reports (the project; as media:reports)
places and vars are what a start resolves now; a change reaches the processes started after it
```

A process that is running keeps the directories it started with, so a
binding changed since then reaches the processes started after the
change. The same list is shown by `muructl release show --json`,
`muructl deploy --dry-run` for the release it would create, `muructl
debug inspect` (under `muructl run` and `muructl serve` too) and
`muructl deployment show --effective`. `muructl apply --dry-run` and
`muructl deployment diff` name the running releases that take a change
to `[app.NAME.places]` when their processes next start.

## A value built from a place

A directory in a place that several settings name is declared once as
a [named value](environment.md#named-values) and referred to as
`${var:NAME}`:

```toml
[tool.muru.vars]
workers_dir = "${place:data}/workers"

[tool.muru.services.worker]
command = ["worker", "--state", "${var:workers_dir}"]

[tool.muru.env]
WORKERS_DIR = { template = "${var:workers_dir}" }
```
