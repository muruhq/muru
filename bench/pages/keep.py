"""Copy a run's results to the ones kept in the repository.

    python bench/pages/keep.py bench/results/pages-<time> [bench/pages/results]

The documentation's figures are drawn from the results kept in
bench/pages/results/. This copies there what run.py, overload.py or free.py
wrote, without each run's requests by second and its histograms, which are
most of their size.

A run of some of the scenarios, or of some of the servers, replaces only
what it measured again: a cell takes the place of the one kept for the same
server and load, and the others stay. The manifest keeps the first run's
machine and versions, and lists under `later` what was measured afterwards,
when and with which versions. With --whole the run replaces everything kept
for the scenarios it has.

Run charts.py, free_charts.py and scaling_model.py on the results afterwards:
scripts/check-performance-charts.py fails until the documentation has them.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

KEPT = Path(__file__).resolve().parent / "results"
Cells = list[dict[str, Any]]

# What is left out of every run, and the files that only repeat others: each
# of these scenarios also writes its parts, which are kept.

LEFT_OUT = ("by_second", "histogram", "histogram_quick")
REPEATED = ("mixed", "proxy", "proxy-visits", "tls", "overload-so-far")
MANIFESTS = ("manifest", "free-manifest")

# What a cell measured, as opposed to what it found. The CPUs are not among
# them, so that a load measured again on another division replaces the first.

AXES = (
    "variant",
    "path",
    "connections",
    "rate",
    "reuse",
    "resume",
    "visit",
    "idle",
    "slow",
    "random",
    "processes",
    "threads",
    "certificate",
    "beside",
    "build",
    "clients",
    "cores",
    "count",
    "cpu_ms",
    "every",
    "handler",
    "held",
    "kind",
    "load",
    "lock_ms",
    "mix",
    "part",
    "utilization",
)


def trimmed(found: Any) -> Any:
    """The same results without what is left out."""

    if isinstance(found, dict):
        return {name: trimmed(value) for name, value in found.items() if name not in LEFT_OUT}

    return [trimmed(value) for value in found] if isinstance(found, list) else found


def identity(cell: dict[str, Any]) -> str:
    """What a cell measured, the same for a later measurement of the same load."""

    # Results from before these were recorded do not say that TLS sessions
    # were resumed, and with a P-256 key.

    before = {"resume": True, "certificate": "P-256" if cell.get("tls") else None}
    axes = {name: cell.get(name, before.get(name)) for name in AXES}

    # Muru's rate at its peak differs from run to run, and so do the loads
    # that are shares of it: the share says which load it is.

    if cell.get("utilization") is not None:
        del axes["rate"]

    return json.dumps(axes, sort_keys=True)


def merged(kept: Cells, measured: Cells) -> Cells:
    """The kept cells with those measured again replaced, and new ones after them."""

    for cells in (kept, measured):
        if len({identity(cell) for cell in cells}) != len(cells):
            raise SystemExit("two cells of one file measured the same load: add to AXES")

    again = {identity(cell): cell for cell in measured}
    found = [again.pop(identity(cell), cell) for cell in kept]
    return [*found, *again.values()]


def later(manifest: dict[str, Any], files: dict[str, int]) -> dict[str, Any]:
    """What the manifest says of a run added to an earlier one."""

    names = ("started", "platform", "python", "muructl", "packages", "oha", "nginx")
    names += ("server_cpus", "load_cpus", "peak_server_cpus", "peak_load_cpus")
    return {**{name: manifest.get(name) for name in names}, "cells": files}


def keep(source: Path, kept: Path, whole: bool) -> None:
    """Copy the results of a run, and note in the manifest what it was."""

    files: dict[str, int] = {}

    for path in sorted(source.glob("*.json")):
        if path.stem in REPEATED or path.stem in MANIFESTS:
            continue

        cells = trimmed(json.loads(path.read_text()))
        place = kept / path.name
        files[path.stem] = len(cells)

        if place.exists() and not whole:
            cells = merged(json.loads(place.read_text()), cells)

        place.write_text(json.dumps(cells, indent=1) + "\n")
        print(f"{path.stem}: {files[path.stem]} measured, {len(cells)} kept")

    for name in MANIFESTS:
        path, place = source / f"{name}.json", kept / f"{name}.json"

        if not path.exists():
            continue

        manifest = json.loads(path.read_text())

        if place.exists() and not whole:
            first = json.loads(place.read_text())
            first.setdefault("later", []).append(later(manifest, files))
            manifest = first

        place.write_text(json.dumps(manifest, indent=1) + "\n")


def main() -> int:
    """Copy one run's results."""

    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("source", type=Path, help="the directory a run wrote")
    parser.add_argument("kept", type=Path, nargs="?", default=KEPT, help="where results are kept")
    parser.add_argument(
        "--whole", action="store_true", help="replace every cell of the scenarios it has"
    )
    args = parser.parse_args()
    keep(args.source, args.kept, args.whole)
    return 0


if __name__ == "__main__":
    sys.exit(main())
