"""What the visits client's records say of how a server shared requests out.

The client writes one line for each request answered, holding its own
times and what the application said in its x-bench header: the process that
served it, when it was called, when its work began and ended, and the CPU
that took (pages_app.Trace). From those, every request can be placed in its
worker, and every worker's load at any moment is known.

    python bench/pages/records.py RECORDS.csv.gz [--threads 4] [--workers 4]

prints the summary run.py keeps in its results.
"""

from __future__ import annotations

import argparse
import bisect
import csv
import gzip
import itertools
import json
import math
import statistics
from collections.abc import Iterable
from pathlib import Path
from typing import Any, NamedTuple

# Response times are counted in bins that are equal on a log scale: 24 to
# each tenfold, the first starting at 0.01 ms.

BINS_A_TENFOLD = 24
FIRST_BIN_MS = 0.01


class Request(NamedTuple):
    """One request as the client and the application saw it, in ms of Unix time."""

    visit: int
    place: int
    slow: bool
    due: float
    sent: float
    answered: float
    worker: int
    called: float
    began: float
    ended: float
    cpu: float
    waited: float

    @property
    def took(self) -> float:
        """The response time: a visit's first request from when the visit was due."""

        return self.answered - (self.due if self.place == 0 else self.sent)

    @property
    def delay(self) -> float:
        """How long after it was sent its work began."""

        return max(0.0, self.began - self.sent)


def read(path: Path) -> list[Request]:
    """The requests of a records file that were answered 200 and say who served them."""

    opened = gzip.open(path, "rt") if path.suffix == ".gz" else path.open()
    found = []

    with opened as lines:
        rows = csv.DictReader(lines)

        # Times are taken from the first request's, since a float cannot
        # hold Unix time to the microsecond.

        start = 0

        for row in rows:
            said = [int(number) for number in row["said"].split()]

            if row["status"] != "200" or len(said) != 6:
                continue

            start = start or int(row["due"])
            worker, called, began, ended, cpu, waited = said
            found.append(
                Request(
                    int(row["visit"]),
                    int(row["index"]),
                    row["slow"] == "1",
                    (int(row["due"]) - start) / 1e6,
                    (int(row["sent"]) - start) / 1e6,
                    (int(row["answered"]) - start) / 1e6,
                    worker,
                    (called - start) / 1e6,
                    (began - start) / 1e6,
                    (ended - start) / 1e6,
                    cpu / 1e6,
                    waited / 1e6,
                )
            )

    return sorted(found, key=lambda request: request.sent)


def spread(values: Iterable[float]) -> dict[str, float] | None:
    """The mean and percentiles of some times, or None where there are none."""

    ordered = sorted(values)

    if not ordered:
        return None

    def at(share: float) -> float:
        return round(ordered[min(len(ordered) - 1, int(len(ordered) * share))], 4)

    return {
        "count": len(ordered),
        "mean": round(statistics.fmean(ordered), 4),
        "p50": at(0.5),
        "p90": at(0.9),
        "p95": at(0.95),
        "p99": at(0.99),
        "p999": at(0.999),
    }


def histogram(values: Iterable[float]) -> dict[str, int]:
    """How many of the times fall in each bin, the empty ones left out."""

    counts: dict[int, int] = {}

    for value in values:
        place = int(math.log10(max(value, FIRST_BIN_MS) / FIRST_BIN_MS) * BINS_A_TENFOLD)
        counts[place] = counts.get(place, 0) + 1

    return {str(place): counts[place] for place in sorted(counts)}


def placement(requests: list[Request], workers: list[int], room: int) -> dict[str, Any]:
    """Whether each request went to the worker with the fewest others to serve.

    As each request is sent, the requests sent before it and not yet done
    are counted in the worker each of them went to. A request was misplaced
    when another worker had fewer than the one it went to. Those sent when
    every worker already had `room` requests are left out, since a server
    that holds such a request until a worker has room had no choice to make.

    `sharing` compares that with chance: 1 when no request was misplaced,
    0 when as many were as if each had gone to any worker at random, and
    below 0 when more were.
    """

    events = [(request.sent, 1, number) for number, request in enumerate(requests)]
    events += [(request.ended, 0, number) for number, request in enumerate(requests)]
    held = dict.fromkeys(workers, 0)
    counted = misplaced = 0
    by_chance = excess = 0.0

    for _, arriving, number in sorted(events):
        worker = requests[number].worker

        if not arriving:
            held[worker] -= 1
            continue

        least = min(held.values())

        if least < room:
            counted += 1
            misplaced += held[worker] > least
            excess += held[worker] - least
            by_chance += sum(count > least for count in held.values()) / len(held)

        held[worker] += 1

    return {
        "counted": counted,
        "misplaced": round(misplaced / counted, 4) if counted else None,
        "by_chance": round(by_chance / counted, 4) if counted else None,
        "sharing": round(1 - misplaced / by_chance, 4) if by_chance else None,
        "excess": round(excess / counted, 4) if counted else None,
    }


def idle_elsewhere(requests: list[Request], workers: list[int]) -> dict[str, Any]:
    """How long requests waited for their work to begin while some worker had none.

    That wait could have been avoided by sending the request elsewhere,
    whatever kind of server it is.
    """

    events = [(request.began, 1, request.worker) for request in requests]
    events += [(request.ended, 0, request.worker) for request in requests]
    working = dict.fromkeys(workers, 0)

    # The time some worker was idle, summed up to each moment that began or
    # ended such a time; between two moments it grows evenly or not at all.

    moments, totals, total = [float("-inf")], [0.0], 0.0
    idle, last = True, requests[0].sent

    for at, starting, worker in sorted(events):
        if idle:
            total += max(0.0, at - last)

        last = max(last, at)
        moments.append(last)
        totals.append(total)
        working[worker] += 1 if starting else -1
        idle = min(working.values()) == 0

    states: list[bool] = [after > before for before, after in itertools.pairwise(totals)] + [True]

    def until(at: float) -> float:
        place = bisect.bisect_right(moments, at) - 1

        if place <= 0:
            return 0.0

        return totals[place] + (at - moments[place] if states[place] else 0.0)

    waits = [until(request.began) - until(min(request.sent, request.began)) for request in requests]
    delays = [request.delay for request in requests]
    return {
        "mean_ms": round(statistics.fmean(waits), 4),
        "share_of_delay": round(sum(waits) / sum(delays), 4) if sum(delays) else None,
        "over_1ms": round(sum(wait > 1 for wait in waits) / len(waits), 4),
    }


# The least CPU, in milliseconds, that a quick request must take for the speeds
# of the workers to be compared. A hello world takes about 0.02, where a few
# microseconds of anything else look like a slow worker.

LEAST_CPU = 0.2


def speeds(requests: list[Request]) -> dict[str, Any]:
    """The CPU each worker's quick requests took, and how far apart the workers were.

    The same Python can run at half the speed in one process as in the
    next, for as long as the process lives, by chance of how it was laid out
    in memory. A server with such a worker is not measured fairly, and
    nothing else shows it: `slowest` is that worker's time over the
    fastest's, which is close to 1 where all is well, or None where the
    requests take too little CPU to tell.
    """

    seen: dict[int, list[float]] = {}

    for request in requests:
        if not request.slow and request.cpu:
            seen.setdefault(request.worker, []).append(request.cpu)

    each = sorted(statistics.median(times) for times in seen.values() if len(times) >= 20)
    return {
        "cpu_ms": [round(time, 4) for time in each],
        "slowest": round(each[-1] / each[0], 3) if each and each[0] >= LEAST_CPU else None,
    }


def by_second(requests: list[Request], workers: list[int]) -> dict[str, list[list[int]]]:
    """For each second, the requests each worker was sent and those it still held at its end."""

    seconds = int(max(request.sent for request in requests) / 1000) + 1
    sent = [[0] * seconds for _ in workers]
    change = [[0] * (seconds + 1) for _ in workers]
    places = {worker: place for place, worker in enumerate(workers)}

    for request in requests:
        place = places[request.worker]
        second = max(0, int(request.sent / 1000))
        sent[place][second] += 1
        change[place][second] += 1
        change[place][min(seconds, int(request.ended / 1000))] -= 1

    held = []

    for row in change:
        total, line = 0, []

        for step in row[:seconds]:
            total += step
            line.append(total)

        held.append(line)

    return {"sent": sent, "held": held}


def summarize(requests: list[Request], workers: int, room: int) -> dict[str, Any]:
    """The figures run.py keeps of a run's requests.

    `workers` is how many the server has, since one that was sent nothing
    does not appear in the records, and `room` how many requests one takes
    before it is full, as `placement` uses it.
    """

    counts: dict[int, int] = {}

    for request in requests:
        counts[request.worker] = counts.get(request.worker, 0) + 1

    seen = sorted(counts, key=lambda worker: -counts[worker])
    everyone = seen + [-number for number in range(1, workers - len(seen) + 1)]
    quick = [request for request in requests if not request.slow]
    slow = [request for request in requests if request.slow]
    return {
        "requests": len(requests),
        "by_worker": [counts.get(worker, 0) for worker in everyone],
        "busiest_share": round(counts[seen[0]] / len(requests), 4),
        "placement": placement(requests, everyone, room),
        "idle_elsewhere": idle_elsewhere(requests, everyone),
        "speeds": speeds(requests),
        "by_second": by_second(requests, everyone),
        "quick": spread(request.took for request in quick),
        "slow": spread(request.took for request in slow),
        "delay": spread(request.delay for request in requests),
        "delay_quick": spread(request.delay for request in quick),
        "work": spread(request.ended - request.began for request in quick),
        "work_cpu": spread(request.cpu for request in quick),
        "work_slow": spread(request.ended - request.began for request in slow),
        "work_cpu_slow": spread(request.cpu for request in slow),
        "histogram": histogram(request.took for request in requests),
        "histogram_quick": histogram(request.took for request in quick),
    }


def main() -> None:
    """Print the summary of one records file."""

    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("records", type=Path)
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--threads", type=int, default=4)
    args = parser.parse_args()
    print(json.dumps(summarize(read(args.records), args.workers, args.threads), indent=1))


if __name__ == "__main__":
    main()
