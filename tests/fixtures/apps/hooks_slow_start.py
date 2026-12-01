"""A post_fork hook that holds a worker's start while a file exists, for the retry tests."""

from __future__ import annotations

import os
import time

from muru import Context

# How long a worker forked while the file exists takes to start.

SLOW_START_SECONDS = 3.0


def post_fork(context: Context) -> None:
    marker = os.environ.get("MURU_TEST_SLOW_START")

    if marker and os.path.exists(marker):
        time.sleep(SLOW_START_SECONDS)
