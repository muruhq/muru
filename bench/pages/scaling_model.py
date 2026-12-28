"""Put Muru's measured peaks into the documentation's scaling model.

    python bench/pages/scaling_model.py [bench/pages/results]

docs/_static/scaling-model/index.html holds a model of how Muru scales and
the peaks it is compared with. This rewrites those peaks from what run.py
and free.py wrote. The page itself says how far the model is from each, so
open it afterwards. The model's constants are fitted by hand: when the
peaks move away from it, change them in the page.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
PAGE = ROOT / "docs" / "_static" / "scaling-model" / "index.html"

# The handlers the model covers, each with how to read its time and its CPU
# time in ms from the path. Those that wait for a shared lock are left out.

HANDLERS = [
    (r"/cpu\?ms=([\d.]+)", lambda ms: (ms, ms)),
    (r"/wait\?ms=(\d+)&cpu=(\d+)", lambda took, cpu: (took, cpu)),
    (r"/both\?cpu=(\d+)&wait=(\d+)", lambda cpu, wait: (cpu + wait, cpu)),
    (r"/hold\?cpu=(\d+)&wait=(\d+)&lock=0", lambda cpu, wait: (cpu + wait, cpu)),
]


def handler(path: str) -> tuple[int, int] | None:
    """The time and CPU time in ms of the handler at a path, or None for one not covered."""

    if path == "/hello":
        return 0, 0

    for pattern, read in HANDLERS:
        if match := re.fullmatch(pattern, path):
            took, cpu = read(*(float(part) for part in match.groups()))
            return int(took), int(cpu)

    return None


def covered(cell: dict[str, Any]) -> bool:
    """Whether a cell is a peak of Muru under its daemon that the model describes."""

    return (
        cell.get("server") == "muru"
        and cell.get("mode") == "daemon"
        and not cell["front"]
        and cell.get("build") != "free"
        and cell["loop"] != "asyncio"
        and not cell["visit"]
        and cell["valid"]
        and 16 <= cell["connections"] <= 64
        and "peak" in cell.get("load", "")
    )


def peaks(results: Path) -> list[list[Any]]:
    """Each measured peak as the page has it, in the order its table shows them."""

    rows = []

    for file in sorted(results.glob("*.json")):
        cells = json.loads(file.read_text())

        for cell in cells if isinstance(cells, list) else []:
            if not covered(cell) or (times := handler(cell["path"])) is None:
                continue

            rows.append(
                [
                    cell["interface"],
                    cell["processes"],
                    cell["threads"],
                    len(cell["server_cpus"].split(",")),
                    *times,
                    int(cell["tls"]),
                    int(not cell["reuse"]),
                    round(cell["rps"]),
                ]
            )

    return sorted(rows, key=lambda r: (r[0] != "wsgi", r[4], r[6], r[7], r[3], r[1]))


def main() -> int:
    """Rewrite the peaks in the page."""

    results = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "bench" / "pages" / "results"
    rows = peaks(results)

    if not rows:
        print(f"no peaks of Muru in {results}", file=sys.stderr)
        return 1

    lines = ",\n  ".join(json.dumps(row, separators=(",", ":")) for row in rows)
    page, count = re.subn(
        r"const BENCH=\[.*?\]\];", lambda _: f"const BENCH=[{lines}];", PAGE.read_text(), flags=re.S
    )

    if count != 1:
        print(f"no single BENCH in {PAGE}", file=sys.stderr)
        return 1

    PAGE.write_text(page)
    print(f"{len(rows)} peaks written to {PAGE.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
