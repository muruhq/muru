"""Muru runtime library.

This package runs inside every Muru host and worker process. It is also safe
to import outside Muru, where every function returns development defaults, so
applications can use it unconditionally.

``muru.context()`` says where the code runs, ``muru.request_id()``
which request it serves, ``muru.logging`` holds the platform logging
defaults, ``muru.RequestTimeout`` is what the soft timeout raises,
``muru.is_subrequest()`` tells a request the edge made for itself
from one a client sent, ``muru.uploads`` reaches the files the edge stored for an
upload route, ``muru.panels`` adds panels to the development
toolbar, and ``muru.loop()`` and ``muru.asgi`` serve requests
handed between WSGI and ASGI (section 6.14 of the design
specification).
"""

from __future__ import annotations

import asyncio
from collections.abc import Mapping
from importlib.metadata import PackageNotFoundError, version
from typing import Any

from muru import asgi, logging, panels, uploads
from muru._context import Context, context, request_id

__all__ = [
    "Context",
    "HandoffNotEnabled",
    "RequestTimeout",
    "__version__",
    "asgi",
    "context",
    "is_subrequest",
    "logging",
    "loop",
    "panels",
    "request_id",
    "uploads",
]


def loop() -> asyncio.AbstractEventLoop | None:
    """Return the worker's event loop, for WSGI code that schedules work on it.

    A worker has one when it serves an ASGI application or hands requests
    to one (``handoff = "asgi"``). Code on an application thread reaches
    it with ``call_soon_threadsafe`` or ``asyncio.run_coroutine_threadsafe``.
    None in a worker without one, in the host and outside Muru.
    """

    from muru import _asgi

    return _asgi.current_loop()


def is_subrequest(request: Mapping[str, Any]) -> bool:
    """Whether the edge made the request of a WSGI environ or ASGI scope.

    The edge makes a request of its own when an application answers with
    an internal redirect (``X-Muru-Redirect``, or another form the mount
    accepts), when it asks an application for an error page, and when it
    asks a handler whether a client's request may go on. The environ then
    carries ``muru.subrequest``, which is ``"redirect"``, ``"error_page"``
    or ``"auth_check"``, with the client's request under
    ``muru.original_method``, ``muru.original_path``,
    ``muru.original_query`` and ``muru.original_host``; the scope's
    ``extensions["muru"]`` carries the same under ``subrequest`` and
    ``original_method`` and the rest. Outside Muru, and for a client's
    own request, this is False.
    """

    extensions = request.get("extensions")

    if isinstance(extensions, Mapping):
        muru = extensions.get("muru")
        return "subrequest" in muru if isinstance(muru, Mapping) else False

    return "muru.subrequest" in request


class RequestTimeout(BaseException):
    """Raised in the thread of a request that has run past the soft timeout.

    A ``BaseException`` rather than an ``Exception``, so that handlers which
    catch ``Exception`` to log and carry on do not swallow it: the request
    is over. Code that must clean up uses ``finally`` or catches this class
    by name. Outside Muru it is never raised.
    """


class HandoffNotEnabled(RuntimeError):
    """Raised by a handoff the request's mount does not enable.

    A WSGI application hands requests to ASGI only with
    ``handoff = "asgi"`` in its configuration, and an ASGI application
    hands them to WSGI only with ``handoff = "wsgi"``. The message names
    the setting to add.
    """


# The version is written into the wheel metadata by maturin from Cargo.toml.
# When the package is imported from the source tree without being installed,
# there is no metadata to read.

try:
    __version__ = version("muru")
except PackageNotFoundError:
    __version__ = "0+unknown"
