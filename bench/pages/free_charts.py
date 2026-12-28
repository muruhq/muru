"""Draw the charts of the Free threading page, and print its figures.

    python bench/pages/free_charts.py bench/pages/results [docs/images/performance]

Reads what free.py wrote, and prints what the page's tables are written
from.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

from charts import HIGHER, LOWER, NOTE, Cells, bar_panel, document, legend, pick

# Each build, with the color it has on the charts that compare the two.

BUILDS = {"gil": ("With the GIL", "#257de0"), "free": ("Free-threaded", "#f47230")}
SPLITS = (1, 2, 4, 8)
SPLIT_NAMES = ["1 x 16", "2 x 8", "4 x 4", "8 x 2"]
NAMES = [name for name, _ in BUILDS.values()]
SHADES = [color for _, color in BUILDS.values()]
STARTS = f"The middle of three starts. {NOTE}"


def thread(cells: Cells) -> None:
    print("THREAD kind | peak rps gil, free, change | cpu ms gil, free, change")

    for kind in ("hello", "loop", "objects", "json", "django"):
        gil, free = (pick(cells, kind=kind, build=build) for build in BUILDS)
        served = 100 * (free["rps"] / gil["rps"] - 1)
        used = 100 * (free["cpu_ms_per_request"] / gil["cpu_ms_per_request"] - 1)
        print(
            f"{kind} | {gil['rps']:.0f}, {free['rps']:.0f}, {served:+.0f}% | "
            f"{gil['cpu_ms_per_request']:.3f}, {free['cpu_ms_per_request']:.3f}, {used:+.0f}%"
        )


def split(cells: Cells, out: Path) -> None:
    """Each handler's peak, then its response times at two rates, for every split."""

    handlers = {
        "computes": ("2 ms of Python", 2800),
        "waits": ("2 ms of Python, 20 ms wait", 800),
        "both": ("10 ms of Python, 20 ms wait", 600),
    }
    body = legend(20, 70, NAMES, SHADES)

    for position, (handler, (heading, high)) in enumerate(handlers.items()):
        values = [
            [
                pick(cells, handler=handler, processes=n, build=build, load="peak")["rps"]
                for build in BUILDS
            ]
            for n in SPLITS
        ]
        body += bar_panel(
            62 + position * 310, 112, 260, 190, SPLIT_NAMES, SHADES, values, high, heading
        )

    title = "Requests a second, peak, by how 16 threads are split into processes x threads"
    (out / "free-split-peak.svg").write_text(document(960, 345, title, STARTS, body, HIGHER))
    print("SPLIT handler load build | " + ", ".join(SPLIT_NAMES))

    for handler in handlers:
        for build in BUILDS:
            row = [
                pick(cells, handler=handler, processes=n, build=build, load="peak") for n in SPLITS
            ]
            print(
                f"{handler} peak {build} | "
                + " | ".join(f"{c['rps']:.0f} cpu {c['cpu_ms_per_request']:.1f}" for c in row)
            )

        for load in ("light", "heavy"):
            for build in BUILDS:
                row = [
                    pick(cells, handler=handler, processes=n, build=build, load=load)
                    for n in SPLITS
                ]
                print(
                    f"{handler} {load} {row[0]['rate']:.0f}/s {build} | "
                    + " | ".join(
                        f"{c['p50_ms']:.1f}/{c['p90_ms']:.1f}/{c['p99_ms']:.1f}"
                        f"{'' if c['valid'] else ' not all answered'}"
                        for c in row
                    )
                )


def shared(cells: Cells, out: Path) -> None:
    """What one free-threaded process serves with more threads, for five kinds of work."""

    counts = (1, 2, 4, 6)
    kinds = {
        "loop": "A loop",
        "own": "Objects of its own",
        "shared": "Shared objects",
        "locked": "A shared lock",
        "django": "A Django page",
    }
    print(f"SHARED kind | peak rps and times one thread's, cpu ms, for {counts} threads")
    values = []

    for kind in kinds:
        row = [pick(cells, kind=kind, threads=n) for n in counts]
        values.append([c["rps"] / row[0]["rps"] for c in row])
        print(
            f"{kind} | "
            + " | ".join(
                f"{c['rps']:.0f} ({c['rps'] / row[0]['rps']:.1f}) {c['cpu_ms_per_request']:.2f}"
                for c in row
            )
        )

    shades = ["#a9cbf4", "#6ba6ec", "#257de0", "#124d94"]
    body = legend(20, 70, ["1 thread", "2 threads", "4 threads", "6 threads"], shades)
    body += bar_panel(
        62, 112, 860, 190, list(kinds.values()), shades, values, 6, "Times what one thread serves"
    )
    title = "What one free-threaded process serves as it is given more threads"
    (out / "free-thread-scaling.svg").write_text(document(960, 345, title, STARTS, body, HIGHER))


def locks(cells: Cells, out: Path) -> None:
    """Peaks and response times by how long each request holds a lock its process shares."""

    times = (0, 0.1, 1, 5)
    parts = {"computes": times, "both": times[:3], "waits-locked": (5,)}
    print("LOCKS handler build | rps, p50/p90/p99 at the steady rate for " + ", ".join(SPLIT_NAMES))

    for handler, held in parts.items():
        for build in BUILDS:
            for lock in held:
                shown = []

                for n in SPLITS:
                    most = pick(
                        cells, handler=handler, build=build, lock_ms=lock, processes=n, load="peak"
                    )
                    steady = [
                        c
                        for c in cells
                        if (c["handler"], c["build"], c["lock_ms"], c["processes"])
                        == (handler, build, lock, n)
                        and c["load"] != "peak"
                    ]
                    shown.append(
                        f"{most['rps']:.0f}"
                        + "".join(
                            f" {c['p50_ms']:.1f}/{c['p90_ms']:.1f}/{c['p99_ms']:.1f}"
                            f" at {c['rate']:.0f}"
                            for c in steady
                        )
                    )

                print(f"{handler} {build} {lock:g} ms | " + " | ".join(shown))

    shades = ["#a9cbf4", "#6ba6ec", "#257de0", "#124d94"]
    body = legend(20, 70, SPLIT_NAMES, shades)

    for position, (build, (heading, _)) in enumerate(BUILDS.items()):
        values = [
            [
                pick(
                    cells, handler="computes", build=build, lock_ms=lock, processes=n, load="peak"
                )["rps"]
                for n in SPLITS
            ]
            for lock in times
        ]
        groups = ["No lock"] + [f"{lock:g} ms" for lock in times[1:]]
        body += bar_panel(62 + position * 470, 112, 420, 190, groups, shades, values, 600, heading)

    title = "Requests a second, peak, by how long a request of 10 ms holds a shared lock"
    (out / "free-locks.svg").write_text(document(960, 345, title, STARTS, body, HIGHER))


def memory(cells: Cells, out: Path) -> None:
    """A Django page's peak and what its processes hold, for every split."""

    rows = {
        build: [pick(cells, processes=n, build=build, load="peak") for n in SPLITS]
        for build in BUILDS
    }
    print("MEMORY build | rps, cpu ms, python MB, edge MB for " + ", ".join(SPLIT_NAMES))

    for build, row in rows.items():
        print(
            f"{build} | "
            + " | ".join(
                f"{c['rps']:.0f}, {c['cpu_ms_per_request']:.1f}, {c['memory']['python']:.0f},"
                f" {c['memory']['edge']:.0f}"
                for c in row
            )
        )

    served = [[rows[build][n]["rps"] for build in BUILDS] for n in range(len(SPLITS))]
    held = [[rows[build][n]["memory"]["python"] for build in BUILDS] for n in range(len(SPLITS))]
    body = legend(20, 70, NAMES, SHADES)
    body += bar_panel(
        62,
        112,
        400,
        190,
        SPLIT_NAMES,
        SHADES,
        served,
        600,
        "Requests a second, peak. Higher is better",
    )
    body += bar_panel(
        532,
        112,
        400,
        190,
        SPLIT_NAMES,
        SHADES,
        held,
        500,
        "Memory of the Python processes, MB. Lower is better",
    )
    title = "A Django page, by how 16 threads are split into processes x threads"
    (out / "free-django.svg").write_text(document(960, 345, title, STARTS, body, ""))


def cost(cells: Cells, out: Path) -> None:
    """Requests of uneven cost for several processes and for one, on each build."""

    shown = {
        "muru-wsgi-4x4-gil": ("With the GIL, 4 x 4", "#257de0"),
        "muru-wsgi-4x4-free": ("Free-threaded, 4 x 4", "#f47230"),
        "muru-wsgi-1x16-free": ("Free-threaded, 1 x 16", "#00b894"),
        "muru-wsgi-1x16-gil": ("With the GIL, 1 x 16", "#f2a600"),
    }
    loads = (0.5, 0.75, 0.9)
    print("COST load rate | " + ", ".join(shown))

    for load in loads:
        row = [pick(cells, variant=key, utilization=load) for key in shown]
        print(
            f"{load:.0%} {row[0]['rate']:.0f}/s | "
            + " | ".join(
                f"{c['p50_ms']:.1f}/{c['p90_ms']:.1f}/{c['p99_ms']:.0f}"
                f" gil {c['muru'].get('gil', {}).get('mean_ms', 0):.2f}"
                f" handler {c['muru']['handler']['mean_ms']:.2f}"
                for c in row
            )
        )

    # One process with the GIL cannot serve even the lightest of the
    # loads, so its times have no place on the chart's scale.

    drawn = list(shown)[:3]
    colors = [shown[key][1] for key in drawn]
    values = [
        [pick(cells, variant=key, utilization=load)["p90_ms"] for key in drawn] for load in loads
    ]
    body = legend(20, 70, [shown[key][0] for key in drawn], colors)
    body += bar_panel(
        62,
        112,
        570,
        190,
        [f"{load:.0%} load" for load in loads],
        colors,
        values,
        40,
        "Milliseconds",
    )
    title = "90th percentile response time when 2 requests in 100 are slow"
    (out / "free-uneven-p90.svg").write_text(document(660, 345, title, STARTS, body, LOWER))


def asgi(cells: Cells) -> None:
    print("ASGI workers where build | peak | at 75%: rate p50/p90/p99")

    for processes in (1, 4):
        for where in ("loop", "thread"):
            for build in BUILDS:
                key = f"muru-asgi-{where}-{processes}-{build}"
                most = pick(cells, variant=key, load="peak")
                at = pick(cells, variant=key, load="visits")
                print(
                    f"{processes} {where} {build} | {most['rps']:.0f} | {at['rate']:.0f}/s"
                    f" {at['p50_ms']:.1f}/{at['p90_ms']:.1f}/{at['p99_ms']:.0f}"
                )


def streams(cells: Cells, out: Path) -> None:
    """How late events reach open streams as views compute beside them, on each build."""

    arranged = {
        "muru-wsgi-handoff": ("Muru WSGI, streams handed to ASGI", "#257de0"),
        "muru-asgi-thread": ("Muru ASGI, CPU through to_thread", "#f47230"),
        "muru-asgi-handoff": ("Muru ASGI, CPU handed to WSGI", "#00b894"),
        "muru-wsgi-handoff-group": ("Muru WSGI, streams in a worker group", "#f2a600"),
    }
    loads = (0.0, 0.5, 0.75, 0.9)
    colors = [color for _, color in arranged.values()]
    names = [name for name, _ in arranged.values()]
    body = legend(20, 70, names[:2], colors[:2]) + legend(20, 90, names[2:], colors[2:])
    print("STREAMS lateness p50 / p99 ms, views' p90 | " + ", ".join(arranged))

    for position, (build, (heading, _)) in enumerate(BUILDS.items()):
        values = []

        for load in loads:
            row = [pick(cells, variant=f"{key}-{build}", utilization=load) for key in arranged]
            values.append([c["lateness"]["p99_ms"] for c in row])
            print(
                f"{build} {load:.0%} | "
                + " | ".join(
                    f"{c['lateness']['p50_ms']:.1f} / {c['lateness']['p99_ms']:.1f},"
                    f" {c.get('p90_ms') or 0:.1f}"
                    for c in row
                )
            )

        groups = ["No load"] + [f"{load:.0%} load" for load in loads[1:]]
        body += bar_panel(
            62 + position * 470, 132, 420, 190, groups, colors, values, 120, f"{heading}, ms"
        )

    title = (
        "How late events reach 2,000 open streams, 99th percentile, as views compute beside them"
    )
    (out / "free-stream-lateness.svg").write_text(document(960, 365, title, STARTS, body, LOWER))


def servers(cells: Cells, out: Path) -> None:
    """Muru and Granian on each build: peak, uneven cost and memory."""

    shown = {
        "muru-wsgi": ("Muru WSGI, 4 x 4", "#257de0"),
        "muru-wsgi-one": ("Muru WSGI, 1 x 16", "#00b894"),
        "granian-wsgi": ("Granian WSGI", "#008a17"),
        "muru-asgi": ("Muru ASGI", "#f47230"),
        "granian-asgi": ("Granian ASGI", "#6a4ce2"),
    }
    loads = (0.5, 0.75)
    print("SERVERS | peak | 50%, 75%: p50/p90/p99 | python MB, edge MB")

    for build in BUILDS:
        for key in shown:
            variant = f"{key}-{build}"
            most = pick(cells, variant=variant, load="peak")
            row = [pick(cells, variant=variant, utilization=load) for load in loads]
            held = row[-1]["memory"]
            print(
                f"{variant} | {most['rps']:.0f} | "
                + ", ".join(
                    f"{c['rate']:.0f}/s {c['p50_ms']:.1f}/{c['p90_ms']:.1f}/{c['p99_ms']:.0f}"
                    for c in row
                )
                + f" | {held['python']:.0f}, {held['edge']:.0f}"
            )

    # Muru in one process is drawn on the free-threaded build alone, since
    # with the GIL it cannot serve the load.

    body = []

    for position, (build, (heading, _)) in enumerate(BUILDS.items()):
        keys = [key for key in shown if build == "free" or key != "muru-wsgi-one"]
        values = [
            [pick(cells, variant=f"{key}-{build}", utilization=load)["p90_ms"] for key in keys]
            for load in loads
        ]
        body += bar_panel(
            62 + position * 470,
            112,
            420,
            190,
            [f"{load:.0%} load" for load in loads],
            [shown[key][1] for key in keys],
            values,
            100,
            f"{heading}, ms",
        )

    body = legend(20, 70, [name for name, _ in shown.values()], [c for _, c in shown.values()]) + (
        body
    )
    title = "90th percentile response time when 2 requests in 100 are slow, Muru and Granian"
    (out / "free-servers-p90.svg").write_text(document(960, 345, title, STARTS, body, LOWER))


def main() -> int:
    """Draw the charts of every scenario there are results for."""

    if len(sys.argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2

    source = Path(sys.argv[1])
    out = Path(sys.argv[2]) if len(sys.argv) > 2 else Path("docs/images/performance")

    def load(name: str) -> Cells:
        cells: Cells = json.loads((source / f"free-{name}.json").read_text())
        return cells

    thread(load("thread"))
    split(load("split"), out)
    shared(load("shared"), out)
    locks(load("locks"), out)
    memory(load("memory"), out)
    cost(load("cost"), out)
    asgi(load("asgi"))
    streams(load("streams"), out)
    servers(load("servers"), out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
