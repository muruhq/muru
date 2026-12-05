# Move to a new Python version

Under the daemon, each release names the interpreter it runs on, so a
new version of Python is a new release. It starts beside the release
that serves, on an environment of its own, and takes no traffic until
you move it there. If it is not right, a rollback puts the old
interpreter back at once, since its release is still running.

In about ten minutes you will deploy a small application on Python
3.13, deploy the same source on the free-threaded build of 3.14 beside
it, see which interpreter each release runs on, move the traffic to the
new one, roll back to 3.13, and then make 3.14t the project's own
choice.

This tutorial assumes you have done [deploy with the daemon and roll
back](deploy-and-roll-back.md), and that you have uv, which Muru uses to
find interpreters and build environments.

## A project that names its Python

```
mkdir versions && cd versions
uv init --bare --python 3.13 --pin-python
```

That writes a `pyproject.toml` that requires 3.13 or later, and a
`.python-version` file holding `3.13`, which is the project's request
for an interpreter. Save this as `app.py`:

```{literalinclude} code/versions/app.py
:language: python
```

Each response says which release answered it, the version of Python
that runs it, and whether the GIL is enabled.

Add this table to `pyproject.toml`:

```{literalinclude} code/versions/pyproject.toml
:language: toml
:start-at: "[tool.muru]"
```

Then lock the project, which has no dependencies but needs a lock for
the daemon to build its environment from:

```
uv lock
```

The project has no `.venv`. The daemon builds each release an
environment of its own from `uv.lock`, on the interpreter that release
asks for, so two releases of one source can run on two versions of
Python.

## Deploy on 3.13

Start the daemon if it is not running:

```
muructl daemon start
```

```
muru: daemon started (pid 41560), serving on http://127.0.0.1:9080, log /Users/you/Library/Logs/muru/daemon.log
```

Deploy the project as the application `versions`:

```
muructl deploy versions .
```

```
muru: release versions@r1 is ready and serving
muru: versions is at http://versions.localhost:9080/
```

```
curl http://127.0.0.1:9080/
```

```
Hello from versions@r1
Python 3.13.16 (main, Oct 14 2026, 00:55:38) [Clang 23.1.3 ]
The GIL is enabled
```

`muructl release show versions@r1` says what the release runs on, and
where the request for it came from:

```
python       /Users/you/.local/bin/python3.13 (3.13.16, cp313), requested 3.13 from .python-version
environment  /Users/you/Library/Application Support/muru/envs/versions/r1 (built, build.when = auto)
```

The daemon found a Python for `3.13` through uv, built the release's
environment from `uv.lock` in its state directory, and gave it Muru's
runtime library built for that interpreter. When the machine does not
have the Python a release asks for, the daemon downloads it as it
builds the environment.

## Deploy the same source on 3.14t

```
muructl deploy versions . --python 3.14t --hold
```

```
muru: release versions@r2 is ready and held: not serving
muru: muructl preview versions@r2 opens a preview of it
```

`--python` names the interpreter for this release, ahead of the
project's `.python-version`, and `3.14t` asks for the free-threaded
build of 3.14. `--hold` starts the release and leaves it out of
traffic. The daemon built a second environment from the same `uv.lock`,
on 3.14t this time, and started the release's host and worker beside
those of `r1`, which still answers every request:

```
curl http://127.0.0.1:9080/
```

```
Hello from versions@r1
Python 3.13.16 (main, Oct 14 2026, 00:55:38) [Clang 23.1.3 ]
The GIL is enabled
```

## Two releases, two interpreters

```
muructl release list versions
```

```
RELEASE                  STATE      SERVING  WORKERS          COMMIT             DISK SOURCE
versions@r2              ready               1 (1x4)          -                 4.8MB /Users/you/versions
                         held: not serving; muructl preview versions@r2 previews it
versions@r1              ready      yes      1 (1x4)          -                 4.4MB /Users/you/versions
```

Both releases are ready, from the same source. `r1` serves, and `r2` is
held. `muructl release show versions@r2` names its interpreter:

```
python       /Users/you/.local/bin/python3.14t (3.14.5, cp314t, free-threaded), requested 3.14t from --python
environment  /Users/you/Library/Application Support/muru/envs/versions/r2 (built, build.when = auto)
```

A held release can be reached on purpose with its preview header, which
`muructl preview --header` prints:

```
curl -H "$(muructl preview versions@r2 --header)" http://127.0.0.1:9080/
```

```
Hello from versions@r2
Python 3.14.5 free-threading build (main, May 10 2026, 19:22:49) [Clang 22.1.3 ]
The GIL is disabled
```

The same code runs on the free-threaded build, with the GIL disabled, so
the threads of its worker run Python in parallel.
`muructl debug inspect` asks each worker of a release what it is
running, and its line for each worker ends with whether it is
free-threaded:

```
muructl debug inspect versions@r2
```

```
...
worker 0 (pid 41748): python 3.14.5 at /Users/you/Library/Application Support/muru/envs/versions/r2/bin/python, versions in /Users/you/versions (group default, free-threaded)
...
```

For `versions@r1` the same line ends in `(group default, threaded)`. An
extension module that does not declare itself safe without the GIL
turns the GIL back on when it is imported, and both the page and
`debug inspect` would then say so.

## Move the traffic

```
muructl rollout bluegreen versions@r2
```

```
muru: release versions@r2 is ready and serving
muru: versions is at http://versions.localhost:9080/
```

```
curl http://127.0.0.1:9080/
```

```
Hello from versions@r2
Python 3.14.5 free-threading build (main, May 10 2026, 19:22:49) [Clang 22.1.3 ]
The GIL is disabled
```

All the traffic moved to `r2` at once. `muructl release list versions`
shows `r1` retained, with its worker still running on 3.13:

```
RELEASE                  STATE      SERVING  WORKERS          COMMIT             DISK SOURCE
versions@r2              ready      yes      1 (1x4)          -                 4.8MB /Users/you/versions
versions@r1              retained            1 (1x4)          -                 4.4MB /Users/you/versions
                         warm until 08:51 UTC; a rollback to it is instant
```

To move the traffic a share at a time instead, with the new release
judged against the old one at each step, run `muructl rollout canary
versions@r2`, as in [your first canary](first-canary.md).

## Roll back to 3.13

Suppose something on 3.14t is wrong. Roll back:

```
muructl rollback versions
```

```
muru: rolled back to versions@r1 (ready)
```

```
curl http://127.0.0.1:9080/
```

```
Hello from versions@r1
Python 3.13.16 (main, Oct 14 2026, 00:55:38) [Clang 23.1.3 ]
The GIL is enabled
```

Nothing was built or started: the worker of `r1` was still running on
3.13, so the rollback only moved the traffic. `r2` is the retained one
now, still on 3.14t, and `muructl rollback versions` again would take
you forward to it.

## Make 3.14t the project's Python

Once the new interpreter is the one to keep, put it in the project, so
every deploy from then on uses it without a flag:

```
uv python pin 3.14t
```

```
Updated `.python-version` from `3.13` -> `3.14+freethreaded`
```

```
muructl deploy versions .
```

```
muru: release versions@r3 is ready and serving
muru: versions is at http://versions.localhost:9080/
```

`muructl release show versions@r3` says where the request came from
now:

```
python       /Users/you/.local/bin/python3.14t (3.14.5, cp314t, free-threaded), requested 3.14+freethreaded from .python-version
```

`python = "3.14t"` in the `[tool.muru]` table does the same, and comes
ahead of `.python-version`. `r1` is retained, still on 3.13, so a
rollback would take you back to it.

## Clean up

Remove the application, with its releases and its data directory, then
stop the daemon and everything it runs:

```
muructl app remove versions --data --yes
muructl daemon stop --shutdown
```

The tutorials reach their application at `localhost:9080`, which the
daemon gives to an application only while it is the one serving, so the
next tutorial starts from an empty daemon.

## From here

- [Interpreters and environments](../howto/interpreters.md) covers how
  an interpreter is chosen, when the environment is built, and where the
  runtime library comes from.

- [Process models, threads and the GIL](../how-it-works/process-models.md)
  explains what a free-threaded interpreter changes for a worker and
  its threads.

- [Your first canary](first-canary.md) moves the traffic to a new
  release a share at a time, judged as it goes.

- [Rollouts](../howto/rollouts.md) covers holding a release, switching
  and canaries in full.
