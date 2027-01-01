# Task runner entry points for Muru. Run `just` to list them.

set shell := ["bash", "-euo", "pipefail", "-c"]

# Crates that build without a Python interpreter (muru-py needs one).
default_crates := "--workspace --exclude muru-py"
venv_python := justfile_directory() / ".venv" / "bin" / "python"

# List the available recipes.
default:
    @just --list --unsorted

# Check every prerequisite and print install commands for what is missing.
doctor *args:
    sh scripts/doctor.sh {{args}}

# Install Rust components, cargo tools, Python interpreters and the dev environment.
bootstrap:
    rustup show active-toolchain >/dev/null
    rustup component add rustfmt clippy llvm-tools-preview
    just _cargo-tool cargo-nextest cargo-llvm-cov cargo-deny cargo-audit
    uv python install 3.11 3.12 3.13 3.14 3.14t 3.15 3.15t
    uv sync
    @sh scripts/doctor.sh | grep '^venv  *warn' || true
    uv run pre-commit install
    uv run pre-commit install --hook-type commit-msg
    just dev

# Optional extras for the conformance suites (h2spec, Autobahn) and fuzzing.
bootstrap-conformance:
    bash packaging/dev/fetch-h2spec.sh

bootstrap-fuzz:
    rustup toolchain install nightly
    just _cargo-tool cargo-fuzz

# Build the extension into the development virtualenv. Run again after `uv sync`, which removes it.
dev:
    cd packages/muru && uv run --project ../.. maturin develop

# Formatting, lints, types and repository text checks.
lint: lint-text lint-rust lint-python

lint-text:
    sh scripts/check-no-em-dashes.sh
    uv run python scripts/check-user-text.py
    uv run python scripts/check-user-docs.py
    uv run python scripts/check-us-spelling.py
    uv run python scripts/check-performance-charts.py
    uv run python scripts/check-layout.py $(git ls-files --cached --others --exclude-standard '*.py' '*.rs')

lint-rust:
    cargo fmt --all --check
    cargo clippy {{default_crates}} --all-targets -- -D warnings
    PYO3_PYTHON="{{venv_python}}" cargo clippy -p muru-py --all-targets -- -D warnings

lint-python:
    uv run ruff format --check .
    uv run ruff check .
    uv run mypy

# Apply formatters.
fmt:
    cargo fmt --all
    uv run ruff format .
    uv run ruff check --fix .

# Rust unit tests and Python unit tests.
test: test-rust test-python

# The extension's own tests link against the development virtualenv's
# libpython, which Linux finds through LD_LIBRARY_PATH.
test-rust:
    cargo nextest run {{default_crates}}
    PYO3_PYTHON="{{venv_python}}" LD_LIBRARY_PATH="$("{{venv_python}}" -c 'import sysconfig; print(sysconfig.get_config_var("LIBDIR"))')" cargo nextest run -p muru-py

test-python:
    uv run pytest

# Integration scenarios that need no Docker or network (builds muructl and the extension first).
test-integration: dev
    cargo build -p muructl
    uv run pytest tests/integration

# WSGI, ASGI, HTTP and WebSocket conformance suites (builds muructl and the extension first).
conformance: dev
    cargo build -p muructl
    uv run pytest tests/conformance

# Container scenarios and the Autobahn WebSocket suite (needs a container runtime).
test-docker:
    uv run pytest tests/integration tests/conformance -m requires_docker

# Linux suites inside the development container.
test-linux:
    @echo "not yet implemented: runs the Linux suites in images/dev with the source bind-mounted"

# Run one fuzz target.
fuzz target:
    cargo +nightly fuzz run {{target}}

# Performance scenarios (Linux only for representative numbers).
bench *args:
    uv run --group bench python bench/run.py {{args}}

# The build has a target directory of its own, and its result comes out of
# the finished wheel: what an interrupted build leaves is a muructl that
# records what it runs.
# Build muructl as a release does, with profile-guided optimization, as target/pgo/muructl.
pgo:
    #!/usr/bin/env bash
    set -euo pipefail
    export CARGO_TARGET_DIR="{{justfile_directory()}}/target/pgo"
    rm -rf "$CARGO_TARGET_DIR/muructl" "$CARGO_TARGET_DIR/wheel"
    cd packages/muructl
    uvx --from 'maturin>=1.17,<2' maturin build --release --pgo --interpreter "{{venv_python}}" --out "$CARGO_TARGET_DIR/wheel"
    cd "$CARGO_TARGET_DIR/wheel"
    "{{venv_python}}" -m zipfile -e muructl-*.whl .
    install -m 755 muructl-*.data/scripts/muructl "$CARGO_TARGET_DIR/muructl"
    echo "built $CARGO_TARGET_DIR/muructl"

# Regenerate the configuration reference and JSON Schemas from muru-config.
reference:
    MURU_UPDATE_REFERENCE=1 cargo test -p muru-config --test reference

# Build the documentation with warnings as errors. Every page is read
# again (-E), as CI reads them: Sphinx reports a page's warnings only when
# it reads the page, so a build that reused the pages of an earlier one
# would pass with a warning that fails in CI.
docs:
    uv run sphinx-build -W --keep-going -E -b html docs docs/_build/html

# Check documentation links.
docs-linkcheck:
    uv run sphinx-build -b linkcheck docs docs/_build/linkcheck

# A page renamed or removed stays in docs/_build until it is cleaned, as do
# the docs' own extensions' bytecode.
# Remove the documentation build output, for a build from nothing.
docs-clean:
    rm -rf docs/_build docs/_ext/__pycache__

# Build the documentation and open it in the browser.
docs-open: docs
    #!/usr/bin/env bash
    set -euo pipefail
    page="docs/_build/html/index.html"
    if [[ "$(uname -s)" == "Darwin" ]]; then
        open "$page"
    elif command -v xdg-open >/dev/null 2>&1; then
        xdg-open "$page"
    else
        echo "open $page in a browser"
    fi

# Linux virtual machine for Linux-only tests: starts the muru instance, or creates it when there is none.
vm-up:
    #!/usr/bin/env bash
    set -euo pipefail
    if limactl list -q | grep -qx muru; then
        limactl start muru
    else
        limactl start --name muru packaging/dev/lima.yaml
    fi

# Copy the source into the VM, build there, and run the unit and integration suites.
vm-test *args:
    limactl shell muru -- bash -lc "bash '{{justfile_directory()}}/packaging/dev/vm-run.sh' '{{justfile_directory()}}' test {{args}}"

# Copy the source into the VM, build there, and run the benchmarks (see bench/README.md).
vm-bench *args:
    limactl shell muru -- bash -lc "bash '{{justfile_directory()}}/packaging/dev/vm-run.sh' '{{justfile_directory()}}' bench {{args}}"

# Copy the source into the VM, build there, and run the measurements behind the docs' performance pages.
vm-bench-pages *args:
    limactl shell muru -- bash -lc "bash '{{justfile_directory()}}/packaging/dev/vm-run.sh' '{{justfile_directory()}}' pages {{args}}"

# The same for the Free threading page, with a free-threaded Python beside the usual one.
vm-bench-free-threading *args:
    limactl shell muru -- bash -lc "bash '{{justfile_directory()}}/packaging/dev/vm-run.sh' '{{justfile_directory()}}' free-threading {{args}}"

vm-shell:
    limactl shell muru

# Print the project version.
version:
    @grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2

# Set the project version (Cargo.toml is the only place it is stated).
bump version:
    #!/usr/bin/env bash
    set -euo pipefail
    version="{{version}}"

    # Cargo wants a semver pre-release (0.1.0-alpha.31). The Python form of
    # the same version (0.1.0a31, 0.1.0b2, 0.1.0rc1) is translated to it.

    if [[ "$version" =~ ^([0-9]+\.[0-9]+\.[0-9]+)(a|b|rc)([0-9]+)$ ]]; then
        case "${BASH_REMATCH[2]}" in a) pre=alpha ;; b) pre=beta ;; rc) pre=rc ;; esac
        version="${BASH_REMATCH[1]}-$pre.${BASH_REMATCH[3]}"
    fi

    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]] || { echo "not a version: {{version}} (give 1.2.3, 1.2.3-alpha.4 or 1.2.3a4)" >&2; exit 1; }
    sed -i.bak -E "s/^version = \"[^\"]+\"/version = \"$version\"/" Cargo.toml && rm Cargo.toml.bak
    if command -v cargo >/dev/null 2>&1 && [[ -f Cargo.lock ]]; then cargo update --workspace --offline >/dev/null; fi
    echo "version is now $(just version)"

# Preview the changelog that the fragments would produce.
changelog-draft:
    uv run towncrier build --draft --version "$(just version-pep440)"

# Build the changelog from the fragments, for the release pull request.
changelog:
    uv run towncrier build --yes --version "$(just version-pep440)"

# Print the project version in PEP 440 form, as PyPI shows it.
version-pep440:
    @uv run python -c "from packaging.version import Version; print(Version('$(just version)'))"

# Remove build output.
clean:
    cargo clean
    rm -rf docs/_build .nox .pytest_cache .mypy_cache .ruff_cache

# Remove the dev profile's build output only, which is where builds pile up: here, and in the Linux VM's copy when the VM is running.
mostlyclean:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo clean --profile dev

    # The VM is not started for this, and need not exist.
    if command -v limactl >/dev/null 2>&1 && [ "$(limactl list --format '{{{{.Status}}' muru 2>/dev/null)" = Running ]; then
        limactl shell muru -- bash -lc 'if [ -f ~/muru/Cargo.toml ]; then cd ~/muru && cargo clean --profile dev; fi'
    fi

# Install a cargo tool with cargo-binstall when available, otherwise from source.
_cargo-tool +tools:
    for tool in {{tools}}; do \
        if command -v "$tool" >/dev/null 2>&1; then continue; fi; \
        if command -v cargo-binstall >/dev/null 2>&1; then cargo binstall -y "$tool"; else cargo install --locked "$tool"; fi; \
    done
