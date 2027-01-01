"""The measurements behind the documentation's Overload page.

    overload  each server at 70 percent of capacity, then at 150 percent for
              15 seconds, then at 70 percent again until it has recovered,
              from clients that wait for their answer and from clients that
              close their connection after 2 seconds. Beside the six servers
              as they come: Muru with the daemon's limit on the requests that
              wait, and Muru ASGI with fewer places in its workers; and
              uvicorn with a limit on what a process takes
    burst     that many requests at the same moment to a server that is
              otherwise idle, for Muru with the limit of serve and with the
              daemon's, and for gunicorn and Granian

A request computes for 5 ms and waits for 15, as a view that queries a
database does, on workers of 4 threads, so that a worker's threads and its
CPU are used up at much the same rate. Requests come from the client in
held/ (overload.rs), each on a connection of its own, evenly spaced. The
application notes when each began and ended, so that work done for clients
that had left is known.

Muru runs under `muructl serve`. It takes the options run.py does.
"""

from __future__ import annotations

import bisect
import csv
import json
import os
import re
import statistics
import subprocess
import sys
import threading
import time
from collections import Counter
from contextlib import suppress
from dataclasses import replace
from pathlib import Path
from typing import Any

import run
from run import HERE, OPTIONS, Running, Variant, cell

Cells = list[dict[str, Any]]
OVERLOAD = HERE / "held" / "target" / "release" / "overload"
RAN = Path("/tmp/muru-bench-ran.txt")
SENT = Path("/tmp/muru-bench-overload.csv")
PATH = "/wait?ms=20&cpu=5"

# The seconds of each phase, and the share of capacity sent in it.

PHASES = ((0.7, 10), (1.5, 15), (0.7, 40))
PATIENCE = {"wait": 60.0, "leave": 2.0}
BURSTS = (500, 1000, 1500, 2000, 4000)
Request = tuple[float, float, str]


def capacities(logs: Path) -> dict[str, float]:
    """What the first server of each interface answers at most, from an earlier run."""

    return {c["interface"]: c["capacity"] for c in run.results_of(logs, "overload")}


def tested() -> list[Variant]:
    """The six servers as they come, then those with a setting for overload."""

    plain = [run.as_mode(variant, "serve") for variant in run.variants(4)]
    wsgi, asgi, uvicorn = plain[0], plain[3], plain[4]
    return [
        *plain,
        replace(wsgi, key="muru-wsgi-2500", label="Muru WSGI, limit 2500", max_queued=2500),
        replace(asgi, key="muru-asgi-c8", label="Muru ASGI, concurrency 8", concurrency=8),
        replace(
            uvicorn, key="uvicorn-100", label="uvicorn, limit 100 a process", limit_concurrency=100
        ),
    ]


class Memory(threading.Thread):
    """The resident memory of a server's processes by role, in MB, twice a second."""

    def __init__(self, server: Running) -> None:
        super().__init__(daemon=True)
        self.server = server
        self.roles: dict[int, str] = {}
        self.samples: list[tuple[float, dict[str, float]]] = []
        self.done = threading.Event()

        for pid in server.descendants():
            with suppress(OSError):
                command = Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ").decode()
                self.roles[pid] = run.role(server.variant, command)

    def run(self) -> None:
        # What looks at the server stays off its CPUs.

        if OPTIONS["load_cpus"]:
            os.sched_setaffinity(0, cpus(OPTIONS["load_cpus"]))

        while not self.done.wait(0.5):
            now: dict[str, float] = {}

            for pid, role in self.roles.items():
                with suppress(OSError):
                    status = Path(f"/proc/{pid}/status").read_text()
                    resident = re.search(r"VmRSS:\s+(\d+)", status)
                    now[role] = now.get(role, 0.0) + (
                        int(resident.group(1)) / 1024 if resident else 0.0
                    )

            self.samples.append((time.time(), now))


def cpus(said: str) -> set[int]:
    """The CPUs a list as taskset takes one names."""

    found: set[int] = set()

    for part in said.split(","):
        first, _, last = part.partition("-")
        found |= set(range(int(first), int(last or first) + 1))

    return found


def percentile(values: list[float], share: float) -> float | None:
    """That percentile of the values, or none of no values."""

    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(share * len(ordered)))] if ordered else None


def times(values: list[float]) -> dict[str, float | None]:
    """The percentiles the pages give, in milliseconds."""

    named = {"p50": 0.5, "p90": 0.9, "p95": 0.95, "p99": 0.99, "max": 1.0}
    found = {name: percentile(values, share) for name, share in named.items()}
    return {name: value and value * 1000 for name, value in found.items()}


def send(arguments: list[str]) -> list[Request]:
    """Run the client; when each request was due and ended, in seconds, and its outcome."""

    command = [str(OVERLOAD), "--port", str(run.PORT), "--records", str(SENT), *arguments]
    subprocess.run(run.pinned(OPTIONS["load_cpus"], command), check=True)

    with SENT.open() as lines:
        return [
            (int(row["due"]) / 1e9, int(row["ended"]) / 1e9, row["outcome"])
            for row in csv.DictReader(lines)
        ]


def handled() -> tuple[dict[int, float], dict[int, float]]:
    """When the application began and ended each request, by its number."""

    began: dict[int, float] = {}
    ended: dict[int, float] = {}

    for line in RAN.read_text().splitlines():
        event, number, at = line.split()

        if number.isdigit():
            (began if event == "b" else ended)[int(number)] = int(at) / 1e9

    return began, ended


def recovery(requests: list[Request], end: float, usual: float) -> float | None:
    """The seconds after the overload until requests were served as before it.

    That is the first moment from which every second's requests were all
    answered 200, with a p95 of no more than twice what it was before the
    overload. None when that did not come.
    """

    seconds: dict[int, list[Request]] = {}

    for request in requests:
        if request[0] >= end:
            seconds.setdefault(int(request[0] - end), []).append(request)

    found: float | None = None

    for second in sorted(seconds, reverse=True):
        took = [ended - due for due, ended, outcome in seconds[second] if outcome == "200"]
        late = percentile(took, 0.95)

        if len(took) < len(seconds[second]) or late is None or late > 2 * usual:
            break

        found = float(second)

    return found


def through(server: Running, rate: float, patience: float) -> dict[str, Any]:
    """Send one overload and say what became of its requests."""

    RAN.unlink(missing_ok=True)
    RAN.touch()
    phases = [(share, 3 if OPTIONS["quick"] else seconds) for share, seconds in PHASES]
    said = ",".join(f"{rate * share:.2f}x{seconds}" for share, seconds in phases)
    memory = Memory(server)
    memory.start()
    before, cpu_before = run.processes(), server.descendants()
    began_at = time.monotonic()
    requests = send(["--path", PATH, "--phases", said, "--patience", f"{patience:g}"])

    # What was given up may go on running in the server.

    size = -1

    while size != RAN.stat().st_size:
        size = RAN.stat().st_size
        time.sleep(1)

    memory.done.set()
    memory.join()
    disturbed = run.disturbances(
        before, run.processes(), set(server.descendants()), time.monotonic() - began_at
    )
    cpu_after = server.descendants()
    began, ended = handled()
    start = requests[0][0]
    over, end = start + phases[0][1], start + phases[0][1] + phases[1][1]
    length = phases[1][1]

    # A client's requests are those due in a phase; what a server answers a
    # second is what ended in it.

    def due(first: float, last: float) -> list[tuple[int, Request]]:
        return [(n, request) for n, request in enumerate(requests) if first <= request[0] < last]

    def summed(chosen: list[tuple[int, Request]]) -> dict[str, Any]:
        return {
            "sent": len(chosen),
            "outcomes": dict(Counter(outcome for _, (_, _, outcome) in chosen)),
            "times_ms": times([e - d for _, (d, e, outcome) in chosen if outcome == "200"]),
            "refused_ms": times([e - d for _, (d, e, outcome) in chosen if outcome == "503"]),
        }

    served = sorted(e for _, e, outcome in requests if outcome == "200")
    usual = percentile([e - d for _, (d, e, o) in due(start + 1, over) if o == "200"], 0.95) or 0
    gone = {n: e for n, (_, e, outcome) in enumerate(requests) if outcome not in ("200", "503")}

    def between(first: float, last: float) -> int:
        return bisect.bisect_left(served, last) - bisect.bisect_left(served, first)

    seconds = int(requests[-1][0] - start) + 1
    series = []

    for second in range(seconds):
        chosen = due(start + second, start + second + 1)
        rss = [now for at, now in memory.samples if second <= at - start < second + 1]
        series.append(
            {
                "second": second,
                "answered": between(start + second, start + second + 1),
                **summed(chosen),
                "rss_mb": rss[-1] if rss else None,
            }
        )

    totals = [(sum(now.values()), now) for at, now in memory.samples if at < over]
    peaks = [(sum(now.values()), now) for _, now in memory.samples]
    return {
        "phases": said,
        "before": summed(due(start + 1, over)),
        "during": summed(due(over, end)),
        "after": summed(due(end, requests[-1][0] + 1)),
        "answered_a_second": between(over, end) / length,
        "recovered_s": recovery(requests, end, usual),
        "ran": len(began),
        "began_after_left": sum(1 for n, at in began.items() if n in gone and at > gone[n]),
        "ran_for_nobody": sum(1 for n in began if n in gone),
        "ended": len(ended),
        "last_ran_s": max(began.values(), default=end) - end,
        "rss_before_mb": totals[-1][1] if totals else None,
        "rss_peak_mb": max(peaks, key=lambda pair: pair[0])[1] if peaks else None,
        "rss_peak_by_role_mb": {
            role: max(now.get(role, 0.0) for _, now in peaks)
            for role in {role for _, now in peaks for role in now}
        },
        "cpu_s": sum(spent - cpu_before.get(pid, 0.0) for pid, spent in cpu_after.items()),
        "disturbed": disturbed,
        "series": series,
    }


def median(runs: list[dict[str, Any]], name: str) -> float | None:
    """The median of a figure over the runs that have it."""

    seen = [found[name] for found in runs if found[name] is not None]
    return statistics.median(seen) if seen else None


def overload(logs: Path) -> Cells:
    """Every server through the same overload, from clients that wait and that leave."""

    servers = tested()
    os.environ["PAGES_RAN"] = str(RAN)
    RAN.touch()
    capacity: dict[str, float] = {}
    peaks: dict[str, float] = {}

    # Every server of an interface is sent what Muru answers at most, so a
    # run without Muru takes that from an earlier one.

    if "muru" not in OPTIONS["servers"].split(","):
        capacity = capacities(logs)

    for variant in run.chosen(servers[:6]):
        with Running(variant, logs) as server:
            found = cell(server, PATH, 32, 0, 10, 2, part="capacity", utilization=1.0)
            peaks[variant.key] = found["rps"]
            capacity.setdefault(variant.interface, found["rps"])

    results: Cells = []
    cells: dict[tuple[str, str], dict[str, Any]] = {}

    # The starts go round the servers in turn, so that a slow spell falls on
    # them all.

    for repeat in range(1 if OPTIONS["quick"] else 3):
        for variant in run.chosen(servers):
            for clients, patience in PATIENCE.items():
                rate = capacity[variant.interface]

                with Running(variant, logs) as server:
                    found = through(server, rate, patience)

                key = (variant.key, clients)

                if key not in cells:
                    cells[key] = {
                        "variant": variant.key,
                        "label": variant.label,
                        "server": variant.server,
                        "version": run.version(variant.server, variant.python),
                        "interface": variant.interface,
                        "clients": clients,
                        "patience": patience,
                        "path": PATH,
                        "capacity": rate,
                        "own_peak": peaks.get(variant.key),
                        "command": run.command_line(variant),
                        "runs": [],
                    }
                    results.append(cells[key])

                cells[key]["runs"].append(found)
                during = found["during"]
                peak = found["rss_peak_mb"] or {}
                print(
                    f"  {repeat} {variant.key:<20} {clients:<5} answered"
                    f" {found['answered_a_second']:>5.0f}/s of {rate * PHASES[1][0]:.0f}"
                    f" {during['outcomes']} p50 {during['times_ms']['p50']}"
                    f" p99 {during['times_ms']['p99']} recovered {found['recovered_s']}"
                    f" for nobody {found['ran_for_nobody']}/{found['ran']}"
                    f" rss { ({role: round(mb) for role, mb in peak.items()}) }"
                    f"{'  DISTURBED ' + str(found['disturbed']) if found['disturbed'] else ''}",
                    flush=True,
                )
                (logs / "overload-so-far.json").write_text(json.dumps(results) + "\n")

    for found in results:
        for name in ("answered_a_second", "recovered_s", "ran_for_nobody", "ran", "last_ran_s"):
            found[name] = median(found["runs"], name)

    return results


def burst(logs: Path) -> Cells:
    """Requests that all come at the same moment, to a server with nothing else to do."""

    plain = tested()
    servers = [plain[0], plain[6], plain[1], plain[2], plain[3]]
    os.environ.pop("PAGES_RAN", None)
    results: Cells = []

    for variant in run.chosen(servers):
        with Running(variant, logs):
            for path in ("/hello", "/cpu?ms=1", PATH):
                for count in BURSTS:
                    runs: list[dict[str, Any]] = []

                    for _ in range(1 if OPTIONS["quick"] else 3):
                        requests = send(["--path", path, "--burst", str(count), "--patience", "30"])
                        first = min(due for due, _, _ in requests)
                        good = [e - d for d, e, outcome in requests if outcome == "200"]
                        runs.append(
                            {
                                "outcomes": dict(Counter(outcome for _, _, outcome in requests)),
                                "times_ms": times(good),
                                "last_s": max(e for _, e, _ in requests) - first,
                            }
                        )
                        time.sleep(1)

                    results.append(
                        {
                            "variant": variant.key,
                            "label": variant.label,
                            "server": variant.server,
                            "version": run.version(variant.server, variant.python),
                            "path": path,
                            "count": count,
                            "served": statistics.median(r["outcomes"].get("200", 0) for r in runs),
                            "last_s": statistics.median(r["last_s"] for r in runs),
                            "runs": runs,
                        }
                    )
                    print(
                        f"  {variant.key:<20} {path:<18} {count:>5} at once: served"
                        f" {results[-1]['served']:.0f} last {results[-1]['last_s']:.2f} s"
                        f" {[r['outcomes'] for r in runs][:2]}",
                        flush=True,
                    )

    return results


if __name__ == "__main__":
    run.SCENARIOS.clear()
    run.SCENARIOS.update({"overload": overload, "burst": burst})
    sys.exit(run.main())
