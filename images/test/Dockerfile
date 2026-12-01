# Image for the container scenarios of the integration suite (design
# specification section 15.2, the requires_docker marker): muructl and the
# runtime library built from the working tree, with the fixture applications,
# on a plain Python image. tests/integration/test_containers.py builds it
# from the repository root, and test_tutorial_serving_in_a_container.py
# takes muructl and the runtime library's wheel from it.

FROM python:3.13-slim-bookworm AS build

ENV PATH=/root/.cargo/bin:$PATH \
    DEBIAN_FRONTEND=noninteractive

WORKDIR /src

# The toolchain the tree pins, with its components, is installed in the
# same layer as rustup: installing them later, into a toolchain an earlier
# layer holds, renames its directories, which overlayfs refuses.
COPY rust-toolchain.toml .

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential pkg-config curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal \
    && rustup toolchain install \
    && pip install --no-cache-dir maturin

COPY . .

# A debug build is enough for the scenarios and takes half the time of a
# release build.
RUN cargo build -p muructl \
    && cd packages/muru \
    && maturin build --out /wheels

FROM python:3.13-slim-bookworm

# The daemon runs as root in a container and starts the edge and the
# applications as the service user, which must exist (ADR 0026).
RUN useradd --system --no-create-home --shell /usr/sbin/nologin muru

COPY --from=build /src/target/debug/muructl /usr/local/bin/muructl
# The wheel stays in /wheels, where the tutorial test's image unpacks it
# as the runtime library.
COPY --from=build /wheels /wheels
RUN pip install --no-cache-dir /wheels/*.whl uv
COPY tests/fixtures/apps /apps
COPY tests/fixtures/projects /projects
# An environment built as an image's is, with its build record and the
# runtime library in a directory the record names, for the scenarios of a
# command run on its own in a deployment build (issue 1105).
RUN UV_PYTHON_DOWNLOADS=never MURU_OFFLINE=1 MURU_WHEEL_DIR=/wheels \
    muructl build --deployment --target /built/.venv --runtime-dir /opt/built /projects/built
WORKDIR /apps
