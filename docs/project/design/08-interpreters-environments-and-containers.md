# 8. Interpreters, environments and containers

```{admonition} Design specification
:class: note

This page is part of the Muru design specification and describes intended
design, for contributors. The user documentation is authoritative for released
behaviour. See the [specification index](index.md) for status and how the
specification is maintained.
```

A release names the Python it runs on and where its dependencies live. Muru can provision both through uv, use what already exists, or run the release from a container image. In every case muructl puts the matching runtime library on the host's PYTHONPATH without touching the application's environment.

Provisioning follows a few rules, whichever command asks for it (ADR 0036):

- **Use what exists.** A path or an existing virtualenv is used as it is and probed; nothing is downloaded to replace something that works.

- **Install from locks, never resolve.** Muru installs what `uv.lock` says and never runs a resolver, so the environment a node builds is the one the developer tested. A project without a lock is told the command that makes one. Building needs a `pyproject.toml`, a `uv.lock` and uv; there is no second builder for other tools, and a machine without uv runs on an environment that exists and is told how to get uv (section 8.4).

- **Create what is missing, change what exists only when asked.** The one knob is `build.when`: `auto` (the default) builds an environment that is missing and leaves an existing one alone; `always` builds before every start and again when the lock changes; `never` builds nothing. The same key with the same values is read by `muructl run` and by the daemon. A missing interpreter is installed where a missing environment would be built, and nowhere else; resolution on its own never installs anything.

- **Development mirrors the developer, the daemon builds for deployment.** `muructl run` makes the environment `uv sync` would make for the developer, with the developer's own uv, Pythons and configuration; the daemon builds with `--no-dev` into its own directories, as another user.

- **Builds never run on the request path and never as root** (ADR 0026), with source builds off by default so a lock that needs an sdist fails with a message rather than compiling on the node.

- **Say what will happen before doing it, and what to do when it cannot.** Every download or build is a terminal line in development, an event and a release log entry under the daemon. Every failure names the thing missing and one command that provides it.

## 8.1 Interpreter resolution

A release names its interpreter as a **path** (a virtualenv, a uv-managed Python or a system Python) or as a **request**: a version (`3.13`, `3.14t`), a specifier (`>=3.12`) or an implementation and version (`cpython@3.13`), in uv's request syntax, so there is one grammar to learn and `uv python find` does the parsing. A version or specifier that names no build, alone or after `cpython` or `cpython@`, means the build with the GIL (issue 1113): it is given to `uv python find` with `+gil` (`3.15+gil`, `>=3.12+gil`), since uv alone chooses between the two builds by patch release, and is shown as written. `3.14t` and `3.14+freethreaded` name the free-threaded build, and a request with a wildcard, an executable name or another implementation is given as it is. `uv python install` is given the request as written: uv's downloads take no `+gil`, and a version alone downloads the build with the GIL. Every build chooses its Python with one function, `muru_provision::interpreter::choice` (issue 1218): the daemon's for a release of workers and for a managed HTTP server (section 9.9), `muructl run`'s, `muructl build` and the build on a change while running, so no two of them build the same project on different Pythons. It takes the first of the sources below, a path or a request, with `+gil` for a request that names no build. The daemon finds the request with `uv python find`, installing it where a missing interpreter is installed, and gives `uv sync` the path. `muructl run`'s and `muructl build`'s `uv sync` is given the request, with `+gil` when it names no build and `uv python find` finds a build with the GIL; otherwise `--python` and `python` as written, which uv may download, and `.python-version` and `requires-python` not at all, since uv reads them itself (`muru_provision::build::sync_python`). `requires-python` is a range, which chooses the Python when an environment is made and not when one is kept: an existing environment that meets it is used whatever it was built on, and is not built again because a newer Python is on the machine, while one that does not meet it is made again on the build it asks for.

Sources of a request, highest first:

1. `--python` on the command line, or `python` in a release's table of the deployment configuration (appendix C), which reaches the daemon as a deploy's `--python` does, when it is not a path.

2. `python` in `[tool.muru]`, where `3.14t` is how a free-threaded build is asked for.

3. `.python-version` in the project, uv's own pin.

4. `requires-python` in `[project]`, which is a constraint rather than a request: it is checked against whatever interpreter is chosen, and used to choose one only when nothing else does.

A request from a higher source that violates `requires-python` is an error before anything runs, as it is under uv. A path that violates it is an error too, naming both versions, which catches the virtualenv a developer forgot to rebuild after raising the requirement.

| Step | What happens |
| --- | --- |
| A path is given | used as it is, probed |
| An active virtualenv or the project's `.venv` exists, and `build.when` is not `always` | used as it is, probed |
| A request | `uv python find REQUEST`, which sees every Python on the machine, the user's uv-managed ones included; without uv the request cannot be resolved and fails saying to install uv or give `--python` the path of an interpreter |
| No request and no environment | `python3` on PATH, with a line saying no environment was found |

**Installing a missing interpreter.** A missing interpreter is installed where a missing environment would be built, and nowhere else. In development muructl never calls `uv python install`: the build's `uv sync --frozen` downloads a Python the project requires and the machine lacks into the developer's own uv install directory, as it would had the developer typed it, and the terminal line says so; a bare `muructl run` against an existing `.venv`, or a `muructl build` of a project without a lock, installs nothing. Under the daemon, `uv python install REQUEST` into STATE/python before the environment build when `tools.python_downloads = 'automatic'`; with `'never'`, or `offline = true`, a request the node cannot satisfy fails the release naming the request, what was found and the install command. Inside a container (section 8.5), never.

**Probing.** Before a host starts, muructl runs the chosen interpreter once with a short script that prints its version, `sys.implementation.cache_tag`, whether the GIL is disabled, platform and libc, `sys.prefix` and `sys.base_prefix`, and whether and which `muru` it can import. The result is cached by path and modification time. Unsupported interpreters fail the release before start-up. The probe tells the runtime library step (section 8.3) which wheel tag to use and, for a virtualenv, finds the base interpreter it was made from, which is what a rebuild must use. The resolved version, path and ABI are recorded in the release so it stays reproducible, and `muructl release show` prints them with the request they came from.

**Where managed Pythons live.** Under the daemon, in STATE/python (`UV_PYTHON_INSTALL_DIR`, or `tools.python_install_dir` for a shared read-only directory), so a release keeps running when the operator's own uv upgrades or removes an interpreter; the directory is owned by the daemon and readable by every application user. In development muructl does not set the variable: the laptop has one uv and one set of Pythons, and a second private set would double the downloads for no isolation gain.

Supported: CPython 3.11 and later, including free-threaded builds from 3.14t. PyPy is not supported initially.

## 8.2 Environment builds

Provisioning is one procedure whoever asks for it: resolve the interpreter, build the environment from the lock, put the runtime library in place, compile bytecode when asked, and say what was done. `muructl build [PATH]` is that procedure as a command, and `muructl run`, the daemon's `Building` state and the build stage of an image are its three callers, so the logic is written and tested once.

```
muructl build                                  # the project in the current directory, for development
muructl build --deployment                     # the environment the daemon or an image would run
muructl build --deployment --deps-only         # dependencies only, before the source is copied in
muructl build --deployment --target /app/.venv --runtime-dir /opt/muru
```

- **Development flavour** (the default): the interpreter by section 8.1, the environment `uv sync --frozen` makes (default groups, dev included, the project editable) in the project's `.venv`, and the runtime library for the interpreter's tag in CACHE/runtime (section 8.3). Because the command is an explicit request, it brings an existing environment up to date with the lock too. It serves nothing and leaves nothing running, which is what preparing a laptop, a devcontainer or a workshop image ahead of a session needs.

- **Deployment flavour** (`--deployment`): `--no-dev`, `--no-build` unless `build.source_builds` allows sdists, the extras and groups of `[tool.muru.build]`, bytecode compiled, the project installed non-editable when `--target` puts the environment outside the source. `--deps-only` is uv's `--no-install-project`, so a Dockerfile can build the dependency layer before `COPY . /app` and finish the build after it.

- **Where things go:** `--target DIR` names the environment (the project's `.venv` by default, `/app/.venv` in the generated Dockerfile), `--runtime-dir DIR` the runtime library directory (the cache by default, `/opt/muru` in an image), `--python` a path or request, `--extra` and `--group` additions for one build, and `--no-runtime` skips the library for an image that brings its own.

- **The build record (issue 1105).** A build writes `muru.build.toml` at the top of the environment it built, beside `pyvenv.cfg` (`/app/.venv/muru.build.toml` with the Dockerfile of section 8.6), after everything else, so only an environment built to the end has one, and `--deps-only` writes none. It holds facts about the build and never a setting, under a first line that says so: `kind`, the flavour, `deployment` or `development`; `muructl`, the version that built it, as PyPI spells it; `lock`, `sha256:` and the hex SHA-256 of the `uv.lock` it was built from; and `runtime_dir`, the absolute directory `--runtime-dir` filled, when it did. It is in the environment and not the source because an image builds the environment after `COPY . .`, so nothing is copied over it and a checkout never carries one; uv leaves files at the environment's top alone, and a rebuild writes it again. `muructl build` writes it in both flavours, `muructl run`'s own build writes a development one (in place of a deployment one a build left in the project's `.venv`), and the daemon's `Building` state a deployment one, owned by the release's user, which changes nothing there, since a command under the daemon goes through the daemon with the application named. Only `kind = "deployment"` changes what muructl does: a project's command run on its own with that environment takes `muructl serve`'s places and settings (section 13.8). `runtime_dir` is where `muructl serve` and such a command find the runtime library when no setting names one (sections 8.3, 9.12 and 13.9). Processes, listeners and the data volume stay in flags, `MURU_SERVE_*` variables and the project's settings, decided where the image runs and shown by `--print-config` with their layers, and not when it is built: a setting in the record would be a layer hidden in the environment.

- **Then `muructl check`** (section 6.8). `build` prepares and `check` validates what was prepared and has no side effects, so a CI job reads `muructl build --deployment --target /tmp/env && muructl check`.

**Development: `muructl run`.** `muructl run` is `build` under `build.when`, then serve. A project with a lock and no `.venv` is built once, on the first run, with `uv sync --frozen` into the project's `.venv`, exactly what the developer would type, printed as it runs, so a fresh clone followed by `muructl run` works. At start an environment that exists is used as it is, however stale, which keeps a developer's `uv pip install` experiment from being undone by every server start; the run compares it with the lock using `uv sync --frozen --dry-run` and prints one line naming `--build` when it is behind. While running, `auto` acts on the changes it watches the developer make: a change to `uv.lock`, or to `.python-version` or `requires-python` (a different interpreter means a new virtualenv, which `uv sync` makes), builds before the new release starts; a change to `pyproject.toml` alone starts a new release without a build, since the lock did not change and there is nothing to install, with a note naming `uv lock` when the lock is older than the manifest. In the common case `uv add` has already updated `.venv` and the `uv sync --frozen` that follows is a no-op taking tens of milliseconds. The old release serves while a build runs, and a failed build leaves it serving with uv's output in the terminal, as a failed import does. `muructl run --build MODE` sets the key for one run and a bare `--build` means `always`, so "build it first" is `muructl run --build`; `build.when` in `[tool.muru.build]` sets it for a project and in `muru.local.toml` for one machine. `always` also builds on every start; `never` builds neither at start nor on a change, and a missing environment is then the error it is today. Under `--allow-public` the first-run build is off, like the other development behaviours, and the message names `muructl build`. There is no `--sync` (uv's word for the same thing; inside Muru the one verb for provisioning is `build`) and no `--no-build` (uv's spelling for "no sdist builds", which the deployment flavour passes through); `--build never` says it. The `.venv` built this way is the project's environment, which uv owns, not a Muru file, so the rule that development mode writes nothing of Muru's into the project directory (section 13.8) stands. Building anywhere else was rejected: the developer's editor, `uv run` and `uv add` would then see a different environment from the one serving.

**The daemon: `deploy` and `apply`.** A release carries a `build` table, settable in the source's `[tool.muru]`, in a declared release's table and by deploy flags:

```toml
[tool.muru.build]
when = 'auto'            # auto, always, never
extras = ['postgres']    # uv sync --extra
groups = []              # dependency groups beyond the defaults; dev is never included
source_builds = false    # true allows sdists to be built (uv sync without --no-build)
compile_bytecode = true  # uv sync --compile-bytecode, feeds bytecode = 'source'
```

- `auto`: a source with its own `.venv` is used as it is; a source without one and with a lock is built; a source with neither falls back to the source's Python request, then `python3` (never an earlier release's interpreter, issue 861), and the probe decides whether that interpreter can import the application. `always` builds even when the source has a `.venv`, for a node where the source directory is a developer's checkout. `never` is for prebuilt directories and nodes without network; with `offline = true` a build still runs and installs only what the daemon's uv cache already holds. `when` is the one key development reads too; the rest of the table describes the deployment flavour.

- The build is the `Building` state of section 9.1, `muructl build --deployment --target STATE/envs/APP/RELEASE` run by the controller as the release's user (never root), with the output streamed to the release log tagged `[build]`. `release.building` opens it; `release.built` carries the duration, package count and lock hash; `release.build_failed` carries the last lines and fails the release before start-up. A release has one interpreter and so one environment; a free-threaded build of the same source is another release or application with its own, since 3.14 and 3.14t cannot share one.

- Environments live in the state directory, not the run directory, since a retained release still needs its environment after a daemon restart, and are removed with the release (section 9.1). uv hard-links from a per-user cache under STATE, so a second release with the same lock costs seconds and little disk; sharing one environment between releases with the same lock hash was rejected because it couples the lifetimes of two immutable releases (ADR 0003). The project is installed editable, because the source directory is the release.

- Under watch or touch reload a change to `pyproject.toml` or `uv.lock` creates the next release with a build; other changes build again from the unchanged lock, the cheap case. Reusing the directory would make a release mutable.

- `muructl exec APP[@RELEASE] -- COMMAND` runs with the release's environment on PATH and the runtime library on PYTHONPATH, so `python manage.py migrate` sees what the server sees (section 9.12). With no application named it does the same for the project in the current directory, in development and in a container.

**Without uv.** There is no second builder. `pyproject.toml`, `uv.lock` and uv are what building and the reload behaviour above need, and a machine without uv is told so once, with installing it (the `muructl[uv]` extra, uv's own installer or the distribution's package) as the fix; Muru does not install it (ADR 0057). Everything else works there: a path given with `--python`, an active virtualenv or the project's `.venv` is used as it is and probed, `python3` on PATH is the last resort, a system Python with distribution packages works through `--python /usr/bin/python3`, and the runtime library still arrives on PYTHONPATH, fetched and unpacked by muructl without pip or uv (section 8.3). A node where fetching uv is forbidden deploys a prebuilt directory, or builds in CI with `muructl build --deployment` and ships the result. Building needs uv: there is no builder on `python -m venv` and pip, which was considered and rejected (ADR 0036, issue 236). Running an existing environment or a prebuilt directory without uv is as described above.

**Bytecode caches.** Compiled bytecode files are named by interpreter cache tag (PEP 3147, for example views.cpython-314.pyc in `__pycache__`), so releases on different Python versions never overwrite each other's files, and Python writes them atomically, so concurrent compilation by several processes is safe. A free-threaded build has the same cache tag as the regular build of its version (`cpython-314` for 3.14 and 3.14t, `cpython-315` for 3.15 and 3.15t) and the same magic number, so the two write `.pyc` files of the same names, and sharing them is safe: given the same source, a regular and a free-threaded build of the same release compile equal code objects, and each loads the other's `.pyc` as it is, without writing it again (measured on macOS with 3.14.4, 3.14.5 and 3.15.0rc2, each build against the other, issue 1068). A source directory used by a regular and a free-threaded release therefore needs nothing to keep their bytecode apart: under `muructl run`, and with bytecode = 'source', they share its `__pycache__`, bytecode precompiled with either build serves both, and the daemon's redirected cache below is per release anyway. Two problems remain, both handled by the daemon:

- When a release directory is not writable by the application user (read-only images, per-application users), Python silently skips writing bytecode and recompiles in memory on every host start and lazy import, which slows cold starts of large applications.

- Writing `__pycache__` into a release directory that should be immutable, or into a source tree edited in place, mixes generated files into the release.

| Mechanism | When | Behaviour |
| --- | --- | --- |
| Redirected cache (default for daemon-managed releases) | always, unless bytecode = 'source' | The daemon sets PYTHONPYCACHEPREFIX to a writable per-release directory (STATE/pycache/APP/RELEASE, section 13.8). Bytecode never lands in the source tree, releases never share caches even when their source is edited in place, and the directory is removed with the release |
| Precompilation (recommended for builds and images) | build step, or image build | `build.compile_bytecode` (uv sync --compile-bytecode) for installed packages, and python -m compileall over the application source with the release's interpreter. For immutable releases and images, unchecked hash-based bytecode (PEP 552, --invalidation-mode unchecked-hash) avoids checking source timestamps at import. Because Python ignores `__pycache__` directories in the source tree while PYTHONPYCACHEPREFIX is set, the daemon detects precompiled bytecode for the release's cache tag when a release is created and then uses bytecode = 'source' for that release instead of redirecting |
| Default Python behaviour | muructl run and watch reload | `__pycache__` beside the source, as in normal development. The watcher already ignores it |

The setting is bytecode = 'redirect' (default), 'source' or 'off' per release. muructl check reports when a release would run without any usable bytecode cache.

The setting holds whatever environment the daemon was started with. Python honours PYTHONDONTWRITEBYTECODE over PYTHONPYCACHEPREFIX, so under 'redirect' and 'source' the daemon removes an inherited PYTHONDONTWRITEBYTECODE from the environment of the release's host and of the commands it runs for the release, while a release whose own environment sets it keeps it. Under 'off' the daemon sets it. muructl run leaves the variable to the user's shell.

## 8.3 Runtime library installation

The runtime library is Muru's, not the application's (ADR 0037). muructl puts the `muru` package that matches its own version on the host's PYTHONPATH for the interpreter in use, in every mode, so an application need not list it as a dependency and `import muru` works with nothing in `pyproject.toml`.

- **One directory per interpreter tag**, holding the unpacked wheel for that tag and muructl's own version: STATE/runtime/TAG under the daemon, CACHE/runtime/TAG (the user cache of section 13.8) for `muructl run` and `muructl build`, and a directory the image's build stage fills for containers (`/opt/muru` in the generated Dockerfile). When it is used, the host starts with the directory first on PYTHONPATH, so it precedes site-packages.

- **Which copy is used.** Use what exists, and go to the network last. The probe (section 8.1) reports whether and which `muru` the interpreter imports, so the choice costs nothing extra:

  1. The application's environment holds a `muru` of muructl's own version: it is used as it is, nothing is injected and nothing is fetched, and the start-up line says so. The application then sees exactly the environment any other server would give it.

  2. A runtime directory for muructl's version and the interpreter's tag already exists: it is used.

  3. Neither: muructl fetches the wheel, announcing it first, from PyPI with the published hash verified, or from `tools.wheel_dir`, or `MURU_WHEEL_DIR` where the daemon's table names none, as in development. The connection has a short timeout so a machine with no route fails in seconds, not minutes. The line that follows says where the wheel came from: `unpacked the runtime library FILE from DIR, once` for a wheel directory, `fetched the runtime library FILE from PyPI, once` for a download, and the release's state change event says the same.

  4. The fetch fails, or is not allowed, and the environment holds a `muru` of another version: it is used with a warning naming both versions, provided it speaks a protocol version muructl supports (section 5.8). Only when nothing usable exists does the release fail, naming both ways out: a wheel in `tools.wheel_dir`, or `pip install muru==VERSION` into the environment.

  An environment's `muru` of another version is otherwise shadowed by the injected copy, with the same warning, and the environment is never changed. A developer who wants completion and type checking for `muru.context()` adds `muru` as a dev dependency and nothing else changes.

- **Offline machines need no flag** to get the right result, since a matching copy in the environment is found before any fetch is tried. Where an attempted connection is itself a problem (a policy that logs it, a firewall that drops packets rather than refusing them), `tools.offline = true` under the daemon, and `MURU_OFFLINE=1` or uv's own `UV_OFFLINE=1` in development, mean the network is never tried: the fetch step is skipped and step 4 applies at once, reading `tools.wheel_dir` if set.

- **How the wheel gets there.** The runtime library has no Python dependencies, so no resolver or pip is involved: muructl downloads the wheel and unpacks it, the same with or without uv. In development the fetch happens at most once per tag per Muru version.

- **Containers.** `muructl build --runtime-dir DIR` puts the library in the image during the build stage, and `muructl runtime install --python PYTHON --target DIR` is the same step on its own for an image built some other way. `muructl serve` adds the directory to PYTHONPATH, finding it from its `runtime_dir` setting, else from the `runtime_dir` of the environment's build record (section 8.2), else from `/opt/muru`, with the environment's own copy first when it matches; container releases under the daemon use the image's runtime or the daemon's (`runtime_source`, section 8.5).

- The runtime version must speak a protocol version the daemon supports (section 5.8).

## 8.4 uv

- uv is a separate program run by muructl, not linked in (ADR 0007). It is needed only for interpreter provisioning and builds, never on the request path.

- muructl[uv] is an optional extra that installs uv beside muructl. uv tool install muructl uses the uv already present. uv tool install never exposes executables of dependencies, so the extra cannot shadow a user's uv.

- Lookup order: tools.uv in daemon configuration, MURU_UV, a uv beside muructl, uv on PATH (ADR 0057). A relative MURU_UV with a directory in it is made absolute when it is read, from the directory the command runs in, since uv is run from there for some calls and from the project for the build; a value with no directory in it stays a name looked up on PATH (issue 1163). `uv --version` is read once at daemon start and once per `muructl run`, and features that need a newer uv are reported, not assumed.

- **Development uses the developer's uv as it is.** `muructl run` and `muructl build` set no cache, install directory or configuration variables, so the laptop has one set of Pythons and one cache, and the developer's mirrors and indexes apply.

- **The daemon isolates directories, not the project's configuration.** It runs builds with `UV_CACHE_DIR=STATE/uv-cache/USER` (hard links need the same file system and files the release's user can read), `UV_PYTHON_INSTALL_DIR=STATE/python`, `UV_PROJECT_ENVIRONMENT=STATE/envs/APP/RELEASE` and `UV_LINK_MODE=hardlink`. It passes `UV_CONFIG_FILE` when `tools.uv_config` names a `uv.toml` (mirrors, TLS settings) and otherwise leaves uv's configuration discovery alone, so the project's own `[tool.uv]` table (indexes, sources) applies; `UV_NO_CONFIG` discards that table, so a project on a private index could not be built under it, and it is used only for interpreter operations (`python find`, `python install`), where no project settings matter. Whether a config file layers under the project's table or replaces it is to be verified before `uv_config` is documented; if it replaces, the daemon's choices go through `UV_INDEX` and `UV_NATIVE_TLS` instead.

- **The daemon keeps its uv caches within bounds (ADR 0131, issue 1257).** Nothing removed anything from `STATE/uv-cache/USER` but `uv cache clean` run by hand, and a cache keeps every version of every package a build downloaded: `uv cache prune` leaves an old version, which uv's own index still points at. With hard links a file an environment uses is one inode in the environment and the cache, so the space at risk is the files in the cache with a single link. The `[daemon.uv_cache]` table of the daemon's own file, read again by a reload, bounds each cache:

  - *`mode`.* `keep` (the default) leaves the cache to the limits below. `prune` cleans, after releases are removed (the upkeep task of section 13.8, after its prune of the cache), each package that the lock of a removed release named at a version no kept release's lock on that cache names, with `uv cache clean PKG...`, and then runs `uv cache prune`. `per-build` gives each build a cache of its own, `STATE/envs/APP/.uv-cache-RELEASE`, beside the environment so that it is on the environment's file system, removed when the build ends, failed or not; a daemon that starts removes any left by one that stopped while building; `max_size` and `max_age` are refused with it, and a shared cache from before is left to a clean by hand.

  - *What the locks named.* The daemon records, as each build on a shared cache begins, the packages and versions its `uv.lock` names (`uv_cache_builds` in the state store, by cache, application and release). The builds whose release is gone are what a clean by lock works from, and those whose release is left what it keeps (`uv_cache::stale`); once cleaned, the builds of gone releases are forgotten. So a clean needs no lock of a removed release, whose source may be gone, a clean that failed is tried again at the next removal, and a clean by hand finds what earlier removals left under `keep`. A release built before the record was kept is neither cleaned for nor kept for, which the limits bound.

  - *`max_size`* is the bytes of the files only the cache holds, found by walking it and reading each file's link count (`uv_cache::sizes`, the measure `muructl release list` uses), with no knowledge of uv's layout. It is checked when it can change, after each build on the cache and after releases are removed, and a cache over it is cleaned whole with `uv cache clean`.

  - *`max_age`* is the longest a cache goes without a whole clean. The time of the last one is kept in the state store (`node_state`, key `uv_cache_cleaned:USER`), so a restart does not reset it, and a cache with none recorded counts from the first check that finds the setting. It is checked at the daemon's start and once an hour.

  - *Never during a build.* Each cache has a lock (`uv_cache::Locks`): a build holds it shared from before it creates the cache's directory until uv exits, and a clean holds it alone, so a clean waits for the builds on the cache and a build for a clean under way. uv is never given `--force`. uv runs as the cache's owner when the daemon is root, so what it writes stays the release user's.

  - *Events.* A clean that gave bytes back is a `cache.pruned` notice with the subject `uv-cache/USER`, saying how it cleaned (the packages named, or whole), the bytes and why (releases removed, `max_size`, `max_age` or by hand). The bytes are those of the files whose last link went, the cache's own bytes before less those after, since uv's figure counts files an environment still holds. A clean that fails is a `cache.prune_failed` warning and nothing more.

  - *By hand.* `muructl cache prune daemon --uv` cleans each cache by lock and `--uv=all` whole, through the PruneCache handler (`uv`), under the same lock; with no daemon running it is refused. `muructl cache list` shows each uv cache's bytes only in the cache beside those shared with environments (`CacheEntry.only`), and `muructl deployment show --effective` lists the table's three settings.

  - *What a clean by lock leaves (uv 0.13.5).* `uv cache clean NAME` removes every cached version of the package, a wheel built from a source distribution and one built from a git dependency among them. It leaves the clone and checkout of a git dependency's repository (`git-v1`) and the packages downloaded only as build requirements of another, such as a build backend, which no lock names; `uv cache prune` leaves them too. `max_size` and `max_age` bound them.

  - *Not under `muructl run`, `muructl serve` or `muructl build`,* which use the user's own uv cache and create none of Muru's.

- **Network:** `UV_OFFLINE=1` when `offline = true`, so a build installs only from the daemon's uv cache: `uv sync --frozen` fetches the files the lock names and reads no `--find-links`, so `tools.wheel_dir` serves the runtime library alone; `UV_PYTHON_DOWNLOADS=never` when `tools.python_downloads = 'never'`, under `muructl serve` and in container probes. `UV_NO_PROGRESS=1` and `--color never` everywhere, since the output goes to a log or a prefixed terminal.

- **Output** is streamed line by line, to the release log under the daemon and to the terminal under `muructl run`, with the last lines in `release.build_failed`.

## 8.5 Container releases

A release can run its host and workers inside a container while the daemon and edge stay outside. They communicate through Unix sockets and descriptor passing in a per-release run directory bind-mounted at /run/muru. Both work across the boundary because the kernel is shared.

```mermaid
flowchart LR
  subgraph N [Linux node]
    D[Daemon] --- E[Edge]
    subgraph V [Run directory per release]
      CS[control socket]
      WS[worker sockets and side channels]
    end
    subgraph C [Container from image digest]
      H[Host, PID 1] -. fork .-> W[Workers]
    end
    D -->|Docker or Podman API| C
    D --- CS --- H
    E --- WS --- W
  end
```

```toml
[app.shop.release.r42]
image = 'registry.example.com/shop@sha256:4c1f...'
runtime = 'docker'               # or podman
python = '/app/.venv/bin/python'
entrypoint = 'shop.wsgi:application'
runtime_source = 'image'         # image, or daemon to mount the daemon's runtime library
static_from_image = '/app/static'
container = { network = 'appnet', memory = '4GiB', cpus = 4, read_only = true, tmpfs = ['/tmp'] }
```

- The daemon creates the container with python -m muru.host as the command and restart policy off. It supervises the release itself and drains through the control socket.
- A probe container reads the image's interpreter details before first start.
- The container runs as a fixed non-root uid. The run directory is owned by that uid and shares a group with the edge. Peer credential checks use host-kernel uids.
- Cgroup limits come from the container settings and feed the node budget.
- Descriptor-based file hints and uploads work unchanged. Static directories are copied out of the image into the run directory (static_from_image) or shared through a volume.
- Production is Linux only. On macOS, Docker runs containers in a virtual machine, so for development the daemon runs in the same virtual machine or container, or releases run without containers.
- Kubernetes is a different model: Muru runs as `muructl serve` in the pod's one container (section 13.9), Kubernetes owning rollouts and load balancing and Muru the process model, preload, timeouts and in-pod scaling.

## 8.6 Images

| Level | Who builds | Muru provides |
| --- | --- | --- |
| Bring your own | The user, any tooling and any base | muructl installed in the build stage with uv tool install from the PyPI wheels; the runtime library for the image's interpreter, fetched by the build stage; the image contract and muructl image check |
| Built by Muru (later) | muructl image build | A generated multi-stage Dockerfile from pyproject.toml and uv.lock, printable with muructl image dockerfile |

Muru is built into the image when the image is built. There are no official base images, no muructl image and no bundle of runtime libraries to inject into an image at deployment time (ADR 0046). The build stage installs muructl with UV_TOOL_BIN_DIR=/usr/local/bin uv tool install muructl, which picks the manylinux or musllinux wheel for the base and fetches a Python for the tool when the base has none, and the final stage copies the binary alone. The build stage then fetches the runtime library for the image's own interpreter with muructl build --runtime-dir, or muructl runtime install --python PYTHON --target DIR for an environment uv sync or another tool built (section 8.3). muructl build runs uv sync in the project directory, so the project's [tool.uv] settings and UV_ environment variables apply to it.

The image contract: an importable application and interpreter (found from the release setting, the dev.muru.python label, VIRTUAL_ENV, /app/.venv/bin/python or python3 on PATH, in that order), a non-root user, optionally the runtime library (from the dev.muru.runtime label, /opt/muru or the environment, section 8.3), and no required CMD or ENTRYPOINT. Nothing is built or installed when Muru runs inside a container: the build stage does it, with uv, and the runtime stage needs neither uv nor network. muructl serve forces build.when = 'never', sets UV_PYTHON_DOWNLOADS=never and UV_OFFLINE=1 for anything it might run, and fails fast when the interpreter, a package or the runtime library is missing, naming the Dockerfile line that provides it. Optional labels dev.muru.entrypoint, dev.muru.interface and dev.muru.static, and a [tool.muru] table in the image, let releases omit settings. A runtime baked into an image older than the supported protocol window fails at the probe unless runtime_source = 'daemon'.

```dockerfile
FROM python:3.13-slim AS build
COPY --from=ghcr.io/astral-sh/uv:latest /uv /usr/local/bin/uv
RUN UV_TOOL_BIN_DIR=/usr/local/bin uv tool install muructl
WORKDIR /app
COPY pyproject.toml uv.lock ./
RUN muructl build --deployment --deps-only --no-runtime --target /app/.venv
COPY . .
RUN muructl build --deployment --target /app/.venv --runtime-dir /opt/muru
RUN python -m compileall -q --invalidation-mode unchecked-hash /app

FROM python:3.13-slim
COPY --from=build /app /app
COPY --from=build /opt/muru /opt/muru
COPY --from=build /usr/local/bin/muructl /usr/local/bin/muructl
RUN useradd --uid 10001 app && install -d -o 10001 -g 0 -m 0770 /run/muru
USER app
```

## 8.7 A release's environment

Under the daemon a release's host and workers, its commands (section 9.12) and its managed server instances (section 9.9) start from a clean environment, so what a release sees does not depend on who started the daemon or from where. It is made of, in order, later entries overriding earlier ones:

1. A small base taken from the daemon's own environment when set there: `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `LC_*`, `TZ` and `TMPDIR`. A release run as another user (section 10.9) has that user's own `HOME`, `USER` and `LOGNAME` from the password database in their place, whatever the daemon's say and whatever `pass_env` names; a user with no entry has none of them. What the release declares still overrides them, as it does the rest of the base.
2. The variables `[daemon] pass_env` names, each a variable name or a `PREFIX*` pattern and never a value. A reload changes the list for releases started from then on. A name Muru sets itself cannot be passed.
3. What the release declares: `[tool.muru.env]`, `--env` and secrets. A value is text, a secret reference, or a place: `{ place = "NAME" }` or `{ place = "NAME:SUBDIR" }` gives the variable the absolute path of a place the release has, one the project declares or one Muru provides (`data`, `media`, `uploads`, `static`, `source`), resolved when the process starts, for a library that reads a variable of its own such as `HF_HOME` (issue 1030, ADR 0096). It is allowed wherever an `env` table is: `[tool.muru.env]`, `[app.NAME.env]`, a release's, a service's and a declared command's (issue 1034), with their precedence. A value that names no place of the release fails the start, naming the variable; a node's own `[service.NAME]`, which belongs to no application, may name the daemon's machine-wide places alone. A fourth form, `{ template = "..." }`, builds the value from places and other variables (section 8.7.1), and a declared command's table alone has a fifth, `{ input = "NAME" }`, the value of one of its inputs (section 9.12, issue 1039). A value written as a string is text in every `env` table: nothing in it is replaced, braces and dollar signs included. The value forms are one untagged table each (`muru_config::EnvValue`), so another is added beside them. Every `env` table holds that one type and is read by one piece of code, whatever it belongs to and however it is run (issue 1034): `commands::given` says what an entry gives, text or a place's path, or that it is a secret for a store or a template for the resolver; the daemon's `resolve_env` adds the stores, and `commands::values_without_stores` refuses a secret where there is none (`muructl run`, `muructl serve`, a command run on its own); `muru_config::templates` resolves the templates. A release's tables are laid together when the release is created (`commands::resolved_environment`), and a service's and a declared command's are each one more table over the environment that results (`templates::resolve_over`).
4. What Muru sets, which nothing overrides: the `MURU_` variables, among them `MURU_DATA_DIR`, `MURU_MEDIA_DIR`, `MURU_UPLOADS_DIR` and `MURU_STATIC_DIR` naming the places of section 13.8 (issues 849 and 850; `commands::Interpreter::places`) and one `MURU_PLACE_NAME` for each named place of the release (issue 1030), the interpreter's directory first on `PATH`, `VIRTUAL_ENV` for a virtual environment, `PYTHONPATH` with the runtime library first, and the bytecode settings of section 8.2. A managed server's instances get the first two when the server runs on an environment (section 9.9, issue 1215), and never the runtime library or bytecode settings. A variable the release's bytecode setting says must not be inherited is left out of the base and of `pass_env`.

One function builds this for the host, for commands and for managed servers (`commands::environment`, from `commands::passed_from_daemon`). It builds item 4 in every mode, for a host and its workers, its commands and its services alike, so an application sees the same variables under the daemon, `muructl run`, `muructl serve` and `muructl detour run` (issue 1055): a run's host is given its environment by it for each release it starts (`host_env` in muructl), `MURU_RELEASE` being `rN` as the run's log names the release, or under a detour the `dev-` ID the daemon gave the detour when it opened, before the host starts, which a detour's host also gives `muru.context().release` (`HostSpec::release`) and `muructl status` names from its checkout, through every reload, while the run's own log counts its releases `r1`, `r2` (issue 1107), and its templates see what it sets, as a release's do (section 8.7.1). Only `MURU_DEVELOPMENT` and where the places are differ by mode; a run puts the runtime library first on `PYTHONPATH` from its host's own setting (`HostSpec::pythonpath`) rather than here. `muructl deploy --dry-run` lists what the release declares and what the daemon would pass on, by name with its source and never its value, through the same code, and an account variable taken from the release's user as set by Muru. A build, which also runs as the release's user (section 8.2), has that user's `HOME`, `USER` and `LOGNAME` too. `muructl debug inspect` shows the values of every variable named here (section 11.7). `muructl run` and `muructl serve` keep the environment of the process that started them unless they are told to start the application from a clean one (section 8.7.4), since a development run belongs to the person running it and a container is configured through its environment. The place variables are the exception either way: the four are set from the run's or serve's own places, and one it has no place for is removed from what the host and a command inherit, so a value in the shell that started muructl never redirects the application; every inherited `MURU_PLACE_*` is removed likewise before the project's are set.

### 8.7.1 Templates

An `env` value may be `{ template = "TEXT" }` (issue 1031, ADR 0097), allowed wherever the `place` form is. A value written as a string is never a template: values with a `$` in them are common, and a string means what it says. In the text:

- `${place:NAME}` is the absolute path of a place, one the project declares or one Muru provides, resolved as the `place` form resolves it. The reference takes a name and nothing else (issue 1039, ADR 0098): a directory in the place is text written after it, `${place:data}/exports`, and a reference with anything after the name names no place and is refused. The `NAME:SUBDIR` form stays where a setting is a place reference by itself: `sendfile_roots`, a static entry's `dir`, a place's default and binding, and `{ place = "NAME:SUBDIR" }`.
- `${env:NAME}` is the variable NAME of the environment the process starts with: an entry of the `env` tables, a variable Muru sets (item 4 above), or one the process inherits (items 1 and 2 under the daemon; the environment muructl was started with under `muructl run` and `muructl serve`, or with `clean_env` the base and what their own `pass_env` names, section 8.7.4).
- `${var:NAME}` is the value of a var, a value the project declares by name or a way of running sets (section 8.7.3, issue 1042, ADR 0099). It is the same in every process of the release.
- `${app:NAME}` is the application the template is filled for: `${app:name}`, `${app:release}`, `${app:revision}` and `${app:deployment}` (section 8.7.5, issue 1246, ADR 0127).
- `$$` is a `$`. Any other `$` is refused, with its position.

The rules:

- **Order** is by reference, not as written. A template may refer to a variable that is itself a template, whose value is resolved first; a cycle is refused, naming the variables in it in order.
- **A reference to its own variable** is the value the variable would have without the entry: the entry of the `env` table below it in the precedence, else what the process inherits. The tables in order are `[tool.muru.env]`, `[app.NAME.env]`, then the release's own (its table's `env` or `--env`); a service's `env`, and a declared command's, is over its release's whole environment, so there a reference to the template's own variable is the release's value of it. `PATH = { template = "${place:tools}/bin:${env:PATH}" }` puts a directory before the `PATH` there was. What Muru adds to a variable, the interpreter's directory first on `PATH` and the runtime library first on `PYTHONPATH`, is added to the template's result as to any other value; a reference from another template to a variable that a template sets is that template's result, before the addition. An entry laid over one equal to it replaces it, so a release written by `muructl deployment export` and applied again has each addition once.
- **An unset reference** is refused when the environment is built, naming the variable, the template and the reference, since substituting nothing would leave a stray separator, and an empty entry in `PATH` or `PYTHONPATH` means the current directory. A variable set to the empty string is set.
- **No secrets.** There is no `${secret:...}`, and `${env:NAME}` where an `env` table gives NAME a secret is refused, whether it is delivered as the variable or as a file. `NAME_FILE`, which holds a path, may be referred to.
- **A secret under the table** counts as the table's own does: a service's and a declared command's `env` are laid over their release's environment, and `${env:NAME}` there is refused where the release makes NAME a secret (issue 1050). The table's own entry for NAME, when it has one, is what decides.
- **A service's template** takes `${service:index}` and `${service:run_dir}` too, the instance's index and its own directory (section 8.7.2, issue 1039), so its templates are resolved for each instance, in the pass that resolves its places and variables. The variables set for each instance (`MURU_SERVICE_INDEX` and the others) are not in the environment a template refers to: the prefix is how those values are named.
- **A command's template** (issues 1034 and 1039) takes `${input:NAME}` too, the value the run has for an input the command declares. An input's value is put in as it is and is never read as a reference, and so is what any other reference brings in, braces and dollar signs included. A secret input is not part of a template: it is the whole value of a variable, as `{ input = "NAME" }`, and a template that names one, or that refers to a variable whose value is one, is refused when the project is read. `MURU_COMMAND` and `MURU_COMMAND_INPUTS` are not in the environment a template refers to.
- **A prefix where it does not belong**, `${input:...}` in a release's table or `${service:...}` in a command's, is refused, saying where it belongs, and so is `{ input = "NAME" }` in a table that is no command's.

The form of each template, the places it names, a reference to a secret and a cycle are checked when a release is created, when a file is applied and when `muructl run` and `muructl serve` read the project (`muru_config::templates`). Values are resolved wherever an environment is built: each start of a host, of a managed server's instances, of a command and of a service under the daemon (`commands::resolved_environment`), and each start of `muructl run` and `muructl serve`. A declared command's own `env` is resolved at each run of it, wherever it runs: under the daemon, through a development run or `muructl serve`, and for `muructl command run` on its own (`commands::declared`). A release keeps the template as written and the entries below it that it refers to. `muructl deploy --dry-run` shows each template as written with the value it has then, or why it has none; a template's value holds no secret, so it is shown where other values are not.

### 8.7.2 Typed references and command lines

Every value Muru puts into a text of configuration is written as a typed reference, `${KIND:NAME}`, and read and resolved by the code that reads an `env` template (issue 1039, ADR 0098; `muru_config::templates`). Beside `place` and `env`, each kind of configuration has a prefix for what only it knows:

| Prefix | Is | Taken by |
|---|---|---|
| `${input:NAME}` | the value a run has for an input of a declared command | the command's `run` and the templates of its `env` (section 9.12) |
| `${service:index}`, `${service:run_dir}` | an instance's index, and its own directory under the runtime directory | a service's `command`, the templates of its `env`, and its `readiness` and `liveness` (section 9.17) |
| `${server:bind}`, `${server:socket}`, `${server:port}`, `${server:index}` | an instance's address in the server's own form, its socket's path, its port, and its index | a managed HTTP server release's `command` (section 9.9) |
| `${store:key}` | the key asked for | an exec secret store's `command` (section 10.8) |

Braces mean nothing by themselves: `{name}`, `{{` and `}}` are text wherever they are written. The forms that filled a `{name}` are not read, and nothing looks for one left behind, so a command written that way passes its braces to its program.

**A command line is a template.** A list of strings has no table form to say so, so every argument of a declared command's `run`, of a service's `command` and of a managed server's `command` is a template, the program included, and so is each address and each argument that a service's `readiness` and `liveness` probe with. The rules are those of section 8.7.1:

- Each takes its own prefix, and `${place:NAME}`, `${env:NAME}` and `${var:NAME}` (section 8.7.3). `$$` is a `$`, and any other `$` is refused with its position when the configuration is read, so a shell's variable in an argument of `sh -c` is written `$$NAME`.
- `${env:NAME}` is the variable NAME of the environment the process starts with, its own `env` table included, the templates of that table resolved. One that is not set is refused when the process is prepared, and so is a place with no path.
- What Muru sets for the one process is not among those variables: `PORT`, `MURU_HTTP_BIND` and `MURU_SERVER_INDEX` of a managed server's instance, `MURU_SERVICE`, `MURU_SERVICE_INDEX` and `MURU_SERVICE_RUN_DIR` of a service's, and `MURU_COMMAND` and `MURU_COMMAND_INPUTS` of a command. The prefixes name those values.
- **No secret reaches a command line**, which other users of the machine can read. A secret input in an argument is refused when the project is read, and `${env:NAME}` in an argument is refused where NAME is a secret, whether the process's own table or one under it makes it one and however it is delivered. The message never holds the value. A process that needs a secret takes it from its environment.
- The program follows the same rules. `python` or `python3` as the first word of a command's `run` and of a project's service's `command` still stands for the release's interpreter.
- A one-off command, `muructl exec APP -- COMMAND`, is the words given and no template.

**An exec secret store's `command`** takes `${store:key}` and `$$` and nothing else: the daemon runs it with no release, so there is no place, no var and no environment of one to refer to.

**Where a line is shown.** Listings, records and exports hold a command line as written, references in place. The process is started with the resolved line, which is what the system's own tools show. `muructl deploy --dry-run` lists every command line the release would run (issue 1053, `command_plan`, the `DeployPlan`'s `commands`): a managed server's `command`, each service's `command` and each declared command's `run` (one with `call` has no line), each as written with the layer it came from (recorded at resolution under `command`, `services` and `commands`: the release table, deploy flags or the source's table), and under it what a dry run can resolve, through the code a start uses (`templates::arguments` and `templates::resolve_over`, a service's and a command's own `env` over the release's) against what the release's processes would start with now, its secrets left out: places, vars and `${env:NAME}`. A reference only a start or a run gives a value, `${server:bind}`, `${server:socket}`, `${server:port}`, `${server:index}`, `${service:run_dir}` and `${input:NAME}`, is left as written, with a note saying when it gets its value; no example address is made up. A service is resolved for each instance, `${service:index}` being its index, and its instances' lines are given apart only where they differ. A line that would be refused when it is prepared (an unset `${env:NAME}`, a secret, a place with no path) is reported: a managed server's as a refusal of the deploy, which exits 1, since its instances would not start, and a service's or a declared command's as `would fail at start` under it, the deploy going ahead, since a service that cannot start does not fail the release. `muructl command run` has no dry run.

**When.** The form of every argument, the prefix it may take and the names an input reference uses are checked where a template's form is: when a release is created, when a file is applied, when the daemon reads its own file and when `muructl run`, `muructl serve` and `muructl command run` read the project. Values are resolved each time a process is prepared: a command at each run (`commands::declared`), a service's instance and what probes it at each start and each probe (`services::Setting`), a managed server's instance at each start (`servers::arguments_for`), and a store's command each time a secret is resolved. A service's templates are all resolved once for its first instance before anything of it starts (`Setting::check`), and a managed server's for every instance before the first is started, so what cannot be resolved refuses the start with its reason.

**One reader, one resolver.** `Template::read` reads every template, with a `Scope` that says which references it takes there; `Resolver` resolves the variables of a table and `templates::arguments` a command line, both from one set of `References` (what gives a place its path and a var its value, `Names`, a value of the configuration's own, and which variables under the table are secrets). A release's `Places` are its `Names` (`Places::of`), and `Known` keeps the places, the vars and the secrets of a service or a managed server for its later instances. A project's own values are one more `Part`, `Var`, beside `Place` and `Env` (section 8.7.3).

### 8.7.3 Named values

A project declares values by name and refers to them from its templates (issue 1042, ADR 0099), so that a queue's name, a log level or a directory built from a place is written once. Such a value is a var.

```toml
[tool.muru.vars]
queue = "shop-default"
log_level = "info"
workers_dir = "${place:data}/workers"
broker = {}

[tool.muru.services.worker]
command = ["celery", "-A", "shop", "worker", "-Q", "${var:queue}", "--loglevel", "${var:log_level}"]

[tool.muru.env]
CELERY_QUEUE = { template = "${var:queue}" }
```

**Declaring.** `[tool.muru.vars]` (a `muru.toml`'s `[vars]`) has one entry for each var: a string is its value, `{}` declares one with no value, which each way of running must set, and `{ default = "..." }` is the table form of a value (`muru_config::vars::Declaration`). A name is a lower-case identifier, as a place's is, and none is reserved.

**A var's value is a template**, always, since the table has no other use. It takes `${place:NAME}`, `${var:NAME}` and `$$` (`Scope::VAR`). It takes no `${env:NAME}`, no `${input:NAME}` and no prefix of one process, so a var has one value for the release. Vars resolve by reference, in any order; a cycle is refused, naming the chain, and a var that refers to itself is a cycle of one. An empty value is a value.

**Using.** `${var:NAME}` is taken wherever a template is read: the `template` values of every `env` table (section 8.7.1) and every command line (section 8.7.2). A setting that is no template takes none. A var is not a variable of any process's environment: it reaches a process only where an `env` entry or an argument names it. It holds no secret: its value is shown in listings, in `--print-config` and by a dry run.

**Overrides.** Each way of running sets vars in a table of strings beside the one that binds its places (section 13.8): `[tool.muru.run.vars]`, `[vars]` in `muru.local.toml` and `--var NAME=VALUE` for a run; `[serve.vars]`, `MURU_SERVE_VAR_NAME` and `--var` for serve; the daemon's machine-wide `[vars]` and an application's `[app.NAME.vars]`. An override replaces the declared value and is a template with the same rules, whichever table, variable or option gives it.

**Refused.** When the configuration is read: a `${var:NAME}` that nothing declares or sets, with the closest name; a value that is no template or takes a reference a var does not; a cycle. When a process is prepared: a var declared with no value that nothing sets, with how to set it where the project runs, and a place in a var's value that has no path. An override of a var that nothing declares and no template uses is refused with the closest declared name, as a place's binding is: at start under `muructl run` and `muructl serve`, and under the daemon when a file is applied and no release of the application declares or uses it. The machine-wide `[vars]` are exempt.

**When.** A release records the vars its source declares, as written, with its places. They are resolved, with the overrides in force, each time a process of the release is prepared, after its places and before its templates, so an override changed by an apply or a reload is the value of what starts after it.

**Where they are shown (issue 1054).** Five commands list a release's places and vars, each with the value a start would resolve now (`places::release_places`, as a start resolves them) and the layer it came from: the project, `[app.NAME.places]` or `[app.NAME.vars]`, the daemon's `[places]` or `[vars]`, or Muru for `data`, `media`, `uploads` and `static`, listed with the named places as `muructl run` lists them at start. A place given through another says so (`as research:datasets`), a var built from a template shows the template beside its value, and a binding or value the project does not declare says that (`places::Listing`, `places::described`, the admin protocol's `NamedValue`). `muructl release show` and its JSON (the `Release` message's `places`, `vars` and `named_error`, filled by `GetRelease` alone, and the MCP `release` tool through it) and `muructl deploy --dry-run` (the `DeployPlan`'s, for the release it would create, beside its `env` lines) give them for any release, running or not. `muructl debug inspect` gives them ahead of the workers' answers in every mode (the `DebugResponse`'s, for `inspect`): under the daemon as above, under `muructl run` and `muructl serve` from the run's own layers, worked out at start, with the layer of the run that gave each (`Resolved::listing`). `muructl deployment show --effective` has a line for each var and place of each release of the exported state, with its layer, among its settings' lines. Each listing ends with one line: places and vars are what a start resolves now; a change reaches the processes started after it. Nothing is recorded of what a release's processes started with, so a listing cannot say whether a running process has the value shown (issue 1057 is the idea of such a check). `muructl apply --dry-run` and `muructl deployment diff` name, on the change to `[app.NAME.places]` or `[app.NAME.vars]`, the application's running releases, which take it when their processes next start; a reload of the daemon's own file has no plan, so a change to its `[places]` or `[vars]` is named nowhere before it is made. `muructl status --app` stays a summary, and `--print-config`, a run's start-up lines and `muructl deployment export` are unchanged.

**One code path.** A var's value is read by `Template::read` and `${var:NAME}` is the `Part::Var` of every template. What defines a name and how it resolves is one core for places and vars, `muru_config::named`: `Sources` holds the declarations, the overrides of one way of running, the machine-wide ones and what the settings use; `named::resolve` resolves each name by reference with a cycle refused, and gives the refusals of a name that is not declared and of one that is set and unused; `named::needed` and `named::first_unused` are what an apply checks an application's table with. `places` and `vars` each say what a value is (`named::Kind`): a directory with its `create` and `mode`, or a text. The layers of each way of running are laid in one order for both (`muructl`'s `places::run_layers` and `serve_layers`), one walk of a release's settings finds the places and the vars they name (`places::uses` and `places::var_uses`), and one function resolves the two for the daemon, `muructl run` and `muructl serve` (`places::with_names`): the places first, those the vars in force name counted as used, then the vars, so a release that cannot have one has neither and does not start. The daemon keeps its machine-wide tables of both together (`places::Shared`), and an application's record holds its `vars` beside its `places` (state schema 29).

### 8.7.4 A clean environment for a run and a serve

`muructl run` and `muructl serve` can start the application's processes as the daemon starts a release's, from a clean environment with a list of what is let through (issue 1052, ADR 0101). An application that reads a variable of the developer's shell without the project saying so works in development and fails at its first deploy; with these two settings the project states what it takes from outside, and a run finds what is missing.

```toml
[tool.muru.run]
clean_env = true
pass_env = ["DATABASE_URL", "SENTRY_DSN", "AWS_*"]
```

**What is cleaned.** With `clean_env = true` the host and its workers, the project's commands muructl runs itself (`muructl command run` and `muructl exec` with no application named, section 9.12) and the run's services (section 9.17) start from, later entries overriding earlier ones:

1. The base of section 8.7, from muructl's own environment when set there: `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `LC_*`, `TZ` and `TMPDIR`. A run has no other user to run as, so the account variables are muructl's.
2. What `pass_env` names: variable names and `PREFIX*` patterns, the daemon's form with its rules, so a name Muru sets (`MURU_*`) and `*` alone are refused when the run or the serve starts.
3. What the project declares in `env`, with a run's `.env` file over it (section 13.1).
4. What Muru sets, as in section 8.7. Under serve that includes `UV_OFFLINE` and `UV_PYTHON_DOWNLOADS` (section 13.9).

Nothing else of the shell or the container reaches them. Both settings are off by default, when everything muructl has is passed on as before.

**What is not.** muructl's own process: it reads its environment for its own work, as a daemon reads its own. That is where uv is found and what a build runs with (section 8.2), the `MURU_*` location variables (section 13.8), a proxy for a download, the file watcher, the development certificate and the debugger's attach. None of them is started from the application's environment, so none is affected.

**`pass_env` without `clean_env`** is no error: the list records what the project expects from outside, everything passes, and `--print-config` says the list is not applied. What a list passes is never checked: a name the environment does not hold passes nothing.

**Templates.** `${env:NAME}` is a variable of the environment the process starts with (section 8.7.1), which is now the clean one, so a template that refers to a variable of the shell that `pass_env` does not name is refused when the run or the serve starts, as the daemon refuses it when the release does.

**Where they are set** is in section 13.8. For `muructl run` a flag is over `muru.local.toml`, which is over the project's run table, for `clean_env`, and `pass_env` adds across the three, so what one developer's tools need (`SSH_AUTH_SOCK`, `PYDEVD_*`) stays out of the committed file. For `muructl serve` they are two more settings of its layers (section 13.9). The daemon reads neither: its `pass_env` is the operator's, in the daemon's file, and a project's list does not feed it.

**What shows it.** `--print-config` has `clean_env` and `pass_env`, each with the layers it came from. A start-up line says the environment is clean and how many variables `pass_env` passed. `muructl debug inspect` shows the values of the base and of what is passed, as under the daemon (section 11.7), where otherwise most of a run's variables are named without a value.

**One code path.** The base and the patterns are `commands::passed_from_daemon`, given muructl's environment and the list; an entry is checked by `commands::check_pass_env`, which the daemon's own file is checked by; a command's and a service's variables are laid over the base by `commands::environment`, as a release's are, and the host's by `commands::over_base`, the step of that function that does it; and the host is started with `HostSpec::clean_env`, the field the daemon sets. muructl works the base out once, when it starts (`clean_env::Start`), and every process of the run is given the same one.

### 8.7.5 The application in a template

A template had no typed reference to the application it is filled for. A project's `env` template reached the name only as `${env:MURU_APP}` and the release as `${env:MURU_RELEASE}`, which work only inside a process's environment, and nothing gave the commit a release came from or the deployment that owns the application. `${app:NAME}` is that reference (issue 1246, ADR 0127), read by the templates module as every other is:

| Reference | Is | Under `muructl run` and `muructl serve` |
| --- | --- | --- |
| `${app:name}` | the application's name, as `MURU_APP` | the same |
| `${app:release}` | the release, as `MURU_RELEASE` | `r1`, then `r2` and so on as a reload starts each release; empty for a command of the project run with no run or serve |
| `${app:revision}` | the commit the release came from, the `commit` of its metadata (section 9.14) | the commit of the project's git checkout under `run`, asked of git once at start and only when a template names it; `--metadata commit=COMMIT`, else `MURU_SERVE_METADATA_COMMIT`, under `serve` |
| `${app:deployment}` | the deployment that owns the application (section 10.4) | the application's name, the deployment a daemon gives an application that nothing else places |

**Where.** Wherever a template is filled for one application: an `env` template of the project, of the application's settings, of a release, of a command and of a service, every command line (section 8.7.2), the value of a var (section 8.7.3), and the templates of the daemon's own file that it fills for each application, of which the key of `[secrets.default]` is the first: it takes `${app:name}` alone of the four, with `${secret:name}` (section 10.8, ADR 0128). An exec secret store's command is run for no application and refuses the reference as one that does not belong; a node's own `[service.NAME]`, which belongs to none either, refuses it when the table is read. A name other than the four is refused when the configuration is read, with the four.

**No variables.** Nothing is added to what Muru sets: `MURU_APP` and `MURU_RELEASE` stay, and a project that wants the revision or the deployment in its environment names the variable itself, `SENTRY_RELEASE = { template = "${app:revision}" }`.

**No commit.** `${app:revision}` is empty when no commit is known: a deploy from a directory git does not track, a container whose image was given none, a release recorded before metadata was. An empty Sentry release or service version is a gap, not a reason for a release not to start. It is said where the configuration is shown, and only when a template names the revision: by `muructl deploy` and its `--dry-run` (`places::revision_note`, the release's `revision_note`), by `muructl release show`, by the start of a run or a serve and by `--print-config`.

**When.** A template is filled when the release starts, as every template is, and the four values are those of the release, so a restart of the same release gives the same ones. The deployment is the one recorded for the application; a deploy or an apply that places it says so to the releases it starts before the record is written (`Info::place`), so a release's first start names the deployment it is being placed in.

**A var.** A var's value is resolved once for a release with its places and the vars it names (`vars::resolve`), and what it names of its application is left as a reference in the result, a `$` in it still doubled; `vars::fill` fills it where the var is used, for the application and release in hand (`Places::var_value`). The daemon's machine-wide `[vars]` take the reference too and have a value for each application that uses them, and none where no application is known.

**One code path.** `templates::App` holds the four values, `Part::App` is the reference, a `Scope` says whether it is taken (`Scope::STORE` alone does not), and `Names::app` gives the value beside a place's path and a var's value. A release's `Places` carry its `App` (`places::release_app`), and `Known` keeps what a service or a managed server names of it for its later instances. Host names and the path an application is mounted at are not references: they change without a new release.

## 8.8 The archive of a project's source

A release's source is a directory on the daemon's machine, or a copy the daemon keeps in its store of sources (section 8.9). A caller sends that copy as an archive (issue 865, the admin API's upload), and what that archive holds and how it is made are Muru's to say once, so that every caller agrees on what a project's source is (ADR 0105, issue 1147). `muructl source list [DIR]` prints the files and `muructl source pack [DIR] -o FILE` writes the archive; neither needs a daemon.

- **What is source.** The regular files and symbolic links under the project's directory, with four things never packed: `.git` at any depth, virtual environments (a directory named `.venv` or holding a `pyvenv.cfg`), bytecode (`__pycache__` directories and `.pyc` and `.pyo` files) and the project's own muru.local.toml. A remote release builds its environment from `uv.lock` (section 8.2), so an environment in the source would be one machine's, and the local file is one developer's. Directories are not entries, so an empty one is not packed, as git keeps none; sockets, pipes and devices are left out.
- **Ignore files.** What `.gitignore` files in the project, those of the repository enclosing it and its `.git/info/exclude` leave out is left out, whether or not the directory is a git checkout and without running git, so uncommitted work is packed and a project that is no checkout packs the same. A user's global ignore file is not read, since the archive must not depend on the machine. A project kept in a directory an enclosing repository ignores as a whole is walked by its own ignore files alone, as the reload watcher walks it (issue 723).
- **The project's own rules.** `[tool.muru.pack]` (`[pack]` in muru.toml) has `include`, globs for files to pack although an ignore file leaves them out, such as built static files, and `exclude`, globs for files to leave out, applied after it; a pattern that matches a directory takes everything in it. `--include` and `--exclude` add to them for one command and `--include-ignored` packs everything an ignore file leaves out. Nothing brings back what is never packed. The daemon, `muructl run` and `muructl serve` ignore the table.
- **Symbolic links** are packed as links, never followed. One whose target is absolute or climbs out of the project is refused by name, with the advice to leave it out, since the daemon's unpacker refuses an archive that holds one and a silent omission would be a deploy missing files.
- **The format** is a plain tar, GNU headers, uncompressed, and reproducible: the entries are in the order of their paths as bytes; each has uid and gid 0, no user or group name, the time 2000-01-01T00:00:00Z (a fixed one late enough for a zip file, which holds no time before 1980 and is what a build of the unpacked source may write) and mode 0644, or 0755 when the owner may execute the file, as git records it, or 0777 for a link. Nothing else of the machine, the checkout or the moment is in it, so the same tree gives the same bytes, and compressing it is the transport's business.
- **The digest** is the SHA-256 of the archive's bytes, reported as `sha256:` and 64 hexadecimal digits. It names the source: an upload of an archive the daemon already holds is recognised by it.
- **The report.** `muructl source pack` says the number of files, their size, the archive's size and digest, and `commit`, `ref` and `dirty` as `muructl deploy` fills them from the git checkout (section 9.14), unless `--no-git-metadata`, so a caller passes them on as the release's metadata; `--json` gives the same as one document. `-o -` writes the archive to standard output and the report to standard error, and is refused with `--json`. A file is written beside its name and moved into place, so a failed pack leaves nothing under the name, and an archive written inside the project is not part of it. A file that changes size while it is packed fails the pack.
- **`muructl source list`** prints the paths that would be packed, one a line, and with `--json` each with its size, mode and link target, for a person to check before a first deploy.
- **Remote deploys.** `muructl deploy` to a daemon on another machine, once the admin API is reached over a network listener (issue 146), packs with the same code and uploads to the daemon's store of sources (section 8.9, issue 1148), so a local and a remote deploy of one project agree on its source.

## 8.9 The daemon's store of sources

The daemon takes a release's source as an archive through the admin API, unpacks it into a directory it owns and makes releases from that copy (ADR 0119, issue 865). A release made from a stored source runs code that nothing outside the daemon changes, and a caller that is not on the daemon's machine has a way to give a release its code.

- **The upload.** `StoreSource` is a client-streaming call. Its first message is a header: the application, the archive's digest (section 8.8), its size in bytes and, for the record, the directory it was packed from. The messages after it are the archive's bytes in order, in pieces of any size. The answer is the stored source: its digest, the files and bytes it holds, when it was stored, and whether this call stored it. The archive is the one `muructl source pack` writes; a compressed one is refused as no tar archive.
- **A source the daemon holds** is not stored again. A header naming a digest the application's store holds is answered at once with that source, `held` set, whatever follows it, so a retried upload neither fails nor duplicates, an unchanged tree deployed twice is stored once, and two releases share one stored source. A header with `check` set asks only that: the answer has `held` unset when the store has no such source, and nothing is stored, so a caller sends the archive only when it is needed.
- **Where it is kept.** `STATE/sources/APP/HEX`, where `HEX` is the digest's 64 hexadecimal digits, with a record beside it, `HEX.json`: the digest, the archive's size, the number of files and their bytes, the time and the directory it was packed from. Each application has its own store, so one application's release user never reads another's code, and a tree deployed as two applications is stored twice. The archive is not kept: the tree is read-only, so it stays what the digest names.
- **Read-only.** Directories are mode 0555 and files 0444, or 0555 for one the archive marks executable, owned by the daemon's user. A release reads its source as its own user, as it reads an environment the daemon built for it, and nothing running as the release writes into it: a release that writes beside its code fails at the write, where a writable copy would give each release its own files and a rollback would bring old ones back. Bytecode goes to `STATE/pycache/APP/RELEASE` (section 8.2) and files to keep go to the data directory (section 13.8).
- **What is refused.** The digest is checked over the bytes received before anything is unpacked. An archive is refused when its bytes are not the size or digest the header gave; when an entry's path is absolute, has a `..` part, is repeated or passes through a symbolic link; when a link's target is absolute or leads out of the tree; and when an entry is anything but a regular file, a directory or a symbolic link, a device or a hard link among them. An upload is written and unpacked in a directory of its own in the application's store, `.incoming-PID-N`, and moved into place whole, so a refused or abandoned upload leaves nothing behind and a source is never seen half unpacked. A daemon that starts removes what an earlier one left of an upload.
- **The size limit.** `max_source_size` in the `[daemon]` table is the largest archive taken, 1GB when not set, and a reload reads it again. It is checked against the header's size, against the bytes as they arrive, and against the unpacked size as the tree is written, and an upload over it is refused with `RESOURCE_EXHAUSTED`.
- **Naming a stored source.** `DeployRequest` and `PlanDeploy` take the digest in `stored_source`, beside `source`, with one of the two set, and an applied file writes `source = { stored = "sha256:..." }` where a directory is a string, so a path and a digest are never mistaken for each other. The release records the digest, and its source directory is the stored tree, so everything that reads a release's source reads the copy. A digest the application's store does not hold is refused, naming the upload. `muructl deployment export` writes the table form for such a release.
- **Removal.** A stored source goes with the last release that names it, removed by `muructl release prune`, `release remove`, `app remove`, an apply's `--prune` or the retention setting alike (section 9.1), and its bytes are counted in what that removal reports, against the last of the releases removed that used it. A source no release names is removed once it is an hour past when it was last stored or asked for, when the daemon starts and after each removal of releases; the hour covers the time between an upload and the deploy that names it, and a deploy that fails before its release is recorded. No command removes one.
- **Listing.** `muructl release show` gives a release's stored source: the digest, its files and size, when it was stored, the directory it was packed from and the other releases that share it. `muructl release list` names it in the source column and counts it in what the release takes on disk. `muructl source stored [APP]` (`ListStoredSources`) lists the store: each source's digest, size, age, the releases using it and where it was packed from, with the store's directory and the size limit.
- **Events.** `source.stored` when an upload is stored, with its files and bytes, and `source.removed` when one is removed, with the bytes given back and whether it went with its last release or unused.
