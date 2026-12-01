"""Lifecycle hooks from the module named by the hooks setting (section 6.3).

Each hook is an optional module-level function taking the ``Context``:
on_load and pre_fork run in the host after the import and before the
import check, post_fork, on_ready, on_drain and on_exit in each worker, and
on_reopen_logs in a worker that receives SIGUSR1. With per-worker imports,
on_load and pre_fork run in each worker before its post_fork.
"""

from __future__ import annotations

import importlib
from collections.abc import Callable
from typing import Any

from muru import _signals
from muru import logging as muru_logging
from muru._context import Context

__all__ = ["HOOKS", "HookFailed", "Hooks"]

HOOKS = (
    "on_load",
    "pre_fork",
    "post_fork",
    "on_ready",
    "on_drain",
    "on_exit",
    "on_reopen_logs",
)

Hook = Callable[[Context], Any]


class HookFailed(Exception):
    """A hook raised an exception, which is the ``__cause__`` (issue 1091).

    `Hooks.call` raises it, so whatever reports the failure can say which
    hook it was, as ``the post_fork hook failed``, and show the cause's
    traceback rather than this wrapper's.
    """

    def __init__(self, hook: str) -> None:
        super().__init__(f"the {hook} hook failed")
        self.hook = hook


class Hooks:
    """The hook functions found in a hooks module, or none at all."""

    def __init__(self, functions: dict[str, Hook] | None = None, module: str | None = None) -> None:
        self.functions = functions or {}
        self.module = module

    @classmethod
    def load(cls, name: str | None) -> Hooks:
        """Import the hooks module and collect its hook functions.

        Raises ImportError when the module cannot be imported and TypeError
        when an attribute with a hook's name is not callable.
        """

        if not name:
            return cls()
        module = importlib.import_module(name)
        functions: dict[str, Hook] = {}

        for hook in HOOKS:
            function = getattr(module, hook, None)
            if function is None:
                continue
            if not callable(function):
                raise TypeError(f"{name}.{hook} is not callable")
            functions[hook] = function

        return cls(functions, name)

    def has(self, hook: str) -> bool:
        """Whether the module defines this hook."""

        return hook in self.functions

    def call(self, hook: str, context: Context) -> None:
        """Run a hook if it is defined.

        An exception it raises is raised again as `HookFailed`, naming the
        hook, with the exception as its cause. One that is not an
        ``Exception``, such as a stop while the process starts
        (``_signals.Stopped``) or ``KeyboardInterrupt``, propagates as it is.
        """

        function = self.functions.get(hook)

        if function is None:
            return

        try:
            function(context)
        except Exception as error:
            raise HookFailed(hook) from error

    def call_logged(self, hook: str, context: Context) -> bool:
        """Run a hook, reporting an exception to stderr instead of raising it.

        Returns whether the hook completed.
        """

        try:
            self.call(hook, context)
        except _signals.Stopped:
            # A stop while the process starts is not the hook's failure.

            raise
        except HookFailed as failed:
            # The cause is reported, with its own traceback, under the
            # message the wrapper carries.

            cause = failed.__cause__ or failed
            muru_logging._report(cause, str(failed))
            return False
        except BaseException as error:
            muru_logging._report(error, f"the {hook} hook failed")
            return False

        return True
