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
import sys
from pathlib import Path
from typing import Any

INK, MUTED, GRID, SURFACE = "#191919", "#666666", "#e6e6e6", "#ffffff"
FONT = 'font-family="system-ui, -apple-system, Segoe UI, Helvetica, Arial, sans-serif"'

# A server keeps its colour on every chart.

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
# colour it has on the proxy charts.

FRONTS = {
    "": ("No proxy", "#257de0"),
    "nginx-unix-keepalive": ("nginx, Unix socket, keepalive", "#f47230"),
    "nginx-unix-close": ("nginx, Unix socket, connection per request", "#00b894"),
    "nginx-tcp-keepalive": ("nginx, TCP, keepalive", "#f2a600"),
    "nginx-tcp-close": ("nginx, TCP, connection per request", "#ee7fac"),
}
SERVERS = ["muru-wsgi", "gunicorn", "granian-wsgi", "muru-asgi", "uvicorn", "granian-asgi"]
NOTE = "Linux VM, servers on 6 CPUs, load generator on 2."
Cells = list[dict[str, Any]]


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


def document(width: int, height: int, title: str, subtitle: str, body: list[str]) -> str:
    """The SVG document: a white card with a title and a line under it."""

    return "\n".join(
        [
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
            f'width="{width}" height="{height}" {FONT} role="img" aria-label="{title}">',
            f'<rect width="{width}" height="{height}" rx="8" fill="{SURFACE}" stroke="{GRID}"/>',
            text(20, 28, title, 14, INK, weight="600"),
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
    """Lines over categories on a log scale, every point labelled: (colour, values) each."""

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
) -> list[str]:
    """Grouped bars from zero, a bar a colour in each group, every bar labelled."""

    def sy(value: float) -> float:
        return y0 + height - value / high * height

    out = [text(x0, y0 - 8, heading, 12, INK, weight="600")]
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
            out.append(text(x + bar / 2, top - 4, short(value), 10, INK, "middle"))

    return out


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

        b2b, idle, peak = (
            pick(cells, variant=key, load=load) for load in ("back to back", "idle", "peak")
        )
        mine = f"{own(b2b):.3f}, {own(idle):.3f}" if "muru" in b2b else "-"
        print(
            f"{key} | {b2b['mean_ms']:.3f}, {idle['mean_ms']:.2f} | {peak['rps']:.0f} | "
            f"{b2b['cpu_ms_per_request']:.3f}, {peak['cpu_ms_per_request']:.3f} | {mine}"
        )


def modes(hello: Cells, share: Cells) -> None:
    """Muru under muructl run, muructl serve and the daemon, side by side."""

    print("MODES variant | b2b mean | idle mean | peak rps | cpu b2b, peak | own at 0 ms, 50%")

    for interface in ("wsgi", "asgi"):
        for mode in MODES:
            key = f"muru-{interface}" + ("" if mode == "run" else f"-{mode}")
            b2b, idle, peak = (
                pick(hello, variant=key, load=load) for load in ("back to back", "idle", "peak")
            )
            empty = pick(share, variant=key, cpu_ms=0, utilisation=0.5)
            print(
                f"{key} | {b2b['mean_ms']:.3f} | {idle['mean_ms']:.2f} | {peak['rps']:.0f} | "
                f"{b2b['cpu_ms_per_request']:.3f}, {peak['cpu_ms_per_request']:.3f} | "
                f"{own(empty):.3f} ({100 * own(empty) / empty['mean_ms']:.0f}%)"
            )

    print("MODES share interface cpu | run, serve, daemon: own ms at 50%")

    for interface in ("wsgi", "asgi"):
        for ms in (0, 1, 5, 20):
            shown = []

            for mode in MODES:
                key = f"muru-{interface}" + ("" if mode == "run" else f"-{mode}")
                cell = pick(share, variant=key, cpu_ms=ms, utilisation=0.5)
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
                cell = pick(cells, interface=interface, cpu_ms=ms, utilisation=load)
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

        half = [pick(cells, interface=interface, cpu_ms=ms, utilisation=0.5) for ms in cpus]
        series.append((COLOR[f"muru-{interface}"], [100 * own(c) / c["mean_ms"] for c in half]))

    body = legend(20, 70, ["WSGI", "ASGI"], [COLOR["muru-wsgi"], COLOR["muru-asgi"]])
    body += line_panel(
        62, 100, 420, 200, [str(c) for c in cpus], series, 0.1, 100, "handler CPU, ms"
    )
    title = "Muru's own time as a percentage of the response time"
    (out / "muru-share.svg").write_text(
        document(520, 360, title, f"At 50% of capacity. Log scale. {NOTE}", body)
    )


def uneven(cells: Cells, out: Path) -> None:
    groups = {
        "wsgi": ["muru-wsgi", "gunicorn", "granian-wsgi"],
        "asgi": ["muru-asgi", "uvicorn", "granian-asgi"],
    }
    names = {c["variant"]: c["label"] for c in cells}
    keys = [key for key in COLOR if key in names]
    body = legend(20, 70, [names[key] for key in keys], [COLOR[key] for key in keys])
    print("UNEVEN mix load interface rate | variant: p50/p90/p99 connections")

    for position, (interface, members) in enumerate(groups.items()):
        values = [
            [pick(cells, variant=m, mix="uneven", utilisation=load)["p90_ms"] for m in members]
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
            120,
            interface.upper(),
        )

        for mix in ("even", "uneven"):
            for load in (0.5, 0.75):
                row = [pick(cells, variant=m, mix=mix, utilisation=load) for m in members]
                shown = " | ".join(
                    f"{c['variant']}: {c['p50_ms']:.1f}/{c['p90_ms']:.1f}/{c['p99_ms']:.1f} "
                    f"{c.get('connections_per_process', '')}"
                    for c in row
                )
                print(mix, load, interface, round(row[0]["rate"]), shown)

    title = "90th percentile response time when 2 requests in 100 are slow, ms"
    subtitle = f"Every request 1 ms of Python, 2% of them 50 ms more; 4 processes each. {NOTE}"
    (out / "uneven-p90.svg").write_text(document(900, 345, title, subtitle, body))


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
        rows = [[pick(cells, variant=k, mix=mix, utilisation=load) for k in keys] for load in loads]
        values = [[c["p90_ms"] for c in row] for row in rows]
        labels = [f"{round(load * 100)}% load" for load in loads]
        body += bar_panel(62, 112 + position * 250, 860, 170, labels, colors, values, 400, heading)

        for load, row in zip(loads, rows, strict=True):
            shown = " | ".join(
                f"{c['p50_ms']:.0f} / {c['p90_ms']:.0f} / {c['p95_ms']:.0f}" for c in row
            )
            spread = [c.get("connections_per_process") for c in row if c["server"] != "muru"]
            print(mix, load, round(row[0]["rate"]), shown, spread)

    title = "90th percentile response time for a blocking handler on a pool of threads, ms"
    subtitle = f"4 processes of 8 threads each, every server at the same request rates. {NOTE}"
    (out / "sync-pool-p90.svg").write_text(document(960, 580, title, subtitle, body))


def proxy(hello: Cells, uneven: Cells, fronts: dict[str, Cells], out: Path) -> None:
    """Every server with nothing in front and behind nginx: hello world and uneven costs."""

    arranged = {"": hello + uneven, **fronts}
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

    for mix in ("even", "uneven"):
        for load in (0.5, 0.75):
            print(f"PROXY {mix} {load} p50/p90/p99 | " + ", ".join(SERVERS))

            for front, (title, _) in FRONTS.items():
                row = [cell(front, key, mix=mix, utilisation=load) for key in SERVERS]
                shown = " | ".join(
                    f"{c['p50_ms']:.1f}/{c['p90_ms']:.1f}/{c['p99_ms']:.1f}"
                    + ("" if c["valid"] else " INVALID")
                    for c in row
                )
                print(f"{title} | {shown}")

    legend_names = [title for title, _ in FRONTS.values()]
    body = legend(20, 70, legend_names[:3], colors[:3])
    body += legend(20, 90, legend_names[3:], colors[3:])
    values = [[cell(front, key, load="peak")["rps"] / 1000 for front in FRONTS] for key in SERVERS]
    body += bar_panel(
        62, 130, 860, 200, groups, colors, values, 300, "Thousands of requests a second"
    )
    title = "Peak requests a second for a 14 byte response, with and without nginx in front"
    subtitle = f"64 connections; nginx counted on the servers' CPUs. {NOTE}"
    (out / "proxy-peak.svg").write_text(document(960, 375, title, subtitle, body))

    body = legend(20, 70, legend_names[:3], colors[:3])
    body += legend(20, 90, legend_names[3:], colors[3:])
    values = [
        [cell(front, key, mix="uneven", utilisation=0.5)["p90_ms"] for front in FRONTS]
        for key in SERVERS
    ]
    body += bar_panel(62, 130, 860, 200, groups, colors, values, 100, "Milliseconds")
    title = "90th percentile response time when 2 requests in 100 are slow, with and without nginx"
    subtitle = f"At 50% load; bars over 100 ms are cut off at the top and labelled. {NOTE}"
    (out / "proxy-uneven-p90.svg").write_text(document(960, 375, title, subtitle, body))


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
    uneven(production(load("uneven")), out)
    pool(production(load("pool")), out)
    fronts = {front: production(load(f"proxy-{front}")) for front in FRONTS if front}
    proxy(production(load("hello")), production(load("uneven")), fronts, out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
