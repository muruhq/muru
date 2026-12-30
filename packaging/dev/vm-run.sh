#!/bin/bash
# Runs inside the Linux VM (design specification section 15.6): copies the
# source tree from the read-only host mount into the VM's own disk, builds
# muructl and the extension there, and runs the test suites (the Rust unit
# tests, then the Python ones) or the benchmarks.
#
#   vm-run.sh SOURCE test [pytest args]
#   vm-run.sh SOURCE bench [--baseline REV] [bench args]
#   vm-run.sh SOURCE pages [bench/pages/run.py args]
#   vm-run.sh SOURCE free-threading [bench/pages/free.py args]
#
# Invoked by `just vm-test` and `just vm-bench`; SOURCE is the repository
# path on the host, which Lima mounts at the same path.

set -euo pipefail

source=$1
action=$2
shift 2
work=$HOME/muru

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

# Each run builds once from a fresh copy, which incremental compilation
# does not speed up but fills the disk with (issue 630): it is off, and a
# cache earlier runs left is removed.
export CARGO_INCREMENTAL=0
rm -rf "$work/target/debug/incremental" "$work/target/release/incremental"

# What earlier runs left in the temporary directory goes first (issue
# 1339): pytest keeps the directories of its last three runs there, and
# the scenarios that run as root leave files in them that only root can
# remove.
sudo rm -rf "/tmp/pytest-of-$(id -un)"

# So does what uv's cache no longer needs: each run builds the extension
# anew and installs it, and the cache keeps every one of them, which was
# 7 GB when this was added.
uv cache prune --quiet

# A whole run of the test action was measured to take 13 GB of disk from
# nothing built (issue 1339): the dev profile's build of the workspace
# and of the extension, the free-threaded wheel and virtualenv, and the
# temporary directories of two passes of the integration suite. When less
# than that and a margin is free, the dev profile's build output in the
# copy goes (issue 991), at the cost of a full rebuild; if that is not
# enough, the run stops.

min_free_kb=$((16 * 1024 * 1024))
free_kb=$(df -Pk "$HOME" | awk 'NR == 2 { print $4 }')

if [ "$free_kb" -lt "$min_free_kb" ] && [ -f "$work/Cargo.toml" ]; then
    echo "the VM has $((free_kb / 1024))MB free; running cargo clean --profile dev in $work" >&2
    (cd "$work" && cargo clean --profile dev)
    free_kb=$(df -Pk "$HOME" | awk 'NR == 2 { print $4 }')
fi

if [ "$free_kb" -lt "$min_free_kb" ]; then
    echo "error: the VM has $((free_kb / 1024))MB free, less than the $((min_free_kb / 1024 / 1024))GB a run needs" >&2
    exit 1
fi

need_packages=()
command -v rsync >/dev/null || need_packages+=(rsync)
if [ "$action" = bench ] && { [ ! -e /usr/bin/apxs ] || [ ! -e /usr/sbin/apache2 ]; }; then
    need_packages+=(apache2-bin apache2-dev)
fi
if [ "${#need_packages[@]}" -gt 0 ]; then
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${need_packages[@]}"
fi

mkdir -p "$work"
rsync -a --delete \
    --exclude .git --exclude target --exclude .venv --exclude scratch \
    --exclude docs/_build --exclude bench/results --exclude '__pycache__' \
    --exclude '*.so' --exclude .nox --exclude .pytest_cache --exclude .mypy_cache \
    --exclude .ruff_cache \
    "$source/" "$work/"
cd "$work"

# The interpreters are brought to their newest patch release on each run
# (issue 1349), as CI's runners have them, which install afresh: a test
# can pass on one patch release and fail on the next. The releases uv can
# install are a list inside uv itself, so uv is brought up to date first;
# a uv that was not installed by its own installer says so and is left.
uv self update || echo "uv was not updated; the interpreters are the newest this uv knows" >&2
uv python install --upgrade 3.15 3.15t

# The newest installed release of a minor version without the build
# suffix a free-threaded one has, as 3.15.3.
newest_python() {
    uv python list "$1" --only-installed --managed-python 2>/dev/null |
        sed -n 's/^cpython-\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)-.*/\1/p' |
        sort -t. -k3,3n | tail -n 1
}

# uv sync keeps a virtualenv whose interpreter is still installed, so one
# made with an older patch release is removed and made again.
python=$(newest_python 3.15)

if [ -x .venv/bin/python ]; then
    venv_python=$(.venv/bin/python -c 'import platform; print(platform.python_version())' 2>/dev/null || echo broken)

    if [ "$venv_python" != "$python" ]; then
        echo "the virtualenv has Python $venv_python and the newest is $python; making it again" >&2
        rm -rf .venv
    fi
fi

uv sync --only-group dev --only-group fixtures --only-group grpc --python "$python"
(cd packages/muru && uv run --project ../.. maturin develop)

case "$action" in
    test)
        # The Rust unit tests come first, as `just test-rust` runs them:
        # the workspace, then the extension's own tests against the
        # virtualenv's libpython. Some behave differently on Linux.
        command -v cargo-nextest >/dev/null || cargo install cargo-nextest --locked
        just test-rust
        cargo build -p muructl
        uv run pytest "$@"
        uv run pytest tests/integration tests/conformance "$@"
        # The same integration suite on the free-threaded build.
        rm -rf scratch/venv-315t scratch/wheels
        uv venv -q -p 3.15t scratch/venv-315t
        (cd packages/muru && uvx --from 'maturin>=1.8,<2' maturin build -i "$(uv python find 3.15t)" --out ../../scratch/wheels)
        # The same test and fixture packages as the lock file gives 3.15,
        # without the grpc group: grpcio has no free-threaded wheels, so
        # gRPC mounts are unavailable there (section 6.13).
        uv export -q --no-hashes --no-emit-project --only-group dev --only-group fixtures \
            --format requirements.txt -o scratch/requirements-315t.txt
        uv pip install -q --python scratch/venv-315t/bin/python \
            -r scratch/requirements-315t.txt scratch/wheels/muru-*cp315t*.whl
        scratch/venv-315t/bin/python -m pytest -p no:cacheprovider -o pythonpath=tests tests/integration tests/conformance "$@"
        # The scenarios that need root run a daemon through sudo; the
        # users it switches to must be able to read the source tree and
        # the interpreter, so the home directory opens to them.
        chmod o+rx "$HOME"
        uv run pytest -m requires_root tests/integration
        ;;
    bench)
        # The extension is built optimized, as a wheel is. With
        # --baseline REV, that revision is built the same way beside this
        # one and measured as muru-baseline. muructl is a plain release
        # build here, without the profile-guided optimization a wheel has,
        # so that the two are alike whatever REV is.

        baseline=

        if [ "${1:-}" = --baseline ]; then
            baseline=$2
            shift 2
        fi

        cargo build --release -p muructl
        command -v oha >/dev/null || cargo install oha --locked
        uv sync --group bench --python 3.15
        (cd packages/muru && uv run --project ../.. maturin develop --release)
        uv pip install mod_wsgi

        if [ -n "$baseline" ]; then
            old=$HOME/muru-baseline
            rm -rf "$old"
            mkdir -p "$old"
            git -c safe.directory='*' -C "$source" archive "$baseline" | tar -x -C "$old"
            (cd "$old" && cargo build --release -p muructl)
            (cd "$old" && uv venv --python 3.15 .venv && uv pip install --python .venv/bin/python maturin)
            (cd "$old/packages/muru" && VIRTUAL_ENV=$old/.venv "$old/.venv/bin/maturin" develop --release)
            set -- "$@" --baseline-muructl "$old/target/release/muructl" --baseline-python "$old/.venv/bin/python"
        fi

        uv run --group bench python bench/run.py "$@"
        ;;
    pages | free-threading)
        # The measurements behind the documentation's Performance, WSGI vs
        # ASGI and Free threading pages: muructl built with
        # profile-guided optimization, as a release's is, the extension
        # built optimized, uvicorn with the event loop and parser it is
        # deployed with.
        rustup component add llvm-tools-preview
        just pgo
        command -v oha >/dev/null || cargo install oha --locked
        # The client that holds event streams open for the mixed scenario.
        cargo build --release --manifest-path bench/pages/held/Cargo.toml
        uv sync --group bench --python 3.15
        (cd packages/muru && uv run --project ../.. maturin develop --release)
        uv pip install uvloop httptools django

        if [ "$action" = pages ]; then
            uv run --group bench --no-sync python bench/pages/run.py "$@"
            exit
        fi

        # The same packages on the newest free-threaded build, at the
        # versions the environment of the build with the GIL has.
        uv python upgrade 3.15t
        free=$HOME/muru-free-venv
        rm -rf "$free" scratch/wheels-free
        uv venv -q -p 3.15t "$free"
        (cd packages/muru && uvx --from 'maturin>=1.8,<2' maturin build --release -i "$free/bin/python" --out ../../scratch/wheels-free)
        uv pip freeze | grep -E '^(granian|uvloop|django|asgiref|sqlparse|click)==' >scratch/requirements-free.txt
        uv pip install -q --python "$free/bin/python" -r scratch/requirements-free.txt scratch/wheels-free/muru-*cp315t*.whl
        export PAGES_FREE_PYTHON=$free/bin/python
        uv run --group bench --no-sync python bench/pages/free.py "$@"
        ;;
    *)
        echo "unknown action: $action" >&2
        exit 2
        ;;
esac
