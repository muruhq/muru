# Environment variables

The variables Muru sets for an application's host and workers, its
[commands](../howto/commands.md), `muructl exec` and the instances of a
[managed server](../howto/managed-servers.md). Muru alone sets
them: a variable of the same name in `[tool.muru.env]`, from `muructl
deploy --env` or in the shell that started `muructl` is replaced, and a
place the application does not have is left unset rather than
inherited. An `env` [template](../howto/environment.md#templates) refers
to one as `${env:NAME}`.

| Variable | Set to |
| --- | --- |
| `MURU_APP` | The application's name |
| `MURU_RELEASE` | The release, such as `r3`: under `muructl run` and `muructl serve` `r1`, then `r2` and so on as a reload starts each release, and under `muructl detour run` the release ID the daemon gives the detour, such as `dev-7f3a`. Not set for a command `muructl` runs itself for a project |
| `MURU_RELEASE_DIR` | The release's source directory, which is also the working directory |
| `MURU_DATA_DIR` | The application's [data directory](../howto/data-directory.md), shared by every release; not set under `muructl serve` without `--data-dir` |
| `MURU_MEDIA_DIR` | The data directory's media part, the one part ever served, by [file hints](../howto/file-hints.md) and `media:` static entries |
| `MURU_UPLOADS_DIR` | The data directory's uploads part, never served, where `upload.save()` puts a file by default |
| `MURU_STATIC_DIR` | The release's own directory of built static files, named `static:` in [static entries](../howto/static-files.md#built-files) |
| `MURU_PLACE_NAME` | One for each [named place](../howto/places.md) of the application, `NAME` the place's name in upper case: the absolute path of its directory |
| `MURU_COMMAND` | The declared command that runs, in a command |
| `MURU_GROUP` | The worker's group, in a worker |
| `MURU_WORKER_ID` | The worker's index within its group, from 0, in a worker: the same as `muru.context().worker_id`, and given to the worker that replaces it. Not set in the host or a command |
| `MURU_DEVELOPMENT` | `1` in a development run, `muructl run` without `--public` or `muructl detour run`, for its host, workers and commands; not set under the daemon or `muructl serve`. `muru.context().development` says the same |
| `MURU_TUNNEL_URL` | The public address of a development run's [tunnel](../howto/tunnel.md), such as `https://calm-river-example.trycloudflare.com`, under `muructl run --tunnel`; not set otherwise |
| `MURU_HTTP_BIND` | Where a managed server's instance listens: `unix:/path` or `127.0.0.1:PORT` |
| `MURU_SERVER_INDEX` | A managed server's instance's index, from 0 |
| `PORT` | The port a managed server's instance listens on, when it binds a port |
| `MURU_LOG_LEVEL`, `MURU_LOG_FORMAT` | Python logging's defaults |
| `PATH` | What the process has otherwise, with the directory of the application's interpreter put first, so `python` and the environment's scripts are the application's. Not for a managed server's instances |
| `VIRTUAL_ENV` | The application's virtual environment, when its interpreter is in one. Not for a managed server's instances |

These are the same however the application runs: under the daemon,
`muructl run`, `muructl serve` and `muructl detour run`. Only
`MURU_DEVELOPMENT`, `MURU_TUNNEL_URL`, the release names above and
where the data and static directories are, below, differ.

Where the data and static directories are depends on how the
application runs:

| How the application runs | `MURU_DATA_DIR` | `MURU_STATIC_DIR` |
| --- | --- | --- |
| The daemon | `STATE/data/APP`, or the application's `data_dir` | `STATE/static/APP/RELEASE` |
| `muructl run` | `runs/NAME-HASH/data` in the user state directory, or `--data-dir`, or the run table's or `muru.local.toml`'s `data_dir` | `runs/NAME-HASH/static` in the user state directory |
| `muructl serve` | `--data-dir`, `MURU_SERVE_DATA_DIR` or the serve table's `data_dir`; none otherwise | `staticfiles` in the project, or `--static-dir` |
| `muructl command run` and `muructl exec` with no application | as `muructl run` without `--data-dir`, or as `muructl serve` in an environment `muructl build --deployment` made or with `MURU_COMMAND_AS=serve` ([the places of a command](../howto/commands.md#the-places-of-a-command-muructl-runs-itself)) | likewise |

`MURU_MEDIA_DIR` and `MURU_UPLOADS_DIR` are `media` and `uploads` in the
data directory unless the daemon's `media_dir` and `uploads_dir`, or
serve's `--media-dir` and `--uploads-dir`, move them.

## External commands

The variables `muructl NAME` sets for an
[external command](../howto/external-commands.md), the executable
`muructl-NAME` it runs, beside the environment `muructl` was run with:

| Variable | Set to |
| --- | --- |
| `MURUCTL` | The path of the `muructl` executable that ran the command |
| `MURUCTL_VERSION` | That muructl's version, as `muructl --version` prints it |
| `MURU_PROJECT` | The directory the command was run in, when it is a project; not set otherwise |
| `MURU_PROJECT_FILE` | The project's settings file, its `muru.toml` or `pyproject.toml`; not set when the directory is not a project |
