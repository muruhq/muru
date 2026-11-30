"""The tests' own clean-up (design specification section 15): every
instance the session starts carries the session's label, and what a test
leaves running is found through the instance registry."""

from __future__ import annotations

import os
import signal
import subprocess
import sys
import uuid

from support import instances
from support import server as support


def test_a_labelled_leftover_is_found_and_stopped() -> None:
    # A process carrying the ID of an instance that is gone and a label of
    # its own stands for what a failed test leaves behind.

    label = f"test-{uuid.uuid4().hex[:8]}"
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(300)"],
        env={
            **os.environ,
            "MURU_INSTANCE_ID": uuid.uuid4().hex,
            "MURU_INSTANCE_TAG": "gone",
            instances.LABEL_VARIABLE: label,
        },
    )

    try:
        rows, orphans = instances.leftovers(label, set(), allow_detached=False)
        assert rows == [] and [orphan["pid"] for orphan in orphans] == [process.pid], orphans
        assert f"pid {process.pid}" in instances.describe(rows, orphans)

        instances.end(rows, label)
        assert process.wait(timeout=10) != 0
        assert instances.leftovers(label, set(), allow_detached=False) == ([], [])
    finally:
        process.kill()


def test_an_entry_left_by_a_killed_run_is_found_and_removed() -> None:
    # Issue 1036: a run that is killed cannot remove its registry entry,
    # which nothing running stands behind, and the test that left it is
    # failed for it. The run has a label of its own, so that it is this
    # test that looks at it and not the check that follows every test.

    label = f"test-{uuid.uuid4().hex[:8]}"
    run = support.start(
        "plain_wsgi:application", workers=1, threads=1, env={instances.LABEL_VARIABLE: label}
    )

    try:
        made = instances.labelled_ids(label)
        assert len(made) == 1, made

        run.process.send_signal(signal.SIGKILL)
        run.process.wait(timeout=10)

        rows, orphans = instances.leftovers(label, made, allow_detached=False)
        assert [(row["id"], row["state"]) for row in rows] == [(next(iter(made)), "stale")], rows
        assert orphans == [], orphans
        assert "run " in instances.describe(rows, orphans)
        assert "(stale, pid " in instances.describe(rows, orphans)

        instances.end(rows, label)
        assert instances.labelled_ids(label) == set()
        assert instances.leftovers(label, made, allow_detached=False) == ([], [])
    finally:
        run.stop()
        instances.sweep(label)


def test_the_session_labels_what_it_starts() -> None:
    assert instances.label().startswith("pytest-"), instances.label()
    assert support.muructl_path() is not None
