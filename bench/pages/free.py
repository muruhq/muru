"""The measurements behind the documentation's Free threading page.

Each runs on the build with the GIL, the interpreter this script runs on,
and on the free-threaded one that PAGES_FREE_PYTHON names, whose
environment has the same packages:

    thread    one process of one thread at its peak: a small response, a
              plain loop, making objects, JSON, and a Django page
    split     16 threads as 1, 2, 4 and 8 processes: the peak of handlers
              that compute, wait and do both, then each at the same rates
    shared    one free-threaded process of 1, 2, 4 and 6 threads, whose
              requests compute, read objects of their own, read shared
              ones, share a lock, or render the Django page
    locks     16 threads split four ways, whose requests hold a lock that
              the threads of a process share for 0, 0.1, 1 or 5 ms: of 10 ms
              of computing, and of 3 ms of computing and 7 of waiting; and
              one that waits with the lock held. The peak of each, then
              their times at rates that every split can serve
    memory    the Django page at its peak for each split, and the memory
              the processes hold after it
    cost      the uneven mix as visits, 4 processes of 4 threads and 1 of 16
    asgi      one ASGI worker and four, computing on the event loop and
              through asyncio.to_thread
    streams   CPU views beside 2,000 event streams (run.py's mixed)
    servers   Muru and Granian, WSGI and ASGI: the peak, the uneven mix and
              memory

Every figure is the median of three starts of the server, since one start
can run the same Python much slower than the next. The starts go round the
servers in turn, so that a slow spell falls on them all. It takes the
options run.py does; `just vm-bench-free-threading` sets the VM up for it.
"""

from __future__ import annotations

import json
import os
import re
import statistics
import subprocess
import sys
import time
from collections.abc import Callable
from dataclasses import replace
from pathlib import Path
from typing import Any

import run
from run import MIXES, OPTIONS, VISIT, Running, Variant, cell

Cells = list[dict[str, Any]]
FREE = os.environ.get("PAGES_FREE_PYTHON", "")
BUILDS = {"gil": sys.executable, "free": FREE}
SPLITS = ((1, 16), (2, 8), (4, 4), (8, 2))


def on(build: str, variant: Variant) -> Variant:
    """The variant on one of the two builds."""

    return replace(variant, key=f"{variant.key}-{build}", python=BUILDS[build])


def wsgi(processes: int, threads: int, entry: str = "free_app:wsgi") -> Variant:
    """Muru serving WSGI under the daemon, with that many processes and threads."""

    return Variant(
        f"muru-wsgi-{processes}x{threads}",
        f"{processes} x {threads}",
        "muru",
        "wsgi",
        threads,
        mode="daemon",
        entry=entry,
        processes=processes,
    )


def memory(server: Running) -> dict[str, float]:
    """Memory the server's processes hold, in MB, a page they share counted once.

    The proportional set size divides each shared page among the processes
    that have it, so the sum over a server's processes is what it holds.
    """

    held = {"edge": 0.0, "python": 0.0}

    for pid in server.descendants():
        try:
            command = Path(f"/proc/{pid}/cmdline").read_bytes().decode(errors="replace")
            rolled = Path(f"/proc/{pid}/smaps_rollup").read_text()
        except OSError:
            continue

        found = re.search(r"^Pss:\s+(\d+)", rolled, re.MULTILINE)
        role = "edge" if "muructl" in command or "muru edge" in command else "python"
        held[role] += int(found.group(1)) / 1024 if found else 0.0

    return held


def each_start(
    tested: list[Variant], logs: Path, measure: Callable[[Running], Cells], starts: int = 3
) -> Cells:
    """Measure every variant on several starts of it, going round them in turn."""

    seen: dict[str, list[Cells]] = {variant.key: [] for variant in tested}

    for number in range(1 if OPTIONS["quick"] else starts):
        for variant in tested:
            print(f"  start {number + 1} of {variant.key}", flush=True)

            with Running(variant, logs) as server:
                cells = measure(server)

            for found in cells:
                found["processes"] = variant.processes
                found["build"] = "free" if variant.python == FREE else "gil"

            seen[variant.key].append(cells)

    joined = []

    for measured in seen.values():
        for same in zip(*measured, strict=True):
            one = run.across_starts(list(same))

            if "memory" in one:
                one["memory"] = {
                    role: statistics.median(found["memory"][role] for found in same)
                    for role in one["memory"]
                }

            joined.append(one)

    return joined


def peak(server: Running, path: str, connections: int = 64, **axes: Any) -> dict[str, Any]:
    """The most the server gives for a path."""

    return cell(server, path, connections, 0, 10, 1, load="peak", **axes)


def thread(logs: Path) -> Cells:
    """What one thread of each build does of five kinds of work."""

    paths = {
        "hello": "/hello",
        "loop": "/cpu?ms=2",
        "objects": "/objects",
        "json": "/json",
    }

    def work(server: Running) -> Cells:
        if server.variant.entry.startswith("django"):
            return [peak(server, "/orders", 16, kind="django")]

        return [peak(server, path, 16, kind=kind) for kind, path in paths.items()]

    tested = []

    for build in BUILDS:
        tested.append(on(build, wsgi(1, 1)))
        django = replace(wsgi(1, 1, "django_app:application"), key="django-1x1")
        tested.append(on(build, django))

    return each_start(tested, logs, work)


HANDLERS = {
    "computes": "/cpu?ms=2",
    "waits": "/both?cpu=2&wait=20",
    "both": "/both?cpu=10&wait=20",
}


def split(logs: Path) -> Cells:
    """Sixteen threads split between processes four ways, for three handlers."""

    tested = [on(build, wsgi(*split)) for build in BUILDS for split in SPLITS]
    peaks = each_start(
        tested,
        logs,
        lambda server: [peak(server, path, handler=name) for name, path in HANDLERS.items()],
    )

    # The same rates for every split: one that a single process with the
    # GIL can serve half of its time, and one that the best split with the
    # GIL can serve three quarters of its time.

    def most(name: str, processes: int) -> float:
        wanted = (name, processes, "gil")
        return next(
            float(found["rps"])
            for found in peaks
            if (found["handler"], found["processes"], found["build"]) == wanted
        )

    def rated(server: Running) -> Cells:
        return [
            cell(
                server,
                path,
                0,
                rate,
                10,
                1,
                visit=VISIT,
                handler=name,
                load=load,
            )
            for name, path in HANDLERS.items()
            for load, rate in (("light", most(name, 1) * 0.5), ("heavy", most(name, 8) * 0.75))
        ]

    return peaks + each_start(tested, logs, rated)


def shared(logs: Path) -> Cells:
    """One free-threaded process of more and more threads, sharing more and more."""

    kinds = ("loop", "own", "shared", "locked")
    tested = []

    for threads in (1, 2, 4, 6):
        tested.append(on("free", wsgi(1, threads)))
        django = replace(wsgi(1, threads, "django_app:application"), key=f"django-1x{threads}")
        tested.append(on("free", django))

    def work(server: Running) -> Cells:
        if server.variant.entry.startswith("django"):
            return [peak(server, "/orders", kind="django")]

        return [
            peak(server, "/cpu?ms=2" if kind == "loop" else f"/{kind}", kind=kind) for kind in kinds
        ]

    return each_start(tested, logs, work)


# The handlers whose requests hold a lock: the work they do, and how long
# they hold it for as they compute, or as they wait.

LOCKED: dict[str, dict[float, str]] = {
    "computes": {lock: f"/hold?cpu=10&lock={lock:g}" for lock in (0, 0.1, 1, 5)},
    "both": {lock: f"/hold?cpu=3&wait=7&lock={lock:g}" for lock in (0, 0.1, 1)},
    "waits-locked": {5: "/hold?cpu=3&wait=7&lock=0.5&within=4.5"},
}


def locks(logs: Path) -> Cells:
    """Sixteen threads split four ways, taking turns at a lock for longer and longer."""

    tested = [on(build, wsgi(*split)) for build in BUILDS for split in SPLITS]
    cases = [
        (handler, lock, path) for handler, paths in LOCKED.items() for lock, path in paths.items()
    ]
    peaks = each_start(
        tested,
        logs,
        lambda server: [
            peak(server, path, handler=handler, lock_ms=lock) for handler, lock, path in cases
        ],
    )

    # The longest a lock is held leaves some split with the least, so three
    # fifths of that is a rate all can serve.

    least = {
        handler: min(float(found["rps"]) for found in peaks if found["handler"] == handler)
        for handler in LOCKED
    }

    def rated(server: Running) -> Cells:
        return [
            cell(
                server,
                path,
                0,
                least[handler] * 0.6,
                15,
                1,
                visit=VISIT,
                handler=handler,
                lock_ms=lock,
                load="light",
            )
            for handler, lock, path in cases
        ]

    return peaks + each_start(tested, logs, rated)


def django_memory(logs: Path) -> Cells:
    """A Django page at its peak for each split, then what its processes hold."""

    def measure(server: Running) -> Cells:
        found = cell(server, "/orders", 64, 0, 20, 1, load="peak")
        found["memory"] = memory(server)
        return [found]

    tested = [
        on(build, replace(wsgi(*split, "django_app:application"), key=f"django-{split[0]}"))
        for build in BUILDS
        for split in SPLITS
    ]
    return each_start(tested, logs, measure)


def uneven_capacity(variant: Variant, logs: Path) -> float:
    """The most of the uneven mix a variant serves, the median of three starts."""

    found = each_start([variant], logs, lambda server: [peak(server, MIXES["uneven"], 32)])
    return float(found[0]["rps"])


def uneven_visits(capacity: float, loads: tuple[float, ...]) -> Callable[[Running], Cells]:
    """The uneven mix as visits at shares of a capacity."""

    return lambda server: [
        cell(
            server,
            MIXES["uneven"],
            0,
            capacity * load,
            15,
            1,
            visit=VISIT,
            mix="uneven",
            utilization=load,
            load="visits",
        )
        for load in loads
    ]


def cost(logs: Path) -> Cells:
    """Requests of uneven cost, with several processes and with one, on each build."""

    capacity = uneven_capacity(on("gil", wsgi(4, 4)), logs)
    tested = [on(build, wsgi(*split)) for build in BUILDS for split in ((4, 4), (1, 16))]
    return each_start(tested, logs, uneven_visits(capacity, (0.5, 0.75, 0.9)))


def asgi(logs: Path) -> Cells:
    """ASGI handlers that compute on the loop and beside it, one worker and four."""

    entries = {"loop": "pages_app:asgi", "thread": "mixed_app:asgi_thread"}
    tested = [
        on(
            build,
            Variant(
                f"muru-asgi-{where}-{processes}",
                f"{where}, {processes} workers",
                "muru",
                "asgi",
                16 // processes,
                mode="daemon",
                entry=entry,
                processes=processes,
            ),
        )
        for build in BUILDS
        for processes in (1, 4)
        for where, entry in entries.items()
    ]
    peaks = each_start(
        tested, logs, lambda server: [peak(server, MIXES["uneven"], 32, mix="uneven")]
    )
    most = {
        found["processes"]: found["rps"]
        for found in peaks
        if found["build"] == "gil" and "loop" in found["variant"]
    }

    def rated(server: Running) -> Cells:
        return uneven_visits(most[server.variant.processes], (0.75,))(server)

    return peaks + each_start(tested, logs, rated)


def streams(logs: Path) -> Cells:
    """How late events reach 2,000 streams as CPU views load the workers, on each build."""

    arranged = [variant for variant in run.handoff_variants() if variant.server == "muru"]
    arranged.append(
        replace(
            arranged[0],
            key="muru-wsgi-handoff-group",
            label="Muru WSGI, streams handed to ASGI in a worker group",
            group=run.STREAMS,
        )
    )
    capacity = uneven_capacity(on("gil", arranged[0]), logs)
    tested = [on(build, variant) for build in BUILDS for variant in arranged]
    return each_start(
        tested,
        logs,
        lambda server: run.streams_beside(server, 2000, [0.0, 0.5, 0.75, 0.9], capacity, 1),
    )


def servers(logs: Path) -> Cells:
    """Muru and Granian on each build, with four workers of four threads and with one."""

    granian = {"wsgi": "pages_app:wsgi", "asgi": "pages_app:asgi"}
    plain = [
        replace(wsgi(4, 4, "pages_app:wsgi"), key="muru-wsgi", label="Muru WSGI"),
        replace(wsgi(1, 16, "pages_app:wsgi"), key="muru-wsgi-one", label="Muru WSGI, one process"),
        Variant("muru-asgi", "Muru ASGI", "muru", "asgi", mode="daemon"),
    ]
    plain += [
        Variant(f"granian-{kind}", f"Granian {kind.upper()}", "granian", kind, entry=entry)
        for kind, entry in granian.items()
    ]
    tested = [on(build, variant) for build in BUILDS for variant in plain]
    capacity = uneven_capacity(on("gil", plain[0]), logs)

    def measure(server: Running) -> Cells:
        found = [peak(server, "/hello"), *uneven_visits(capacity, (0.5, 0.75))(server)]
        found[-1]["memory"] = memory(server)
        return found

    return each_start(tested, logs, measure)


def versions() -> dict[str, Any]:
    """The free-threaded interpreter's version and packages, checked to run without the GIL."""

    script = (
        "import json, sys, muru, granian, django\n"
        "from importlib import metadata\n"
        "names = ('muru', 'granian', 'django', 'uvloop')\n"
        "print(json.dumps({'python': sys.version, 'gil': sys._is_gil_enabled(),"
        " 'packages': {name: metadata.version(name) for name in names}}))"
    )
    shown = subprocess.run([FREE, "-c", script], capture_output=True, text=True, check=True)
    found: dict[str, Any] = json.loads(shown.stdout)

    if found["gil"]:
        raise RuntimeError("the free-threaded interpreter runs with the GIL on")

    return found


def whole_manifest() -> dict[str, Any]:
    """run.py's manifest, with the free-threaded interpreter beside it."""

    return {**manifest(), "free_threaded": versions(), "started_unix": time.time()}


SCENARIOS = {
    "thread": thread,
    "split": split,
    "shared": shared,
    "locks": locks,
    "memory": django_memory,
    "cost": cost,
    "asgi": asgi,
    "streams": streams,
    "servers": servers,
}
manifest = run.manifest


if __name__ == "__main__":
    if not FREE:
        sys.exit("PAGES_FREE_PYTHON does not name the free-threaded interpreter")

    run.SCENARIOS.clear()
    run.SCENARIOS.update({f"free-{name}": scenario for name, scenario in SCENARIOS.items()})
    run.manifest = whole_manifest
    sys.exit(run.main())
