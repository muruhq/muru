"""The warning before a file system fills (design specification section
11.11, issue 1258).

The daemon checks the file systems its directories are on against
`[daemon] disk_warning`, as it starts and once a minute: `disk.low` for
one that has gone under it, and `disk.recovered` for one that is a
margin above it again. Here the cache directory is a small file system
of its own, filled and then freed.
"""

from __future__ import annotations

import json
import subprocess
import time
from pathlib import Path

import pytest
from support.daemon import start_daemon


@pytest.mark.requires_linux
@pytest.mark.requires_root
def test_a_file_system_that_fills_is_low_and_one_freed_has_recovered(tmp_path: Path) -> None:
    assert subprocess.run(["sudo", "-n", "true"], check=False).returncode == 0, "sudo -n"
    cache = tmp_path / "cache"
    cache.mkdir()
    subprocess.run(
        ["sudo", "-n", "mount", "-t", "tmpfs", "-o", "size=32m,mode=1777", "tmpfs", str(cache)],
        check=True,
    )

    try:
        # Filled past the threshold before the daemon starts: 2 MiB left
        # of 32, under the quarter that must be.

        filler = cache / "filler"
        filler.write_bytes(b"x" * (30 * 1024 * 1024))
        daemon = start_daemon(tmp_path, config_extra="[daemon]\ndisk_warning = '25%'\n")

        def events(kind: str) -> list[str]:
            return [
                line
                for line in daemon.muructl("events").stdout.splitlines()
                if kind in line and f"{cache} (cache)" in line
            ]

        def wait_for(kind: str, timeout: float) -> list[str]:
            deadline = time.monotonic() + timeout

            while not events(kind):
                assert time.monotonic() < deadline, daemon.muructl("events").stdout
                time.sleep(1)

            return events(kind)

        def cache_system() -> dict[str, object]:
            answer = json.loads(daemon.muructl("status", "--json").stdout)
            (system,) = [s for s in answer["file_systems"] if "cache" in s["dirs"]]
            return dict(system)

        try:
            # The daemon says so once as it starts, and the status has
            # the file system apart from the state directory's, low.

            low = wait_for("disk.low", 20)
            assert len(low) == 1 and "under the 25% of [daemon] disk_warning" in low[0], low
            system = cache_system()
            assert system["dirs"] == ["cache"] and system["low"], system
            assert system["size_bytes"] == 32 * 1024 * 1024, system
            assert ", low" in daemon.muructl("status").stdout

            # Freed, it has recovered at the next check, within a minute.

            filler.unlink()
            assert not cache_system()["low"]
            recovered = wait_for("disk.recovered", 75)
            assert len(recovered) == 1 and len(events("disk.low")) == 1, recovered
        finally:
            daemon.stop()
    finally:
        subprocess.run(["sudo", "-n", "umount", str(cache)], check=False)
