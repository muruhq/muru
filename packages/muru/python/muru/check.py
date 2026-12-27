"""Load an application the way the host would and report what was found.

``muructl check`` runs this module in the application's interpreter
(design specification section 6.8): the hooks module and the entrypoint
are imported under the import check of section 6.2, after the
instrumentation modules of section 6.15 are imported and configured as
the host does, the entrypoint is
settled as WSGI, ASGI or gRPC with the signature rules the host applies,
the mounts are loaded the same way, and the ``preload_modules`` are
imported after them. The on_load and pre_fork hooks
run where the host runs them, before the check. Nothing is served and
nothing is forked. The result is one JSON document on stdout, for muructl to report.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import traceback
from typing import Any

from muru import __version__, _asgi, _instrumentation, host, preload
from muru._context import Context
from muru._instrumentation import Entry, Instruments, Target
from muru.hooks import HookFailed, Hooks

__all__ = ["main"]


def load(
    spec: str,
    interface: str,
    factory: bool,
    factory_phase: str,
    recorder: preload.ImportRecorder,
) -> dict[str, Any]:
    """Import one entrypoint and settle its interface, as the host does."""

    target = host.resolve_app(spec, recorder.import_module)

    if factory and factory_phase != "host":
        # A per-worker factory is called in each worker after fork; here
        # it is only known to be callable.

        return {"entrypoint": spec, "interface": interface, "factory": "worker"}

    app = target() if factory else target
    resolved = host.resolve_interface(spec, app, interface)
    return {"entrypoint": spec, "interface": resolved, "factory": "host" if factory else None}


def parse_mount(text: str) -> tuple[str, str, str]:
    """Read ``NAME=ENTRYPOINT=INTERFACE``."""

    parts = text.split("=")

    if len(parts) != 3:
        raise argparse.ArgumentTypeError(f"{text!r} is not NAME=ENTRYPOINT=INTERFACE")

    return parts[0], parts[1], parts[2]


def parse_uvloop(text: str) -> tuple[str, str | None]:
    """Read ``NAME=HANDOFF``, either of which may be empty."""

    name, _, handoff = text.partition("=")
    return name, handoff or None


def main(argv: list[str] | None = None) -> int:
    """Load the application and print the report."""

    parser = argparse.ArgumentParser(prog="python -m muru.check")
    parser.add_argument("--app", required=True, help="application as module:callable")
    parser.add_argument(
        "--chdir", default=None, help="directory to run in, added to the module search path"
    )
    parser.add_argument("--interface", default="auto", choices=["auto", "wsgi", "asgi", "grpc"])
    parser.add_argument("--factory", action="store_true", help="the entrypoint is a factory")
    parser.add_argument("--factory-phase", default="worker", choices=["worker", "host"])
    parser.add_argument("--hooks", default=None, help="module providing the lifecycle hooks")
    parser.add_argument(
        "--mount",
        action="append",
        default=[],
        type=parse_mount,
        help="a named mount as NAME=ENTRYPOINT=INTERFACE; repeatable",
    )
    parser.add_argument(
        "--preload-module",
        dest="preload_modules",
        action="append",
        default=[],
        help="a module to import after the entrypoint and mounts; repeatable",
    )
    parser.add_argument(
        "--uvloop",
        action="append",
        default=[],
        type=parse_uvloop,
        metavar="NAME=HANDOFF",
        help="a mount that runs on uvloop if it needs an event loop, the default mount's name "
        "empty, with the interface it hands requests to, if any; repeatable",
    )
    args = parser.parse_args(argv)

    if args.chdir:
        # Issue 1156: the directory is made absolute before the move, so
        # that the entry on the module search path still names it after.

        directory = os.path.abspath(args.chdir)
        os.chdir(directory)
        sys.path.insert(0, directory)

    report: dict[str, Any] = {
        "ok": True,
        "python": ".".join(str(part) for part in sys.version_info[:3]),
        "muru": __version__,
        "entrypoints": [],
        "hooks": [],
        "modules": [],
        "instrumentation": [],
        "findings": [],
        "errors": [],
    }

    hooks = Hooks()
    context = Context(app=host.app_name(args.app))

    def failed(error: BaseException) -> None:
        # Issue 1091: a hook that raised is named, with its cause's
        # traceback rather than the wrapper's.

        cause = error.__cause__

        if isinstance(error, HookFailed) and cause is not None:
            message = f"{error}: {cause.__class__.__name__}: {cause}"
            shown = "".join(traceback.format_exception(cause))
        else:
            message = f"{error.__class__.__name__}: {error}"
            shown = traceback.format_exc()

        report["ok"] = False
        report["errors"].append({"error": message, "traceback": shown})

    # Section 6.15: the instrumentation modules come first, before the
    # import check's baseline, as in the host.

    instruments = Instruments()

    try:
        instruments = Instruments(Entry.take())
        instruments.load(context)
    except Exception as error:
        failed(error)

    report["instrumentation"] = [
        {"module": module, "callbacks": callbacks}
        for module, callbacks in instruments.defined().items()
    ]

    modules = [entry.module for entry in instruments.entries]

    with preload.ImportRecorder(modules) as recorder:
        if report["ok"]:
            try:
                if args.hooks:
                    with instruments.importing(context, Target("hooks", "", args.hooks)):
                        recorder.import_module(args.hooks)
                        hooks = Hooks.load(args.hooks)

                    report["hooks"] = sorted(hooks.functions)

                with instruments.importing(context, Target("entrypoint", "", args.app)):
                    report["entrypoints"].append(
                        load(args.app, args.interface, args.factory, args.factory_phase, recorder)
                    )

                for name, entrypoint, interface in args.mount:
                    with instruments.importing(context, Target("mount", name, entrypoint)):
                        loaded = load(entrypoint, interface, False, "worker", recorder)

                    loaded["mount"] = name
                    report["entrypoints"].append(loaded)

                # Section 6.1: the preload_modules, after the mounts and
                # before on_load, under the import check as the host has
                # them.

                for name in args.preload_modules:
                    with instruments.importing(context, Target("module", "", name)):
                        recorder.import_module(name)

                    report["modules"].append(name)

                hooks.call("on_load", context)
            except Exception as error:
                failed(error)

    # Section 6.2: the host runs pre_fork before its import check, so
    # what pre_fork closes is not a finding here either.

    if report["ok"]:
        try:
            hooks.call("pre_fork", context)
        except Exception as error:
            failed(error)

    # Section 6.6: the host refuses a release that is to run on uvloop
    # without it, at this point of its start.

    if report["ok"]:
        interfaces = {entry.get("mount", ""): entry["interface"] for entry in report["entrypoints"]}

        if host.needs_event_loop(
            [(interfaces.get(name), handoff) for name, handoff in args.uvloop]
        ):
            try:
                _asgi.load_uvloop()
            except RuntimeError as error:
                failed(error)

    findings = recorder.findings()

    # Section 6.15: the instrumentation modules hear the load is done, as
    # the host's do, once the findings are known.

    instruments.finished(
        context, _instrumentation.CHECK if report["ok"] else _instrumentation.FAILED
    )

    # A callback that raised is logged and the release carries on, but
    # the module did not do its job, so the check reports it and fails.

    for instrument in instruments.loaded:
        for callback, raised in instrument.failures:
            report["ok"] = False
            report["errors"].append(
                {
                    "error": (
                        f"the {callback} callback of instrumentation module "
                        f"{instrument.name} failed: {raised.__class__.__name__}: {raised}"
                    ),
                    "traceback": "".join(traceback.format_exception(raised)),
                }
            )

    report["findings"] = [
        {
            "kind": finding.kind,
            "detail": finding.detail,
            "module": finding.module,
            "description": finding.describe(),
            "advice": finding.advice,
        }
        for finding in findings
    ]

    # Section 6.18: the load's import report, when the import report is
    # on, for muructl to print.

    lazy_imports = sys.modules.get("muru._lazy_imports")

    if lazy_imports is not None and lazy_imports.payload() is not None:
        report["imports"] = lazy_imports.payload()

    json.dump(report, sys.stdout)
    sys.stdout.write("\n")
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
