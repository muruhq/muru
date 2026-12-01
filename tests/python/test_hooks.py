"""Unit tests for hook loading and the context API."""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

import muru
from muru import _signals
from muru._context import Context, _set
from muru.hooks import HOOKS, HookFailed, Hooks


@pytest.fixture
def modules(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.syspath_prepend(str(tmp_path))
    for name in ("hooks_full", "hooks_bad", "hooks_none"):
        sys.modules.pop(name, None)
    return tmp_path


def test_context_defaults_outside_muru(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr("muru._context._current", None)
    context = muru.context()
    assert context == Context()
    assert context.worker_id is None
    assert context.process_model == "threaded"
    assert context.development is False


def test_context_is_what_the_host_set(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr("muru._context._current", None)
    _set(Context(app="shop", worker_id=3))
    assert muru.context().app == "shop"
    assert muru.context().worker_id == 3


def test_no_module_means_no_hooks() -> None:
    hooks = Hooks.load(None)
    assert not any(hooks.has(name) for name in HOOKS)
    hooks.call("on_load", Context())


def test_hooks_are_collected_and_called(modules: Path) -> None:
    (modules / "hooks_full.py").write_text(
        "CALLS = []\n"
        + "".join(
            f"def {name}(context):\n    CALLS.append(({name!r}, context.app))\n" for name in HOOKS
        )
    )
    hooks = Hooks.load("hooks_full")
    assert all(hooks.has(name) for name in HOOKS)
    hooks.call("post_fork", Context(app="shop"))
    assert sys.modules["hooks_full"].CALLS == [("post_fork", "shop")]


def test_partial_module_is_fine(modules: Path) -> None:
    (modules / "hooks_none.py").write_text("VALUE = 1\n")
    hooks = Hooks.load("hooks_none")
    assert not hooks.has("on_load")


def test_non_callable_hook_is_rejected(modules: Path) -> None:
    (modules / "hooks_bad.py").write_text("post_fork = 42\n")
    with pytest.raises(TypeError, match=r"hooks_bad\.post_fork"):
        Hooks.load("hooks_bad")


def test_missing_module_raises_import_error() -> None:
    with pytest.raises(ImportError):
        Hooks.load("no_such_hooks_module")


def test_call_logged_reports_and_continues(caplog: pytest.LogCaptureFixture) -> None:
    def on_drain(context: Context) -> None:
        raise RuntimeError("drain-boom")

    hooks = Hooks({"on_drain": on_drain})
    assert hooks.call_logged("on_drain", Context()) is False
    (record,) = [record for record in caplog.records if record.name == "muru"]
    assert record.levelname == "ERROR" and record.getMessage() == "the on_drain hook failed"
    assert record.exc_info is not None and "drain-boom" in str(record.exc_info[1])
    assert hooks.call_logged("on_exit", Context()) is True


# Issue 1091: a hook that raises is named by what Hooks.call raises.


def test_call_names_the_hook_that_raised_with_the_error_as_its_cause() -> None:
    def post_fork(context: Context) -> None:
        raise RuntimeError("boom")

    hooks = Hooks({"post_fork": post_fork})

    with pytest.raises(HookFailed) as excinfo:
        hooks.call("post_fork", Context())

    failed = excinfo.value
    assert failed.hook == "post_fork" and str(failed) == "the post_fork hook failed"
    assert isinstance(failed.__cause__, RuntimeError) and str(failed.__cause__) == "boom"


def test_a_stop_while_a_hook_runs_is_not_the_hooks_failure() -> None:
    def on_ready(context: Context) -> None:
        raise _signals.Stopped(15)

    with pytest.raises(_signals.Stopped):
        Hooks({"on_ready": on_ready}).call("on_ready", Context())

    with pytest.raises(_signals.Stopped):
        Hooks({"on_ready": on_ready}).call_logged("on_ready", Context())


def test_call_logged_reports_the_cause_and_not_the_wrapper(
    caplog: pytest.LogCaptureFixture,
) -> None:
    def on_drain(context: Context) -> None:
        raise ValueError("drain-boom")

    assert Hooks({"on_drain": on_drain}).call_logged("on_drain", Context()) is False
    (record,) = [record for record in caplog.records if record.name == "muru"]
    assert record.getMessage() == "the on_drain hook failed"
    assert record.exc_info is not None and record.exc_info[0] is ValueError
