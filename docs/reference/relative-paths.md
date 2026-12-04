# Relative paths

What a relative path on a muructl command line, in a variable or in a
configuration file is relative to depends on what the path names. There
are four cases, and a flag and the key it stands for mean the same
directory.

## A directory that belongs to the release

A static entry's directory, an entry of `sendfile_roots`, a named
place's default, a place value in `env` and a service's `cwd` are
directories in the source: the project, for `muructl run` and `muructl
serve`. A plain relative path means the same as `source:PATH`.

`NAME:SUBDIR` is a place reference and is never read as a path, so
`media:public` is `public` in the media part of the data directory and
`reports:out` is `out` in the place `reports`. A directory whose name
has a colon in its first part is written `./x:y`.

`..` and an absolute path are refused. A directory outside the source
is a [named place](../howto/places.md). A static entry that one machine
writes may name an absolute path: `--static` on `muructl run` and
`muructl serve`, `MURU_SERVE_STATIC`, and `[[static]]` in
`muru.local.toml` and the serve file.

## A file or directory muructl reads for the project

These are relative to the project, and `..` and an absolute path are
allowed:

| Flag | Key |
| --- | --- |
| `--python`, when the value has a directory in it | `python` in `[tool.muru]` |
| `--env-file` | `env_file` in the run table |
| `--tls-cert`, `--tls-key` | `tls_cert`, `tls_key` in the run table |
| `--reload-dir` | `reload_dirs` in the run table |
| `--access-log-file` on `muructl run` | `access_log_file` in the run table |
| `--data-dir` | `data_dir` in the run table, the serve table and the serve file |
| `--static-dir` on `muructl serve` | `static_dir` in the serve table and the serve file |
| `--place NAME=DIR` | `[places]` in `muru.local.toml` and the serve file, and in the run and serve tables |

For `muructl deploy` and `muructl render` the project is the source
they are given.

A `--python` value with no directory in it, such as `3.13` or
`python3.13`, is not a path: it is a version request or a command found
on `PATH`, whatever files are in the directory the command runs in. An
interpreter at the top of the project is written `./python3.13`.

A place binding is a directory in the project when it is relative, with
no `..` in it. [Named places](../howto/places.md#binding-a-place) says
which sources take an absolute path.

## Which project, where the machine keeps things, and outputs

These are relative to the directory the command runs in:

- the project argument and `--chdir`

- `--config`, `-f` and `--apply`

- `--state-dir`, `--run-dir`, `--log-dir`, `--cache-dir` and
  `--runtime-dir`, with the variables that stand for them
  (`MURU_STATE_DIR`, `MURU_RUN_DIR`, `MURU_LOG_DIR`, `MURU_CACHE_DIR`,
  `MURU_DAEMON_CONFIG`, `MURU_SERVE_CONFIG`, `MURU_SERVE_RUN_DIR`,
  `MURU_SERVE_RUNTIME_DIR`) and `MURU_UV`

- `muructl build --target`, `-o` and `--dir`

## A path written in a file

A path written in a file is relative to that file's directory. For the
project's own file that is the project, which is why a key means what
its flag means. A file `muructl apply` reads and the daemon's own
configuration file take their relative paths from their own
directories.

The serve file that `muructl serve --config` names is the exception. A
relative path in it is taken from the project, wherever the file is,
since every path it holds names something of the project's.

## Examples

Run from `/home/me`, with the project in `/home/me/proj`:

| What is typed | What it means |
| --- | --- |
| `muructl run proj --python .venv/bin/python` | `/home/me/proj/.venv/bin/python` |
| `muructl run proj --python ../venvs/a/bin/python` | `/home/me/venvs/a/bin/python` |
| `muructl run proj --python python3.13` | a version request or a `PATH` lookup |
| `muructl run proj --env-file .env` | `/home/me/proj/.env` |
| `muructl run proj --static /assets=build/assets` | `/home/me/proj/build/assets` |
| `muructl run proj --static /files=media:public` | `public` in the media part of the data directory |
| `muructl run proj --static /x=../shared` | refused: it leaves the source |
| `muructl run proj --static /x=/srv/shared` | `/srv/shared` |
| `data_dir = "var"` in `/etc/shop/serve.toml`, for `muructl serve proj --config /etc/shop/serve.toml` | `/home/me/proj/var` |
| `sendfile_roots = ["reports:out"]` | `out` in the place `reports` |
| `muructl run proj --place reports=out` | `/home/me/proj/out` |
| `muructl serve proj --run-dir run` | `/home/me/run` |
| `muructl build proj --target out/venv` | `/home/me/out/venv` |

Every directory the application is given, in `MURU_DATA_DIR`,
`MURU_PLACE_NAME` and the rest, is an absolute path.
