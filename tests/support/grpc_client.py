"""gRPC for the tests' own process, which starts commands all the while.

grpcio runs handlers of its own in a child that is forked, before the
child runs its command, and now and then one of them ends the child with
SIGPIPE (issue 1457). A child that only runs a command needs none of them.
gRPC reads the setting that leaves them out once, as it starts, so it is
set for that long alone: what the tests start does not inherit it.
"""

from __future__ import annotations

import os
from types import ModuleType

SETTING = "GRPC_ENABLE_FORK_SUPPORT"


def start() -> ModuleType:
    """The grpc module, started without its fork handlers. An ImportError
    where grpcio is not installed."""

    before = os.environ.get(SETTING)
    os.environ[SETTING] = "0"

    try:
        import grpc

        grpc.insecure_channel("127.0.0.1:1").close()
    finally:
        if before is None:
            del os.environ[SETTING]
        else:
            os.environ[SETTING] = before

    return grpc
