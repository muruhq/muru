import sys

import muru


def application(environ, start_response):
    where = muru.context()
    gil = "enabled" if sys._is_gil_enabled() else "disabled"
    lines = [
        f"Hello from {where.app}@{where.release}",
        f"Python {sys.version}",
        f"The GIL is {gil}",
    ]
    body = "\n".join(lines).encode() + b"\n"
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [body]
