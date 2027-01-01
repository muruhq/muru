"""Check that the performance pages' charts are drawn from the results kept beside them.

The charts in docs/images/performance/, and the measured peaks and times in
the calculator of the Scaling model page, come from bench/pages/results/.
Results measured again and not copied there, or copied and not drawn, leave
the documentation with figures that nothing in the repository supports. This
draws every chart again, needing no server and no measurement, and compares
each with the documentation's, byte for byte.

It does not read the tables of the pages, which are written by hand from
what charts.py and free_charts.py print.

Usage: check-performance-charts.py

Exits 1 when a result is missing, or when a chart or the calculator differs.
"""

from __future__ import annotations

import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PAGES = ROOT / "bench" / "pages"
RESULTS = PAGES / "results"
CHARTS = ROOT / "docs" / "images" / "performance"

sys.path.insert(0, str(PAGES))

import scaling_model  # noqa: E402


def drawn(out: Path) -> str | None:
    """Draw every chart into a directory, and say what went wrong, or None."""

    for script in ("charts.py", "free_charts.py"):
        ran = subprocess.run(
            [sys.executable, str(PAGES / script), str(RESULTS), str(out)],
            capture_output=True,
            text=True,
            check=False,
        )

        if ran.returncode:
            return f"bench/pages/{script} failed: {ran.stderr.strip().splitlines()[-1]}"

    return None


def differences(out: Path) -> list[str]:
    """Name what the charts drawn and the documentation's do not agree on."""

    drew = {path.name: path.read_bytes() for path in out.glob("*.svg")}
    shown = {path.name: path.read_bytes() for path in CHARTS.glob("*.svg")}
    found = []

    for name in sorted(drew.keys() | shown.keys()):
        place = f"docs/images/performance/{name}"

        if name not in shown:
            found.append(f"{place} is missing: the results have a chart for it")
        elif name not in drew:
            found.append(f"{place} is drawn by no script from the results")
        elif drew[name] != shown[name]:
            found.append(f"{place} differs from the results")

    page = scaling_model.PAGE.read_text()

    if scaling_model.updated(page, RESULTS) != page:
        found.append(f"{scaling_model.PAGE.relative_to(ROOT)} differs from the results")

    return found


def main() -> int:
    """Draw the charts and report each that differs."""

    with tempfile.TemporaryDirectory() as directory:
        failed = drawn(Path(directory))
        found = [failed] if failed else differences(Path(directory))

    for line in found:
        print(line)

    if found:
        print(
            "the performance pages and bench/pages/results/ do not agree:"
            " see The documentation's figures in bench/README.md",
            file=sys.stderr,
        )

    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
