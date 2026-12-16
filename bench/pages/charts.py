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


def shown_with_runs(row: Cells) -> str:
    """Each cell's percentiles and CPU a request, with the 90th percentile of every run."""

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
                pick(cells, variant=m, mix="uneven", utilisation=load, visit=2)["p90_ms"]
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
            120,
            interface.upper(),
        )

        for mix in ("even", "uneven"):
            for load in (0.5, 0.75):
                row = [pick(cells, variant=m, mix=mix, utilisation=load, visit=2) for m in members]
                print(mix, load, interface, round(row[0]["rate"]), shown_with_runs(row))

        for visit in (1, 2, 6, 0):
            row = [
                pick(cells, variant=m, mix="uneven", utilisation=0.75, visit=visit) for m in members
            ]
            print("requests a visit", visit or "kept open", interface, shown_with_runs(row))

    title = "90th percentile response time when 2 requests in 100 are slow, ms"
    subtitle = f"Every request 1 ms of Python, 2% of them 50 ms more; 4 processes each. {NOTE}"
    (out / "uneven-p90.svg").write_text(document(900, 345, title, subtitle, body))

    values = [
        [
            pick(cells, variant=key, mix="uneven", utilisation=0.75, visit=visit)["p90_ms"]
            for visit in (2, 0)
        ]
        for key in SERVERS
    ]
    shades = ["#257de0", "#f47230"]
    body = legend(
        20, 70, ["2 requests a connection", "256 connections kept open for the run"], shades
    )
    body += bar_panel(
        62, 112, 800, 190, [names[key] for key in SERVERS], shades, values, 160, "Milliseconds"
    )
    title = "90th percentile response time when 2 requests in 100 are slow, by how clients connect"
    subtitle = f"The same requests at the same rate, at 75% load. {NOTE}"
    (out / "connections-p90.svg").write_text(document(900, 345, title, subtitle, body))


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
        body += bar_panel(62, 112 + position * 250, 860, 170, labels, colors, values, 200, heading)

        for load, row in zip(loads, rows, strict=True):
            shown = " | ".join(
                f"{c['p50_ms']:.0f} / {c['p90_ms']:.0f} / {c['p95_ms']:.0f}" for c in row
            )
            print(mix, load, round(row[0]["rate"]), shown)

    title = "90th percentile response time for a blocking handler on a pool of threads, ms"
    subtitle = (
        "4 processes of 8 threads each, every server at the same request rates;"
        f" bars over 200 ms are cut off and labelled. {NOTE}"
    )
    (out / "sync-pool-p90.svg").write_text(document(960, 580, title, subtitle, body))


def accept(cells: Cells) -> None:
    """gunicorn and uvicorn on the pool loads, as they come and with connections spread."""

    print("ACCEPT mix load: p90 by server; connections held by each process")

    for mix in ("even", "uneven"):
        for load in (0.5, 0.75, 0.9):
            row = [c for c in cells if c["mix"] == mix and c["utilisation"] == load]
            shown = [f"{c['label']} {c['p90_ms']:.0f} {c['connections_per_process']}" for c in row]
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
        return pick(sent[front], variant=key, mix="uneven", utilisation=share, visit=2)

    for share in (0.5, 0.75):
        print(f"PROXY uneven {share} p50/p90/p99 cpu runs' p90")

        for front, (title, _) in FRONTS.items():
            print(f"{title} | {shown_with_runs([visited(front, key, share) for key in SERVERS])}")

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
    values = [[visited(front, key, 0.5)["p90_ms"] for front in FRONTS] for key in SERVERS]
    body += bar_panel(62, 130, 860, 200, groups, colors, values, 100, "Milliseconds")
    title = "90th percentile response time when 2 requests in 100 are slow, with and without nginx"
    subtitle = f"At 50% load; bars over 100 ms are cut off at the top and labelled. {NOTE}"
    (out / "proxy-uneven-p90.svg").write_text(document(960, 375, title, subtitle, body))


def resumed(cell: dict[str, Any]) -> float:
    """The share of a TLS cell's handshakes that resumed an earlier session, in percent."""

    visits = sum(run["visits"] for run in cell["runs"])
    return float(100 * sum(run["resumed"] for run in cell["runs"]) / visits)


def tls(plain: Cells, plain_behind: Cells, alone: Cells, behind: Cells, out: Path) -> None:
    """What TLS costs each server with nothing in front of it, and behind nginx."""

    names = {c["variant"]: c["label"] for c in plain}
    keys = [key for key in SERVERS if key in names]
    drawn: list[list[float]] = [[] for _ in keys]
    peaks: dict[str, list[float]] = {}

    for where, kept, cells in (
        ("no proxy", plain, alone),
        ("behind nginx", plain_behind, behind),
    ):
        print(f"TLS hello, {where}: peak rps, cpu ms | " + ", ".join(keys))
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
                + " | ".join(f"{c['rps']:.0f}, {c['cpu_ms_per_request']:.3f}" for c in row)
            )

        for title, row in rows.items():
            peaks[f"{where}, {title}"] = [c["rps"] / 1000 for c in row]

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
                and c.get("utilisation") == load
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
        62, 112, 860, 190, [names[key] for key in keys], shades, drawn, 0.8, "Milliseconds"
    )
    title = "CPU time for a request on a connection of its own, without and with TLS"
    subtitle = f"A 14 byte response; nginx's CPU is counted with the server's. {NOTE}"
    (out / "tls-cpu.svg").write_text(document(960, 345, title, subtitle, body))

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
        list(setups.values()),
        300,
        "Thousands of requests a second",
    )
    title = (
        "Peak requests a second for a 14 byte response, from the headline setup to a deployed one"
    )
    subtitle = f"A new connection is made for each request, except in the first group. {NOTE}"
    (out / "tls-peak.svg").write_text(document(960, 375, title, subtitle, body))


def idle(cells: Cells) -> None:
    """The same visits with connections closed at once, and left open for a while."""

    print("IDLE variant seconds | p50/p90/p99 cpu runs' p90 | connections by process, waiting")

    for cell in cells:
        held = cell.get("while_idle", {})
        print(
            f"{cell['idle']:g} {shown_with_runs([cell])}"
            f" | {held.get('connections_per_process')} {held.get('waiting_to_be_accepted')}"
        )


# The ways of serving CPU views beside long-lived streams, each with the
# colour it has on the mixed charts.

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
            alone = pick(load, variant=key, held=0, utilisation=share)
            beside = pick(load, variant=key, held=2000, utilisation=share)
            row.append(
                f"{alone['p50_ms']:.1f}/{alone['p90_ms']:.0f}/{alone['p99_ms']:.0f}"
                f" -> {beside['p50_ms']:.1f}/{beside['p90_ms']:.0f}/{beside['p99_ms']:.0f}"
                f" (runs {[round(run['p90_ms']) for run in beside['runs']]})"
            )

        print(f"{share:.0%} | " + " | ".join(row))

    print("MIXED stream lateness p50 / p99 ms with 2000 streams | " + ", ".join(keys))

    for share in loads:
        found = [pick(load, variant=key, held=2000, utilisation=share)["lateness"] for key in keys]
        print(
            f"{share:.0%} | "
            + " | ".join(f"{seen['p50_ms']:.1f} / {seen['p99_ms']:.1f}" for seen in found)
        )

    values = [
        [
            pick(load, variant=key, held=2000, utilisation=share)["lateness"]["p99_ms"]
            for key in keys
        ]
        for share in loads
    ]
    groups = ["No CPU load"] + [f"{round(share * 100)}% CPU load" for share in loads[1:]]
    body = legend(20, 70, [name for name, _ in list(ARRANGED.values())[:3]], colors[:3])
    body += legend(20, 90, [name for name, _ in list(ARRANGED.values())[3:]], colors[3:])
    body += bar_panel(62, 130, 860, 200, groups, colors, values, 400, "Milliseconds")
    title = (
        "How late events reach 2,000 open streams, 99th percentile, as CPU views load the workers"
    )
    subtitle = f"One event a second on each stream; the middle of three starts. {NOTE}"
    (out / "mixed-stream-lateness.svg").write_text(document(960, 375, title, subtitle, body))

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
            f"{cell['variant']} c={cell['concurrency']} {cell['held']} streams:"
            f" {cell['streams']['opened']} opened {cell['streams']['statuses']},"
            f" cpu {round(cell['rps'])}/s p90 {p90} statuses {statuses}"
            f" errors {[run['errors'] for run in runs]} of {sent}"
        )

    settings = [8, 16, 32, 64, 128, 256, 1000]
    print("MIXED concurrency: rps served of sent, p50 / p90 / p99, queue p95, loop p95")

    for mix in ("even", "uneven"):
        top = pick(concurrency, part="concurrency", mix=mix, utilisation=1.0)
        print(f"{mix} capacity {top['rps']:.0f}")

        for share in (0.5, 0.9, 1.2):
            for setting in settings:
                cell = pick(
                    concurrency, variant=f"muru-asgi-io-c{setting}", mix=mix, utilisation=share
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
            * pick(concurrency, variant=f"muru-asgi-io-c{setting}", mix=mix, utilisation=0.9)["rps"]
            / pick(concurrency, variant=f"muru-asgi-io-c{setting}", mix=mix, utilisation=0.9)[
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
    (out / "concurrency-served.svg").write_text(document(960, 355, title, subtitle, body))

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
    idle(production(load("idle")))

    # The mixed scenario's results are from a run of their own.

    if (source / "mixed-load.json").exists():
        mixed(
            load("mixed-load"),
            load("mixed-limit"),
            load("mixed-concurrency"),
            load("mixed-capacity"),
            out,
        )

    return 0


if __name__ == "__main__":
    sys.exit(main())
