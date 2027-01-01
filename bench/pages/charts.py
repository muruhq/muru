"""Draw the charts of the documentation's performance pages, and print their figures.

    python bench/pages/charts.py bench/results/pages-<time> [docs/images/performance]

Reads what run.py wrote. The charts are static SVG on a white card, each
drawn beside a table of the same figures in the page; what is printed is
what those tables are written from.

Muru is drawn as the daemon runs it. The figures for muructl run and
muructl serve are printed beside the daemon's, for the page's comparison
of the three.
"""

from __future__ import annotations

import json
import math
import statistics
import sys
from pathlib import Path
from typing import Any

INK, MUTED, GRID, SURFACE = "#191919", "#666666", "#e6e6e6", "#ffffff"
FONT = 'font-family="system-ui, -apple-system, Segoe UI, Helvetica, Arial, sans-serif"'

# A server keeps its color on every chart.

COLOR = {
    "muru-wsgi": "#257de0",
    "muru-asgi": "#f47230",
    "muru-asgi-c8": "#00b894",
    "gunicorn": "#f2a600",
    "uvicorn": "#ee7fac",
    "granian-wsgi": "#008a17",
    "granian-asgi": "#6a4ce2",
}
OWN = ("edge", "connect", "transit", "prepare", "return")
MURU = "daemon"
MODES = ("run", "serve", "daemon")

# The nginx arrangements, in the order the page lists them, each with the
# color it has on the proxy charts.

FRONTS = {
    "": ("No proxy", "#257de0"),
    "nginx-unix-keepalive": ("nginx, Unix socket, keepalive", "#f47230"),
    "nginx-unix-close": ("nginx, Unix socket, connection per request", "#00b894"),
    "nginx-tcp-keepalive": ("nginx, TCP, keepalive", "#f2a600"),
    "nginx-tcp-close": ("nginx, TCP, connection per request", "#ee7fac"),
}
WORKER, EDGE = "#257de0", "#b35309"
SERVERS = ["muru-wsgi", "gunicorn", "granian-wsgi", "muru-asgi", "uvicorn", "granian-asgi"]
NOTE = "Linux, servers and load generator on separate cores."

# Which way is better goes at the top right of every chart, so that nobody
# has to work it out from the title.

HIGHER, LOWER = "Higher is better", "Lower is better"
Cells = list[dict[str, Any]]


# The version of Granian in the results that do not say.

FIRST_GRANIAN = "2.8.10"


def text(
    x: float,
    y: float,
    content: str,
    size: int = 12,
    fill: str = INK,
    anchor: str = "start",
    weight: str = "normal",
) -> str:
    return (
        f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" fill="{fill}" '
        f'text-anchor="{anchor}" font-weight="{weight}">{content}</text>'
    )


def short(value: float) -> str:
    """A figure as a label: whole from 10, one decimal from 1, two below."""

    if value >= 10:
        return f"{value:.0f}"

    return f"{value:.1f}" if value >= 1 else f"{value:.2f}"


def document(
    width: int, height: int, title: str, subtitle: str, body: list[str], better: str
) -> str:
    """The SVG document: a white card with a title, which way is better, and a line under them."""

    return "\n".join(
        [
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
            f'width="{width}" height="{height}" {FONT} role="img" aria-label="{title}">',
            f'<rect width="{width}" height="{height}" rx="8" fill="{SURFACE}" stroke="{GRID}"/>',
            text(20, 28, title, 14, INK, weight="600"),
            text(width - 20, 28, better, 12, INK, "end", "600"),
            text(20, 46, subtitle, 12, MUTED),
            *body,
            "</svg>",
            "",
        ]
    )


def legend(x: float, y: float, names: list[str], colors: list[str]) -> list[str]:
    out = []

    for name, color in zip(names, colors, strict=True):
        out.append(f'<rect x="{x}" y="{y - 9}" width="10" height="10" rx="2" fill="{color}"/>')
        out.append(text(x + 15, y, name, 12, INK))
        x += 15 + 7 * len(name) + 22

    return out


def line_panel(
    x0: float,
    y0: float,
    width: float,
    height: float,
    categories: list[str],
    series: list[tuple[str, list[float]]],
    low: float,
    high: float,
    xlabel: str,
) -> list[str]:
    """Lines over categories on a log scale, every point labeled: (color, values) each."""

    def sy(value: float) -> float:
        span = math.log10(high) - math.log10(low)
        return y0 + height - (math.log10(max(value, low)) - math.log10(low)) / span * height

    def sx(index: int) -> float:
        return x0 + (index + 0.5) * width / len(categories)

    out = []
    tick = low

    while tick <= high * 1.0001:
        out.append(
            f'<line x1="{x0}" x2="{x0 + width}" y1="{sy(tick):.1f}" y2="{sy(tick):.1f}" '
            f'stroke="{GRID}"/>'
        )
        out.append(text(x0 - 6, sy(tick) + 4, f"{tick:g}", 11, MUTED, "end"))
        tick *= 10

    for index, category in enumerate(categories):
        out.append(text(sx(index), y0 + height + 16, category, 11, MUTED, "middle"))

    out.append(text(x0 + width / 2, y0 + height + 34, xlabel, 11, MUTED, "middle"))

    for number, (color, values) in enumerate(series):
        points = " ".join(f"{sx(i):.1f},{sy(v):.1f}" for i, v in enumerate(values))
        out.append(
            f'<polyline points="{points}" fill="none" stroke="{color}" stroke-width="2" '
            f'stroke-linejoin="round"/>'
        )

        for index, value in enumerate(values):
            out.append(
                f'<circle cx="{sx(index):.1f}" cy="{sy(value):.1f}" r="4" fill="{color}" '
                f'stroke="{SURFACE}" stroke-width="2"/>'
            )

            # A label goes below its point when another series is higher
            # there, so two lines that run close keep their labels apart.

            others = [other[index] for n, (_, other) in enumerate(series) if n != number]
            offset = 18 if any(other > value for other in others) else -10
            out.append(text(sx(index), sy(value) + offset, short(value), 11, INK, "middle"))

    return out


def bar_panel(
    x0: float,
    y0: float,
    width: float,
    height: float,
    groups: list[str],
    colors: list[str],
    values: list[list[float]],
    high: float,
    heading: str,
    marked: list[list[bool]] | None = None,
) -> list[str]:
    """Grouped bars from zero, a bar a color in each group, every bar labeled.

    A bar that is `marked` has an asterisk after its figure, which the
    heading says the meaning of.
    """

    def sy(value: float) -> float:
        return y0 + height - value / high * height

    out = [text(x0, y0 - 20, heading, 12, INK, weight="600")]
    group_width = width / len(groups)
    bar = min(34.0, (group_width - 24) / len(colors) - 2)

    for step in range(5):
        tick = high * step / 4
        out.append(
            f'<line x1="{x0}" x2="{x0 + width}" y1="{sy(tick):.1f}" y2="{sy(tick):.1f}" '
            f'stroke="{GRID}"/>'
        )
        out.append(text(x0 - 6, sy(tick) + 4, f"{tick:g}", 11, MUTED, "end"))

    for g, group in enumerate(groups):
        left = x0 + g * group_width + (group_width - len(colors) * (bar + 2)) / 2
        out.append(text(x0 + (g + 0.5) * group_width, y0 + height + 16, group, 11, MUTED, "middle"))

        for s, color in enumerate(colors):
            value = values[g][s]
            x, top = left + s * (bar + 2), sy(min(value, high))
            bottom = y0 + height
            r = min(4.0, bottom - top)
            out.append(
                f'<path d="M{x:.1f},{bottom:.1f} V{top + r:.1f} Q{x:.1f},{top:.1f} '
                f"{x + r:.1f},{top:.1f} H{x + bar - r:.1f} Q{x + bar:.1f},{top:.1f} "
                f'{x + bar:.1f},{top + r:.1f} V{bottom:.1f} Z" fill="{color}"/>'
            )
            label = short(value) + ("*" if marked and marked[g][s] else "")
            out.append(text(x + bar / 2, top - 4, label, 10, INK, "middle"))

    return out


def versioned(name: str, cell: dict[str, Any]) -> str:
    """A server's name with its version, where its cells are of a later one than the rest.

    Granian is in the results at two versions: 2.8.10 in most, whose cells do
    not say, and a later one in those that do.
    """

    return f"{name} {cell['version']}" if later_granian(cell) else name


def later_granian(cell: dict[str, Any]) -> bool:
    """Whether a cell is of a Granian later than the one the first results are of."""

    return cell["server"] == "granian" and cell.get("version", FIRST_GRANIAN) != FIRST_GRANIAN


def production(cells: Cells) -> Cells:
    """The cells with Muru as the daemon runs it, under the names the charts give Muru."""

    found = []

    for cell in cells:
        if cell["server"] == "muru":
            if cell.get("mode", "run") != MURU:
                continue

            name = cell["variant"].split("@")[0].removesuffix(f"-{MURU}")
            label = cell["label"].removesuffix(f" ({MURU})")
            cell = {**cell, "variant": name, "label": label}
        else:
            cell = {**cell, "variant": cell["variant"].split("@")[0]}

        found.append(cell)

    return found


def secure(cells: Cells) -> Cells:
    """The cells of the tls scenario under the charts' names, those over TLS with `+tls`."""

    found = []

    for cell, plain in zip(cells, production_names(cells), strict=True):
        found.append({**cell, "variant": f"{plain}+tls" if cell["tls"] else plain})

    return found


def production_names(cells: Cells) -> list[str]:
    """Each variant's name with its command, its front and TLS left out."""

    return [c["variant"].split("@")[0].split("+")[0].removesuffix(f"-{MURU}") for c in cells]


def pick(cells: Cells, **axes: Any) -> dict[str, Any]:
    """The one cell with those values."""

    return next(c for c in cells if all(c.get(k) == v for k, v in axes.items()))


def own(cell: dict[str, Any]) -> float:
    """Muru's own phases for a request, in ms: a phase's total over the requests served."""

    phases = cell["muru"]
    total = sum(phases[p]["mean_ms"] * phases[p]["count"] for p in OWN if p in phases)
    return float(total / phases["edge"]["count"])


def quantile(cell: dict[str, Any], phase: str, name: str = "p95_ms") -> float:
    return float(cell["muru"].get(phase, {}).get(name, 0.0))


def hello(cells: Cells) -> None:
    print("HELLO variant | mean ms b2b, idle | peak rps | cpu ms b2b, peak | own ms b2b, idle")

    for key in COLOR:
        if key == "muru-asgi-c8":
            continue

        b2b, idle, most = (
            pick(cells, variant=key, load=load) for load in ("back to back", "idle", "peak")
        )
        mine = f"{own(b2b):.3f}, {own(idle):.3f}" if "muru" in b2b else "-"
        print(
            f"{key} | {b2b['mean_ms']:.3f}, {idle['mean_ms']:.2f} | {peak(most)} | "
            f"{b2b['cpu_ms_per_request']:.3f}, {most['cpu_ms_per_request']:.3f} | {mine}"
        )


def modes(hello: Cells, share: Cells) -> None:
    """Muru under muructl run, muructl serve and the daemon, side by side."""

    print("MODES variant | b2b mean | idle mean | peak rps | cpu b2b, peak | own at 0 ms, 50%")

    for interface in ("wsgi", "asgi"):
        for mode in MODES:
            key = f"muru-{interface}" + ("" if mode == "run" else f"-{mode}")
            b2b, idle, most = (
                pick(hello, variant=key, load=load) for load in ("back to back", "idle", "peak")
            )
            empty = pick(share, variant=key, cpu_ms=0, utilization=0.5)
            print(
                f"{key} | {b2b['mean_ms']:.3f} | {idle['mean_ms']:.2f} | {peak(most)} | "
                f"{b2b['cpu_ms_per_request']:.3f}, {most['cpu_ms_per_request']:.3f} | "
                f"{own(empty):.3f} ({100 * own(empty) / empty['mean_ms']:.0f}%)"
            )

    print("MODES share interface cpu | run, serve, daemon: own ms at 50%")

    for interface in ("wsgi", "asgi"):
        for ms in (0, 1, 5, 20):
            shown = []

            for mode in MODES:
                key = f"muru-{interface}" + ("" if mode == "run" else f"-{mode}")
                cell = pick(share, variant=key, cpu_ms=ms, utilization=0.5)
                shown.append(f"{own(cell):.3f}")

            print(interface, ms, ", ".join(shown))


def share(cells: Cells, out: Path) -> None:
    cpus = [0, 1, 5, 20]
    series = []
    print(
        "SHARE interface cpu load | rps | mean | own | own % | wait p50, p95 | queue gil loop p95"
    )

    for interface in ("wsgi", "asgi"):
        for load in (0.5, 0.75, 0.9, 1.0):
            for ms in cpus:
                cell = pick(cells, interface=interface, cpu_ms=ms, utilization=load)
                waits = cell["muru"]["wait"]
                name = "p50_ms" if load == 1.0 else "p95_ms"
                print(
                    f"{interface} {ms} {load} | {cell['rps']:.0f} | {cell['mean_ms']:.2f} | "
                    f"{own(cell):.3f} | {100 * own(cell) / cell['mean_ms']:.2f} | "
                    f"{waits['p50_ms']:.3f}, {waits['p95_ms']:.2f} | "
                    f"{quantile(cell, 'queue', name):.3f} {quantile(cell, 'gil', name):.2f} "
                    f"{quantile(cell, 'loop', name):.2f}"
                )

        # Only the half-capacity cells are drawn: nearer capacity the
        # figures swing from cell to cell, and the page says so.

        half = [pick(cells, interface=interface, cpu_ms=ms, utilization=0.5) for ms in cpus]
        series.append((COLOR[f"muru-{interface}"], [100 * own(c) / c["mean_ms"] for c in half]))

    body = legend(20, 70, ["WSGI", "ASGI"], [COLOR["muru-wsgi"], COLOR["muru-asgi"]])
    body += line_panel(
        62, 100, 420, 200, [str(c) for c in cpus], series, 0.1, 100, "handler CPU, ms"
    )
    title = "Muru's own time as a percentage of the response time"
    (out / "muru-share.svg").write_text(
        document(520, 360, title, f"At 50% of capacity. Log scale. {NOTE}", body, LOWER)
    )


def shown_with_runs(row: Cells) -> str:
    """Each cell's percentiles and CPU a request, with the p90 of every run."""

    return " | ".join(
        f"{c['variant']}: {c['p50_ms']:.1f}/{c['p90_ms']:.1f}/{c['p99_ms']:.1f}"
        f" cpu {c['cpu_ms_per_request']:.2f} {[round(run['p90_ms'], 1) for run in c['runs']]}"
        for c in row
    )


def uneven(cells: Cells, out: Path) -> None:
    groups = {
        "wsgi": ["muru-wsgi", "gunicorn", "granian-wsgi"],
        "asgi": ["muru-asgi", "uvicorn", "granian-asgi"],
    }
    names = {c["variant"]: c["label"] for c in cells}
    keys = [key for key in COLOR if key in names]
    body = legend(20, 70, [names[key] for key in keys], [COLOR[key] for key in keys])
    print("UNEVEN mix load interface rate | variant: p50/p90/p99 cpu runs' p90")

    for position, (interface, members) in enumerate(groups.items()):
        values = [
            [
                pick(cells, variant=m, mix="uneven", utilization=load, visit=2)["p90_ms"]
                for m in members
            ]
            for load in (0.5, 0.75)
        ]
        body += bar_panel(
            62 + position * 420,
            112,
            370,
            190,
            ["50% load", "75% load"],
            [COLOR[m] for m in members],
            values,
            80,
            interface.upper(),
        )

        for mix in ("even", "uneven"):
            for load in (0.5, 0.75):
                row = [pick(cells, variant=m, mix=mix, utilization=load, visit=2) for m in members]
                print(mix, load, interface, round(row[0]["rate"]), shown_with_runs(row))

        for visit in (1, 2, 6, 0):
            row = [
                pick(cells, variant=m, mix="uneven", utilization=0.75, visit=visit) for m in members
            ]
            print("requests a visit", visit or "kept open", interface, shown_with_runs(row))

    title = "p90 response time when 2 requests in 100 are slow, ms"
    subtitle = f"Every request 1 ms of Python, 2% of them 50 ms more; 4 processes each. {NOTE}"
    (out / "uneven-p90.svg").write_text(document(900, 345, title, subtitle, body, LOWER))

    values = [
        [
            pick(cells, variant=key, mix="uneven", utilization=0.75, visit=visit)["p90_ms"]
            for visit in (2, 0)
        ]
        for key in SERVERS
    ]
    shades = ["#257de0", "#f47230"]
    body = legend(
        20, 70, ["2 requests a connection", "256 connections kept open for the run"], shades
    )
    body += bar_panel(
        62, 112, 800, 190, [names[key] for key in SERVERS], shades, values, 120, "Milliseconds"
    )
    title = "p90 response time when 2 requests in 100 are slow, by how clients connect"
    subtitle = f"The same requests at the same rate, at 75% load. {NOTE}"
    (out / "connections-p90.svg").write_text(document(900, 345, title, subtitle, body, LOWER))


def rates(cells: Cells, peaks: Cells, out: Path) -> None:
    """The CPU a hello world takes at four rates and at each server's peak."""

    names = {c["variant"]: c["label"] for c in cells}
    colors = [COLOR[key] for key in SERVERS]
    steps = (300, 1000, 3000, 10000)
    rows = [[pick(cells, variant=key, rate=rate) for key in SERVERS] for rate in steps]
    rows.append([pick(peaks, variant=key, load="peak") for key in SERVERS])
    print("RATES rate | cpu ms, mean ms; cpu by part | " + ", ".join(SERVERS))

    for rate, row in zip([*steps, "peak"], rows, strict=True):
        print(
            f"{rate} | "
            + " | ".join(
                f"{c['cpu_ms_per_request']:.3f}, {c['mean_ms']:.2f}; "
                + ", ".join(f"{part} {ms:.3f}" for part, ms in c["cpu_ms_by_part"].items())
                for c in row
            )
        )

    values = [[c["cpu_ms_per_request"] for c in row] for row in rows]
    groups = [f"{rate:,} a second" for rate in steps] + ["Peak"]
    body = legend(20, 70, [names[key] for key in SERVERS], colors)
    body += bar_panel(62, 112, 860, 190, groups, colors, values, 0.6, "Milliseconds")
    title = "CPU time for a 14 byte response, by the requests sent a second"
    (out / "rates-cpu.svg").write_text(document(960, 345, title, NOTE, body, LOWER))


def served(cell: dict[str, Any], *names: str) -> float:
    """A figure of how a server shared requests out: the median of the cell's runs."""

    found = []

    for run in cell["runs"]:
        value = run["served"]

        for name in names:
            value = value[name]

        found.append(float(value))

    return statistics.median(found)


def sharing(cells: Cells, out: Path) -> None:
    """How often each server gave a request to a worker when another had fewer."""

    names = {c["variant"]: c["label"] for c in cells}
    colors = [COLOR[key] for key in SERVERS]
    body = legend(20, 70, [names[key] for key in SERVERS], colors)
    groups = [
        "Computing, 50% load",
        "Computing, 75% load",
        "Waiting, 50% load",
        "Waiting, 75% load",
    ]
    print("SHARING front mix load | busier worker %, chance %, sharing; busiest %; p50/p90/p99")

    for position, (front, heading) in enumerate(
        (("", "Nothing in front, percent"), ("nginx-unix-keepalive", "Behind nginx, percent"))
    ):
        values = []

        for mix in ("computes", "waits"):
            for load in (0.5, 0.75):
                row = [
                    pick(cells, variant=key, front=front, mix=mix, utilization=load)
                    for key in SERVERS
                ]
                values.append([100 * served(c, "placement", "misplaced") for c in row])
                print(
                    f"{front or 'none'} {mix} {load} | "
                    + " | ".join(
                        f"{100 * served(c, 'placement', 'misplaced'):.1f},"
                        f" {100 * served(c, 'placement', 'by_chance'):.0f},"
                        f" {served(c, 'placement', 'sharing'):.2f};"
                        f" {100 * served(c, 'busiest_share'):.0f};"
                        f" {served(c, 'quick', 'p50'):.1f}/{served(c, 'quick', 'p90'):.1f}"
                        f"/{served(c, 'quick', 'p99'):.0f}"
                        for c in row
                    )
                )

        body += bar_panel(62, 112 + position * 250, 860, 170, groups, colors, values, 100, heading)

    title = "Requests given to a worker when another had fewer in progress"
    subtitle = f"4 worker processes each; visits arriving at random moments. {NOTE}"
    (out / "sharing.svg").write_text(document(960, 580, title, subtitle, body, LOWER))


def workers(cells: Cells) -> None:
    """Each server's peak with 1 to 4 worker processes, for the pages' tables."""

    print("WORKERS path | rps with 1 to 4 workers, times one | " + ", ".join(SERVERS))

    for path in ("/hello", "/cpu?ms=5", "/wait?ms=30&cpu=3"):
        rows = [
            [pick(cells, variant=key, path=path, processes=n) for n in (1, 2, 3, 4)]
            for key in SERVERS
        ]
        print(
            f"{path} | "
            + " | ".join(
                " ".join(peak(c) for c in row) + f" x{row[-1]['rps'] / row[0]['rps']:.2f}"
                for row in rows
            )
        )


def counted_panel(
    x0: float,
    y0: float,
    width: float,
    height: float,
    groups: list[str],
    counts: tuple[int, ...],
    bars: list[list[tuple[float, float, str]]],
    high: float,
    heading: str,
    unit: str = "",
    cap: tuple[float, str] | None = None,
) -> list[str]:
    """Grouped bars for a count that rises within each group: (value, edge's part, label) each.

    The count is under each bar and the group under those, and a dashed
    line marks the most there could be, where there is a `cap`.
    """

    def sy(value: float) -> float:
        return y0 + height - value / high * height

    out = [text(x0, y0 - 14, heading, 12, INK, weight="600")]
    group_width = width / len(groups)
    bar = 27.0

    for tick in range(int(high) + 1):
        out.append(
            f'<line x1="{x0}" x2="{x0 + width}" y1="{sy(tick):.1f}" y2="{sy(tick):.1f}" '
            f'stroke="{GRID}"/>'
        )
        out.append(text(x0 - 6, sy(tick) + 4, f"{tick}{unit}", 11, MUTED, "end"))

    for g, group in enumerate(groups):
        left = x0 + g * group_width + (group_width - len(counts) * (bar + 3)) / 2
        middle = x0 + (g + 0.5) * group_width
        out.append(text(middle, y0 + height + 33, group, 12, INK, "middle"))

        for n, count in enumerate(counts):
            value, edge, label = bars[g][n]
            x, bottom = left + n * (bar + 3), y0 + height
            top = sy(value)

            if edge:
                out.append(
                    f'<rect x="{x:.1f}" y="{sy(edge):.1f}" width="{bar}" '
                    f'height="{bottom - sy(edge):.1f}" fill="{EDGE}"/>'
                )
                bottom = sy(edge) - 1.5

            out.append(
                f'<path d="M{x:.1f},{bottom:.1f} V{top + 4:.1f} Q{x:.1f},{top:.1f} '
                f"{x + 4:.1f},{top:.1f} H{x + bar - 4:.1f} Q{x + bar:.1f},{top:.1f} "
                f'{x + bar:.1f},{top + 4:.1f} V{bottom:.1f} Z" fill="{WORKER}"/>'
            )
            out.append(text(x + bar / 2, y0 + height + 15, str(count), 11, MUTED, "middle"))

            # Under a cap there may be no room above a bar for its label.

            if cap:
                out.append(text(x + bar / 2, top + 14, label, 10, SURFACE, "middle", "600"))
            else:
                out.append(text(x + bar / 2, top - 4, label, 10, INK, "middle"))

    if cap:
        most, name = cap
        out.append(
            f'<line x1="{x0}" x2="{x0 + width}" y1="{sy(most):.1f}" y2="{sy(most):.1f}" '
            f'stroke="{INK}" stroke-width="1.5" stroke-dasharray="6 4"/>'
        )
        out.append(text(x0 + width, sy(most) - 5, name, 11, INK, "end", "600"))

    return out


def processors(said: str) -> int:
    """How many CPUs a list as taskset takes one names."""

    ranges = (part.partition("-") for part in said.split(","))
    return sum(int(last or first) - int(first) + 1 for first, _, last in ranges)


def held_back(cell: dict[str, Any]) -> bool:
    """Whether the load generator, and not the server, was the limit of a peak.

    It was when it used 95% or more of its CPUs, or 85% or more while the
    server had a whole CPU of its own to spare. Its use alone does not say: a
    server can fill its CPUs as the generator nearly does.

    A uvicorn worker does everything on one thread, so with no proxy CPUs
    past one for each worker are not to spare, whatever the generator does.
    """

    share = client(cell) / processors(cell["load_cpus"])
    given = processors(cell["server_cpus"])

    if cell["server"] == "uvicorn" and not cell["front"]:
        given = min(given, cell["processes"])

    return share >= 0.95 or (share >= 0.85 and given - used(cell) >= 1)


def peak(cell: dict[str, Any]) -> str:
    """The most requests a second, with an asterisk where the load generator held it back."""

    return f"{cell['rps']:.0f}{'*' if held_back(cell) else ''}"


def used(cell: dict[str, Any], part: str = "") -> float:
    """The cores a server kept busy, or one part of it did."""

    each = cell["cpu_ms_by_part"].get(part, 0.0) if part else cell["cpu_ms_per_request"]
    return float(cell["rps"] * each / 1000)


def rate_label(rps: float) -> str:
    return f"{rps / 1000:.0f}k" if rps >= 9950 else f"{rps / 1000:.1f}k"


def capped(cells: Cells, given: Cells, out: Path) -> None:
    """The cores each server used as it was given more workers, and then more cores."""

    names = {c["variant"]: c["label"] for c in cells}
    groups = [names[key] for key in SERVERS]
    counts = (1, 2, 3, 4)
    print("CAPPED workers | rps, cores used, of which the edge | " + ", ".join(SERVERS))
    rows = [
        [pick(cells, variant=key, path="/hello", processes=n) for n in counts] for key in SERVERS
    ]

    for n, row in zip(counts, zip(*rows, strict=True), strict=True):
        print(
            f"{n} | " + " | ".join(f"{peak(c)}, {used(c):.2f}, {used(c, 'edge'):.2f}" for c in row)
        )

    body = legend(20, 70, ["Worker processes", "Muru's edge"], [WORKER, EDGE])
    body += counted_panel(
        62,
        118,
        880,
        150,
        groups,
        counts,
        [[(used(c), used(c, "edge"), f"{used(c):.1f}") for c in row] for row in rows],
        5,
        "Cores used, by the number of workers",
        cap=(5, "5 cores available"),
    )
    body += counted_panel(
        62,
        352,
        880,
        150,
        groups,
        counts,
        [[(c["rps"] / row[0]["rps"], 0, rate_label(c["rps"])) for c in row] for row in rows],
        4,
        "Requests a second compared with 1 worker, by the number of workers. Higher is better",
        unit="x",
    )
    title = "Cores used and requests answered at the peak, as workers are added"
    subtitle = f"A 14 byte response. {NOTE}"
    (out / "workers-cores.svg").write_text(document(960, 555, title, subtitle, body, ""))

    counts = (3, 4, 5, 6)
    print("CORES kind cores | rps, cores used, client's CPUs | " + ", ".join(SERVERS))
    body = []

    for position, (kind, heading) in enumerate(
        (("hello", "A 14 byte response"), ("computes", "5 ms of Python"))
    ):
        rows = [[pick(given, variant=key, kind=kind, cores=n) for n in counts] for key in SERVERS]

        for n, row in zip(counts, zip(*rows, strict=True), strict=True):
            print(
                f"{kind} {n} | "
                + " | ".join(f"{peak(c)}, {used(c):.2f}, {client(c):.2f}" for c in row)
            )

        bars = [
            [
                (
                    c["rps"] / row[0]["rps"],
                    0.0,
                    rate_label(c["rps"]) if kind == "hello" else f"{c['rps']:.0f}",
                )
                for c in row
            ]
            for row in rows
        ]
        body += counted_panel(
            62,
            90 + position * 215,
            880,
            130,
            groups,
            counts,
            bars,
            2.2,
            f"{heading}: requests a second compared with 3 cores, by the number of cores",
            unit="x",
        )

    title = "Peak requests a second from 4 workers, as the server is given more cores"
    (out / "cores-peak.svg").write_text(document(960, 485, title, NOTE, body, HIGHER))


def client(cell: dict[str, Any]) -> float:
    """The CPUs the load generator kept busy, counting a hardware thread as one."""

    busy = statistics.median(float(run["client_cpu_s"]) for run in cell["runs"])
    return busy / float(cell["seconds"])


def loops(cells: Cells) -> None:
    """Muru's ASGI workers on asyncio and on uvloop."""

    print("LOOPS path load | asyncio, uvloop: rps, mean ms, cpu ms")

    for path, load in (
        ("/hello", "peak"),
        ("/hello", "idle"),
        ("/cpu?ms=1", "peak"),
        ("/wait?ms=30&cpu=3", "peak"),
    ):
        row = [pick(cells, path=path, load=load, loop=loop) for loop in ("asyncio", "uvloop")]
        print(
            f"{path} {load} | "
            + " | ".join(
                f"{c['rps']:.0f}, {c['mean_ms']:.3f}, {c['cpu_ms_per_request']:.3f}" for c in row
            )
        )


def pool(cells: Cells, out: Path) -> None:
    keys = [
        "muru-wsgi",
        "muru-asgi",
        "muru-asgi-c8",
        "gunicorn",
        "uvicorn",
        "granian-wsgi",
        "granian-asgi",
    ]
    names = {c["variant"]: c["label"] for c in cells}
    colors = [COLOR[key] for key in keys]
    body = legend(20, 70, [names[key] for key in keys], colors)
    headings = {
        "even": "Every request blocks for 20 ms",
        "uneven": "98 in 100 block for 10 ms, 2 in 100 for 500 ms",
    }
    loads = (0.5, 0.75, 0.9)
    print("POOL mix load rate | p50 / p90 / p95 for " + ", ".join(keys))

    for position, (mix, heading) in enumerate(headings.items()):
        rows = [[pick(cells, variant=k, mix=mix, utilization=load) for k in keys] for load in loads]
        values = [[c["p90_ms"] for c in row] for row in rows]
        labels = [f"{round(load * 100)}% load" for load in loads]
        body += bar_panel(62, 112 + position * 250, 860, 170, labels, colors, values, 200, heading)

        for load, row in zip(loads, rows, strict=True):
            shown = " | ".join(
                f"{c['p50_ms']:.0f} / {c['p90_ms']:.0f} / {c['p95_ms']:.0f}" for c in row
            )
            print(mix, load, round(row[0]["rate"]), shown)

    title = "p90 response time for a blocking handler on a pool of threads, ms"
    subtitle = (
        "4 processes of 8 threads each, every server at the same request rates;"
        f" bars over 200 ms are cut off and labeled. {NOTE}"
    )
    (out / "sync-pool-p90.svg").write_text(document(960, 580, title, subtitle, body, LOWER))


def reconnected(cell: dict[str, Any]) -> str:
    """The share of a load's requests that needed a new connection, the server having closed it."""

    again = sum(run.get("reconnected", 0) for run in cell["runs"])
    return (
        f" new connection for {again / sum(run['ok'] for run in cell['runs']):.0%}" if again else ""
    )


def accept(cells: Cells) -> None:
    """gunicorn and uvicorn on the pool loads, as they come and with connections spread."""

    print("ACCEPT mix load: p90 by server; connections held by each process")

    for mix in ("even", "uneven"):
        for load in (0.5, 0.75, 0.9):
            row = [c for c in cells if c["mix"] == mix and c["utilization"] == load]
            shown = [
                f"{c['label']}{' behind ' + c['front'] if c['front'] else ''} {c['p90_ms']:.0f}"
                f" {c.get('connections_per_process', '')}{reconnected(c)}"
                for c in row
            ]
            print(mix, load, " | ".join(shown))


def proxy(
    hello: Cells, uneven: Cells, fronts: dict[str, Cells], visits: dict[str, Cells], out: Path
) -> None:
    """Every server with nothing in front and behind nginx: hello world and uneven costs."""

    arranged = {"": hello, **fronts}
    sent = {"": uneven, **visits}
    colors = [color for _, color in FRONTS.values()]
    labels = {c["variant"]: c["label"] for c in hello}
    groups = [labels[key] for key in SERVERS]

    def cell(front: str, key: str, **axes: Any) -> dict[str, Any]:
        return pick(arranged[front], variant=key, **axes)

    for load, name, scale in (
        ("back to back", "mean_ms", 1),
        ("idle", "mean_ms", 1),
        ("peak", "rps", 1),
        ("peak", "cpu_ms_per_request", 1),
    ):
        print(f"PROXY hello {load} {name} | " + ", ".join(SERVERS))

        for front, (title, _) in FRONTS.items():
            row = [cell(front, key, load=load)[name] * scale for key in SERVERS]
            print(f"{title} | " + " | ".join(f"{value:.3f}" for value in row))

    def visited(front: str, key: str, share: float) -> dict[str, Any]:
        return pick(sent[front], variant=key, mix="uneven", utilization=share, visit=2)

    for share in (0.5, 0.75):
        print(f"PROXY uneven {share} p50/p90/p99 cpu runs' p90")

        for front, (title, _) in FRONTS.items():
            print(f"{title} | {shown_with_runs([visited(front, key, share) for key in SERVERS])}")

    legend_names = [title for title, _ in FRONTS.values()]
    body = legend(20, 70, legend_names[:3], colors[:3])
    body += legend(20, 90, legend_names[3:], colors[3:])
    values = [[cell(front, key, load="peak")["rps"] / 1000 for front in FRONTS] for key in SERVERS]
    body += bar_panel(
        62, 130, 860, 200, groups, colors, values, 200, "Thousands of requests a second"
    )
    title = "Peak requests a second for a 14 byte response, with and without nginx in front"
    subtitle = f"64 connections; nginx counted on the servers' CPUs. {NOTE}"
    (out / "proxy-peak.svg").write_text(document(960, 375, title, subtitle, body, HIGHER))

    body = legend(20, 70, legend_names[:3], colors[:3])
    body += legend(20, 90, legend_names[3:], colors[3:])
    values = [[visited(front, key, 0.5)["p90_ms"] for front in FRONTS] for key in SERVERS]
    body += bar_panel(62, 130, 860, 200, groups, colors, values, 100, "Milliseconds")
    title = "p90 response time when 2 requests in 100 are slow, with and without nginx"
    subtitle = f"At 50% load; bars over 100 ms are cut off at the top and labeled. {NOTE}"
    (out / "proxy-uneven-p90.svg").write_text(document(960, 375, title, subtitle, body, LOWER))


def resumed(cell: dict[str, Any]) -> float:
    """The share of a TLS cell's handshakes that resumed an earlier session, in percent."""

    visits = sum(run["visits"] for run in cell["runs"])
    return float(100 * sum(run["resumed"] for run in cell["runs"]) / visits)


def tls(plain: Cells, plain_behind: Cells, alone: Cells, behind: Cells, out: Path) -> None:
    """What TLS costs each server with nothing in front of it, and behind nginx."""

    names = {c["variant"]: c["label"] for c in plain}
    keys = [key for key in SERVERS if key in names]
    drawn: list[list[float]] = [[] for _ in keys]
    peaks: dict[str, Cells] = {}

    for where, kept, cells in (
        ("no proxy", plain, alone),
        ("behind nginx", plain_behind, behind),
    ):
        print(
            f"TLS hello, {where}: peak rps, cpu ms, cores used, client's CPUs | " + ", ".join(keys)
        )
        rows = {
            "plain, kept open": [pick(kept, variant=key, load="peak") for key in keys],
            "TLS, kept open": [
                pick(cells, variant=f"{key}+tls", path="/hello", reuse=True) for key in keys
            ],
            "plain, connection a request": [
                pick(cells, variant=key, path="/hello", reuse=False) for key in keys
            ],
            "TLS, connection a request": [
                pick(cells, variant=f"{key}+tls", path="/hello", reuse=False) for key in keys
            ],
        }

        for title, row in rows.items():
            print(
                f"{title} | "
                + " | ".join(
                    f"{peak(c)}, {c['cpu_ms_per_request']:.3f}, {used(c):.1f}"
                    f" of {processors(c['server_cpus'])}, {client(c):.1f}"
                    f" of {processors(c['load_cpus'])}"
                    for c in row
                )
            )

        for title, row in rows.items():
            peaks[f"{where}, {title}"] = row

        for position in range(len(keys)):
            for title in ("plain, connection a request", "TLS, connection a request"):
                drawn[position].append(rows[title][position]["cpu_ms_per_request"])

        print(f"TLS uneven, {where}: load, visit | p50/p90/p99 cpu runs' p90; connect; resumed")

        for load, visit in ((0.5, 2), (0.75, 2), (0.75, 1), (0.75, 6)):
            row = [
                c
                for key in keys
                for c in cells
                if c["variant"] == f"{key}+tls"
                and c.get("utilization") == load
                and c["visit"] == visit
            ]

            if row:
                print(load, visit, shown_with_runs(row))
                print(
                    "   connection and handshake p50/p90, resumed: "
                    + " | ".join(
                        f"{c['connect_p50_ms']:.2f}/{c['connect_p90_ms']:.2f} {resumed(c):.0f}%"
                        for c in row
                    )
                )

    shades = ["#9fc5f3", "#257de0", "#f9bd9c", "#f47230"]
    series = ["No proxy, no TLS", "No proxy, TLS", "Behind nginx, no TLS", "Behind nginx, TLS"]
    body = legend(20, 70, series, shades)
    body += bar_panel(
        62, 112, 860, 190, [names[key] for key in keys], shades, drawn, 1.6, "Milliseconds"
    )
    title = "CPU time for a request on a connection of its own, without and with TLS"
    subtitle = f"A 14 byte response; nginx's CPU is counted with the server's. {NOTE}"
    (out / "tls-cpu.svg").write_text(document(960, 345, title, subtitle, body, LOWER))

    # From the figure a benchmark usually gives to the one a deployment sees.

    setups = {
        "No TLS, connections kept open": peaks["no proxy, plain, kept open"],
        "No TLS, new connections": peaks["no proxy, plain, connection a request"],
        "nginx, no TLS, new connections": peaks["behind nginx, plain, connection a request"],
        "Server's TLS, new connections": peaks["no proxy, TLS, connection a request"],
        "nginx's TLS, new connections": peaks["behind nginx, TLS, connection a request"],
    }
    colors = [COLOR[key] for key in keys]
    body = legend(20, 70, [names[key] for key in keys], colors)
    body += bar_panel(
        62,
        112,
        880,
        220,
        list(setups),
        colors,
        [[c["rps"] / 1000 for c in row] for row in setups.values()],
        200,
        "Thousands of requests a second. * The load generator was the limit",
        [[held_back(c) for c in row] for row in setups.values()],
    )
    title = (
        "Peak requests a second for a 14 byte response, from the headline setup to a deployed one"
    )
    subtitle = f"A new connection is made for each request, except in the first group. {NOTE}"
    (out / "tls-peak.svg").write_text(document(960, 375, title, subtitle, body, HIGHER))


def keys(cells: Cells) -> None:
    """The CPU of a request on a new HTTPS connection, by the type of the certificate's key."""

    print("KEYS type, handshake | cpu ms; connection and handshake p50 ms; resumed")
    servers = list(dict.fromkeys(c["label"] for c in cells))

    for certificate in dict.fromkeys(c["certificate"] for c in cells):
        for resume in (False, True):
            row = [
                pick(cells, label=label, certificate=certificate, resume=resume)
                for label in servers
            ]
            print(
                f"{certificate}, {'resumed' if resume else 'full'} | "
                + " | ".join(
                    f"{c['label']} {c['cpu_ms_per_request']:.3f}; {c['connect_p50_ms']:.2f};"
                    f" {resumed(c):.0f}%"
                    for c in row
                )
            )


def site(cells: Cells, server: str, pooled: bool = False, **axes: Any) -> dict[str, Any]:
    """A server's cell of the sites scenario, as its documentation has it deployed.

    `pooled` gives the other arrangement of a server that is behind nginx,
    where nginx keeps its connections to it open.
    """

    front = f"nginx-unix-{'keepalive' if pooled else 'close'}"

    if server not in ("gunicorn", "uvicorn"):
        front = ""

    return pick(cells, variant=f"{server}+tls", front=front, **axes)


def sites(cells: Cells, alone: Cells, behind: Cells, out: Path) -> None:
    """Every server with TLS as it would be deployed: gunicorn and uvicorn behind nginx."""

    kinds = {
        "a 14 byte response, connections kept open": {"path": "/hello", "reuse": True},
        "a 14 byte response, new connections": {"path": "/hello", "reuse": False},
        "5 ms of Python, new connections": {"path": "/cpu?ms=5", "reuse": False},
        "3 ms of Python in 30 ms, new connections": {
            "path": "/wait?ms=30&cpu=3",
            "reuse": False,
        },
    }
    print(
        "SITES workers, load | peak rps, cpu ms, cores used, client's CPUs | " + ", ".join(SERVERS)
    )

    for processes in (1, 4):
        for title, axes in kinds.items():
            for pooled in (False, True):
                row = [
                    site(cells, key, pooled, processes=processes, utilization=None, **axes)
                    for key in SERVERS
                ]
                print(
                    f"{processes}, {title}{', nginx keeps connections open' if pooled else ''} | "
                    + " | ".join(
                        f"{peak(c)}, {c['cpu_ms_per_request']:.3f}, {used(c):.1f}, {client(c):.1f}"
                        for c in row
                    )
                )

    # How nginx, or Muru's edge, and the server's workers shared the cores.

    print("SITES cores used with 4 workers | nginx or the edge, workers | " + ", ".join(SERVERS))

    for title, axes in kinds.items():
        for pooled in (False, True):
            row = [
                site(cells, key, pooled, processes=4, utilization=None, **axes) for key in SERVERS
            ]
            print(
                f"{title}{', nginx keeps connections open' if pooled else ''} | "
                + " | ".join(
                    f"{used(c, 'proxy') + used(c, 'edge'):.1f}, {used(c, 'worker'):.1f}"
                    for c in row
                )
            )

    # What each was sent as visits is with tls, but for a connection to the
    # server for each request.

    print("SITES visits | p50/p90/p99 cpu runs' p90 | " + ", ".join(SERVERS))

    for load in (0.5, 0.75):
        row = [
            pick(alone, variant=f"{key}+tls", utilization=load, visit=2)
            if key not in ("gunicorn", "uvicorn")
            else site(cells, key, utilization=load)
            for key in SERVERS
        ]
        print(load, shown_with_runs(row))
        row = [
            pick(behind, variant=f"{key}+tls", utilization=load, visit=2)
            for key in ("gunicorn", "uvicorn")
        ]
        print(load, "nginx keeps connections open", shown_with_runs(row))

    # Both of nginx's arrangements are drawn, since which one its default is
    # depends on its version.

    groups = [
        (label, key, pooled)
        for label, key, pooled in (
            ("Muru WSGI", "muru-wsgi", False),
            ("Granian WSGI", "granian-wsgi", False),
            ("gunicorn, per request", "gunicorn", False),
            ("gunicorn, kept open", "gunicorn", True),
            ("Muru ASGI", "muru-asgi", False),
            ("Granian ASGI", "granian-asgi", False),
            ("uvicorn, per request", "uvicorn", False),
            ("uvicorn, kept open", "uvicorn", True),
        )
    ]
    shades = ["#9fc5f3", "#257de0"]
    body = legend(20, 88, ["1 worker", "4 workers"], shades)
    panels = (
        ("/hello", True, 1000, 200, "A 14 byte response, clients keep connections open, thousands"),
        ("/hello", False, 1000, 16, "A 14 byte response, a client connection each, thousands"),
        ("/cpu?ms=5", False, 1, 800, "5 ms of Python, a client connection each"),
    )

    for position, (path, reuse, scale, high, heading) in enumerate(panels):
        shown = [
            [site(cells, key, pooled, path=path, reuse=reuse, processes=n) for n in (1, 4)]
            for _, key, pooled in groups
        ]
        body += bar_panel(
            62,
            136 + position * 205,
            1000,
            125,
            [label for label, _, _ in groups],
            shades,
            [[c["rps"] / scale for c in row] for row in shown],
            high,
            heading,
            [[held_back(c) for c in row] for row in shown],
        )

    title = "Peak requests a second over HTTPS, each server as it would be deployed"
    subtitle = (
        "gunicorn and uvicorn are behind nginx, which connects to them for each request, or keeps "
        "its connections open."
    )
    body.append(
        text(
            20,
            62,
            f"The server and nginx had 5 cores. * The load generator was the limit. {NOTE}",
            12,
            MUTED,
        )
    )
    (out / "sites-peak.svg").write_text(document(1080, 710, title, subtitle, body, HIGHER))


def idle(cells: Cells) -> None:
    """The same visits with connections closed at once, and left open for a while."""

    print("IDLE variant seconds | p50/p90/p99 cpu runs' p90 | connections by process, waiting")

    for cell in cells:
        held = cell.get("while_idle", {})
        print(
            f"{versioned('', cell).strip()} {cell['idle']:g} {shown_with_runs([cell])}"
            f" | {held.get('connections_per_process')} {held.get('waiting_to_be_accepted')}"
        )


WAYS = {
    ("/cpu", "/cpu"): "on the event loop",
    ("/thread", "/thread"): "through to_thread",
    ("/cpu", "/thread"): "only the slow ones through to_thread",
}


def way(cell: dict[str, Any], slow: str) -> str:
    """The server of a cell and where it runs the quick and the slow requests."""

    if cell["interface"] == "wsgi":
        return str(cell["label"])

    paths = (cell["path"].split("?")[0], slow.removeprefix("/slow").split("?")[0])
    return f"{cell['label']}, {WAYS[paths]}"


def figure(ms: float | None) -> str:
    """A time in ms, or a dash where nothing was answered."""

    return "-" if ms is None else f"{ms:.1f}"


def unanswered(run: dict[str, Any]) -> int:
    """The requests that failed, but for those oha had under way when its time was up."""

    return sum(count for error, count in run["errors"].items() if "deadline" not in error)


def slowest(cells: Cells) -> None:
    """Quick requests to a worker that always has one slow request to run."""

    print("SLOWEST ms of the slow one, server | quick p50 / p90 / p99 ms, runs' p50 | slow ones")

    for cell in sorted(cells, key=lambda cell: -cell["slow_ms"]):
        runs = ", ".join(
            figure(run["p50_ms"]) + (f" and {unanswered(run)} failed" if unanswered(run) else "")
            for run in cell["runs"]
        )
        ran = cell["slow_requests"]
        how = "new connections" if cell["visit"] else "kept open"
        print(
            f"{cell['slow_ms']}, {how}, {way(cell, cell['beside'])} |"
            f" {' / '.join(figure(cell[name]) for name in ('p50_ms', 'p90_ms', 'p99_ms'))} ({runs})"
            f" | {ran['answered']}, p50 {ran['p50_ms']:.0f} ms"
        )


def groups(cells: Cells) -> None:
    """Slow requests in the same workers as the quick ones, and in a worker group of their own."""

    print("GROUPS | quick p50 / p90 / p99 ms, starts' p90 | slow p50 / p90 ms, starts' p90")

    for cell in cells:
        runs = [
            ", ".join(f"{run['served'][kind]['p90']:.1f}" for run in cell["runs"])
            for kind in ("quick", "slow")
        ]
        quick = [served(cell, "quick", name) for name in ("p50", "p90", "p99")]
        slow = [served(cell, "slow", name) for name in ("p50", "p90")]
        print(
            f"{cell['slow']['share']:g} of {cell['slow']['path'].split('=')[1]} ms,"
            f" {way(cell, cell['slow']['path'])} | "
            + " / ".join(f"{found:.1f}" for found in quick)
            + f" ({runs[0]}) | "
            + " / ".join(f"{found:.0f}" for found in slow)
            + f" ({runs[1]})"
        )


# The ways of serving CPU views beside long-lived streams, each with the
# color it has on the mixed charts.

ARRANGED = {
    "muru-wsgi-handoff": ("Muru WSGI, streams handed to ASGI", "#257de0"),
    "muru-asgi-thread": ("Muru ASGI, CPU through to_thread", "#f47230"),
    "muru-asgi-handoff": ("Muru ASGI, CPU handed to WSGI", "#00b894"),
    "granian-asgi-thread": ("Granian ASGI, CPU through to_thread", "#6a4ce2"),
    "muru-wsgi-handoff-group": ("Muru WSGI, streams in a worker group", "#f2a600"),
}


def mixed(load: Cells, limit: Cells, concurrency: Cells, capacity: Cells, out: Path) -> None:
    """CPU views beside event streams, the streams' places limited, concurrency and capacity."""

    keys = list(ARRANGED)
    colors = [color for _, color in ARRANGED.values()]
    loads = (0.0, 0.5, 0.75, 0.9)

    print("MIXED cpu p50 / p90 / p99, 0 streams -> 2000 streams | " + ", ".join(keys))

    for share in loads[1:]:
        row = []

        for key in keys:
            alone = pick(load, variant=key, held=0, utilization=share)
            beside = pick(load, variant=key, held=2000, utilization=share)
            row.append(
                f"{alone['p50_ms']:.1f}/{alone['p90_ms']:.0f}/{alone['p99_ms']:.0f}"
                f" -> {beside['p50_ms']:.1f}/{beside['p90_ms']:.0f}/{beside['p99_ms']:.0f}"
                f" (runs {[round(run['p90_ms']) for run in beside['runs']]})"
            )

        print(f"{share:.0%} | " + " | ".join(row))

    print("MIXED stream lateness p50 / p99 ms with 2000 streams | " + ", ".join(keys))

    for share in loads:
        found = [pick(load, variant=key, held=2000, utilization=share)["lateness"] for key in keys]
        print(
            f"{share:.0%} | "
            + " | ".join(f"{seen['p50_ms']:.1f} / {seen['p99_ms']:.1f}" for seen in found)
        )

    values = [
        [
            pick(load, variant=key, held=2000, utilization=share)["lateness"]["p99_ms"]
            for key in keys
        ]
        for share in loads
    ]
    groups = ["No CPU load"] + [f"{round(share * 100)}% CPU load" for share in loads[1:]]
    body = legend(20, 70, [name for name, _ in list(ARRANGED.values())[:3]], colors[:3])
    body += legend(20, 90, [name for name, _ in list(ARRANGED.values())[3:]], colors[3:])
    body += bar_panel(62, 130, 860, 200, groups, colors, values, 320, "Milliseconds")
    title = "How late events reach 2,000 open streams, p99, as CPU views load the workers"
    subtitle = f"One event a second on each stream; the middle of three starts. {NOTE}"
    (out / "mixed-stream-lateness.svg").write_text(document(960, 375, title, subtitle, body, LOWER))

    print("MIXED limit: streams opened, CPU requests sent / answered 200 / other")

    for cell in limit:
        runs = cell["runs"]
        statuses: dict[str, int] = {}

        for run in runs:
            for status, count in run["statuses"].items():
                statuses[status] = statuses.get(status, 0) + count

        sent = sum(run["responses"] for run in runs) + sum(
            sum(run["errors"].values()) for run in runs
        )
        p90 = "-" if cell["p90_ms"] is None else f"{cell['p90_ms']:.1f}"
        print(
            f"{versioned(cell['variant'], cell)} c={cell['concurrency']} {cell['held']} streams:"
            f" {cell['streams']['opened']} opened {cell['streams']['statuses']},"
            f" cpu {round(cell['rps'])}/s p90 {p90} statuses {statuses}"
            f" errors {[run['errors'] for run in runs]} of {sent}"
        )

    settings = [8, 16, 32, 64, 128, 256, 1000]
    print("MIXED concurrency: rps served of sent, p50 / p90 / p99, queue p95, loop p95")

    for mix in ("even", "uneven"):
        top = pick(concurrency, part="concurrency", mix=mix, utilization=1.0)
        print(f"{mix} capacity {top['rps']:.0f}")

        for share in (0.5, 0.9, 1.2):
            for setting in settings:
                cell = pick(
                    concurrency, variant=f"muru-asgi-io-c{setting}", mix=mix, utilization=share
                )
                phases = cell["muru"]
                print(
                    f"{mix} {share:.0%} c={setting}: {cell['rps']:.0f} of {cell['rate']:.0f},"
                    f" {cell['p50_ms']:.0f} / {cell['p90_ms']:.0f} / {cell['p99_ms']:.0f},"
                    f" queue {phases.get('queue', {}).get('p95_ms', 0):.0f}"
                    f" loop {phases.get('loop', {}).get('p95_ms', 0):.0f}"
                )

    values = [
        [
            100
            * pick(concurrency, variant=f"muru-asgi-io-c{setting}", mix=mix, utilization=0.9)["rps"]
            / pick(concurrency, variant=f"muru-asgi-io-c{setting}", mix=mix, utilization=0.9)[
                "rate"
            ]
            for mix in ("even", "uneven")
        ]
        for setting in settings
    ]
    shades = ["#257de0", "#f47230"]
    body = legend(20, 70, ["Every request 1 ms of CPU", "2 in 100 burn 50 ms more"], shades)
    groups = [f"concurrency {setting}" for setting in settings]
    body += bar_panel(
        62, 110, 860, 200, groups, shades, values, 100, "Percent of the requests sent"
    )
    title = "Requests served at 90% of capacity, for a view that awaits 50 ms, by concurrency"
    subtitle = f"4 ASGI worker processes; concurrency is each worker's. {NOTE}"
    (out / "concurrency-served.svg").write_text(document(960, 355, title, subtitle, body, HIGHER))

    print("MIXED capacity: streams, every, opened, lateness p50/p99, cpu, edge and worker MB, fds")

    for cell in capacity:
        late, used, idle = cell["lateness"], cell["footprint"], cell["idle"]
        opened = cell["streams"]["opened"]
        edge = used["edge"]["rss_mb"] - idle["edge"]["rss_mb"]
        worker = used["worker"]["rss_mb"] - idle["worker"]["rss_mb"]
        print(
            f"{cell['held']} every {cell['every']:g}s: {opened} opened"
            f" {cell['streams']['statuses']}, late {late['p50_ms']:.1f}/{late['p99_ms']:.1f},"
            f" cpu {cell['cpu_share']:.2f}, edge {used['edge']['rss_mb']:.0f} MB"
            f" ({edge * 1024 / opened:.0f} KB a stream, {used['edge']['fds']} fds),"
            f" workers {used['worker']['rss_mb']:.0f} MB ({worker * 1024 / opened:.0f} KB a stream,"
            f" {used['worker']['fds']} fds)"
        )


def time_panel(
    x0: float,
    y0: float,
    width: float,
    height: float,
    series: list[tuple[str, list[float]]],
    high: float,
    over: tuple[int, int],
    heading: str,
) -> list[str]:
    """Lines of a figure for each second, with the seconds of the overload shaded."""

    seconds = max(len(values) for _, values in series)

    def sx(second: float) -> float:
        return x0 + second / seconds * width

    def sy(value: float) -> float:
        return y0 + height - min(value, high) / high * height

    out = [text(x0, y0 - 14, heading, 12, INK, weight="600")]
    out.append(
        f'<rect x="{sx(over[0]):.1f}" y="{y0}" width="{sx(over[1]) - sx(over[0]):.1f}" '
        f'height="{height}" fill="#f3f3f3"/>'
    )
    out.append(text(sx(over[0]) + 6, y0 + 15, "150% of capacity sent", 11, MUTED))

    for step in range(5):
        tick = high * step / 4
        out.append(
            f'<line x1="{x0}" x2="{x0 + width}" y1="{sy(tick):.1f}" y2="{sy(tick):.1f}" '
            f'stroke="{GRID}"/>'
        )
        out.append(text(x0 - 6, sy(tick) + 4, f"{tick:g}", 11, MUTED, "end"))

    for second in range(0, seconds + 1, 10):
        out.append(text(sx(second), y0 + height + 16, f"{second} s", 11, MUTED, "middle"))

    for color, values in series:
        points = " ".join(f"{sx(i + 0.5):.1f},{sy(v):.1f}" for i, v in enumerate(values))
        out.append(
            f'<polyline points="{points}" fill="none" stroke="{color}" stroke-width="2" '
            f'stroke-linejoin="round"/>'
        )

    return out


def each_second(cell: dict[str, Any]) -> list[float]:
    """The requests answered 200 in each second of an overload, the median of the runs."""

    length = min(len(run["series"]) for run in cell["runs"])
    return [
        statistics.median(run["series"][second]["answered"] for run in cell["runs"])
        for second in range(length)
    ]


def overload(cells: Cells, bursts: Cells, out: Path) -> None:
    """What each server did with half as much again as it can serve, and with a burst."""

    def middle(cell: dict[str, Any], *names: str) -> float:
        found = []

        for one in cell["runs"]:
            value: Any = one

            for name in names:
                value = value[name] if name in value else 0

            found.append(float(value))

        return statistics.median(found)

    print("OVERLOAD: answered a second, share of the requests by outcome, p50 / p95 / p99 s,")
    print("    seconds until as before, seconds with none answered, run for nobody, peak MB")

    for clients in ("wait", "leave"):
        for cell in (c for c in cells if c["clients"] == clients):
            sent = middle(cell, "during", "sent")
            outcomes = sorted({name for one in cell["runs"] for name in one["during"]["outcomes"]})
            shares = {
                name: f"{middle(cell, 'during', 'outcomes', name) / sent:.0%}" for name in outcomes
            }
            times = [middle(cell, "during", "times_ms", p) / 1000 for p in ("p50", "p95", "p99")]
            memory = statistics.median(
                sum(one["rss_peak_by_role_mb"].values()) for one in cell["runs"]
            )
            none = sum(1 for answered in each_second(cell) if answered < 5)
            print(
                f"{clients} {versioned(cell['variant'], cell)}: {cell['answered_a_second']:.0f} of"
                f" {cell['capacity'] * 1.5:.0f}, {shares}, "
                + " / ".join(f"{taken:.2f}" for taken in times)
                + f", {cell['recovered_s']:.0f} s, {none} s,"
                f" {cell['ran_for_nobody'] / cell['ran']:.0%}, {memory:.0f} MB"
            )

    print("BURST variant path: served of 500, 1000, 1500, 2000 and 4000, last answer s")

    for variant, path in dict.fromkeys((c["variant"], c["path"]) for c in bursts):
        row = [c for c in bursts if (c["variant"], c["path"]) == (variant, path)]
        name = versioned(variant, {"server": "", **row[0]})
        print(f"{name} {path}: " + ", ".join(f"{c['served']:.0f} {c['last_s']:.2f}" for c in row))

    panels = {
        "WSGI": [("muru-wsgi-serve", "muru-wsgi"), ("gunicorn",) * 2, ("granian-wsgi",) * 2],
        "ASGI": [
            ("muru-asgi-serve", "muru-asgi"),
            ("muru-asgi-c8", "muru-asgi-c8"),
            ("uvicorn",) * 2,
            ("granian-asgi",) * 2,
        ],
    }
    names = {
        "muru-wsgi": "Muru WSGI",
        "gunicorn": "gunicorn",
        "granian-wsgi": "Granian WSGI",
        "muru-asgi": "Muru ASGI",
        "muru-asgi-c8": "Muru ASGI, concurrency 8",
        "uvicorn": "uvicorn",
        "granian-asgi": "Granian ASGI",
    }
    body: list[str] = []

    for index, (interface, shown) in enumerate(panels.items()):
        top = 118 + index * 268
        colors = [COLOR[color] for _, color in shown]
        labels = [
            versioned(names[color], pick(cells, variant=variant, clients="leave"))
            for variant, color in shown
        ]
        body += legend(62, top - 40, labels, colors)
        body += time_panel(
            62,
            top,
            870,
            170,
            [
                (COLOR[color], each_second(pick(cells, variant=variant, clients="leave")))
                for variant, color in shown
            ],
            1000,
            (10, 25),
            interface,
        )

    title = (
        "Requests answered each second through an overload, when clients give up after 2 seconds"
    )
    (out / "overload-answered.svg").write_text(
        document(960, 590, title, f"4 worker processes. {NOTE}", body, HIGHER)
    )


def main() -> int:
    """Draw every chart from one run's results and print the figures beside them."""

    if len(sys.argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2

    source = Path(sys.argv[1])
    out = Path(sys.argv[2]) if len(sys.argv) > 2 else Path("docs/images/performance")

    def load(name: str) -> Cells:
        cells: Cells = json.loads((source / f"{name}.json").read_text())
        return cells

    modes(load("hello"), load("share"))
    hello(production(load("hello")))
    share(production(load("share")), out)
    rates(production(load("rates")), production(load("hello")), out)
    uneven(production(load("uneven")), out)
    sharing(production(load("sharing")), out)
    workers(production(load("workers")))
    capped(production(load("workers")), production(load("cores")), out)
    loops(load("loops"))
    pool(production(load("pool")), out)
    accept(load("accept"))
    fronts = {front: production(load(f"proxy-{front}")) for front in FRONTS if front}
    visits = {front: production(load(f"proxy-visits-{front}")) for front in FRONTS if front}
    proxy(production(load("hello")), production(load("uneven")), fronts, visits, out)
    tls(
        production(load("hello")),
        fronts["nginx-unix-keepalive"],
        secure(load("tls-none")),
        secure(load("tls-nginx-unix-keepalive")),
        out,
    )
    sites(
        secure(load("sites")),
        secure(load("tls-none")),
        secure(load("tls-nginx-unix-keepalive")),
        out,
    )
    idle(production(load("idle")))

    # Kept since these scenarios were added: an earlier run has none.

    for name, shown in {"keys": keys, "slowest": slowest, "groups": groups}.items():
        if (source / f"{name}.json").is_file():
            shown(load(name))

    mixed(
        load("mixed-load"),
        load("mixed-limit"),
        load("mixed-concurrency"),
        load("mixed-capacity"),
        out,
    )
    overload(load("overload"), load("burst"), out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
