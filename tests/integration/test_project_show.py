"""`muructl project show` (design specification section 13.15): a
project's settings as Muru reads them, with no daemon and nothing
started."""

from __future__ import annotations

import json
import subprocess
import tomllib
from pathlib import Path

import pytest
from support import server as support

PYPROJECT = """[project]
name = "shop"

[tool.muru]
entrypoint = "shop.wsgi:application"
python = "3.13"

[[tool.muru.static]]
path = "/static"
dir = "static"

[tool.muru.commands.migrate]
run = ["python", "manage.py", "migrate"]

[tool.muru.services.worker]
command = ["python", "-m", "shop.worker"]

[tool.muru.run]
port = 9000
import_report = true

[tool.muru-hosting]
site = "shop"
"""


def show(*arguments: str) -> subprocess.CompletedProcess[str]:
    path = support.muructl_path()

    if path is None:
        pytest.skip("muructl must be built")

    return subprocess.run(
        [str(path), "project", "show", *arguments],
        capture_output=True,
        text=True,
        timeout=30,
    )


def test_the_settings_a_release_takes_are_apart_from_the_run_table(tmp_path: Path) -> None:
    (tmp_path / "pyproject.toml").write_text(PYPROJECT)
    (tmp_path / "muru.local.toml").write_text("[run]\nport = 9100\n")

    completed = show(str(tmp_path), "--json")
    assert completed.returncode == 0, completed.stdout + completed.stderr
    shown = json.loads(completed.stdout)

    assert shown["project"] == str(tmp_path)
    assert shown["file"] == str(tmp_path / "pyproject.toml")
    assert shown["table"] == "tool.muru"
    assert shown["app"] == "shop"

    # What a release takes from the source: the keys the file sets, and
    # nothing of the run table, the local file or another tool's table.

    settings = shown["settings"]
    assert set(settings) == {"entrypoint", "python", "static", "commands", "services"}
    assert settings["entrypoint"] == "shop.wsgi:application"
    assert settings["python"] == "3.13"
    assert settings["static"] == [{"path": "/static", "dir": "static"}]
    assert settings["commands"]["migrate"]["run"] == ["python", "manage.py", "migrate"]
    assert settings["services"]["worker"]["command"] == ["python", "-m", "shop.worker"]

    assert shown["run"] == {"port": 9000, "import_report": True}
    assert shown["serve"] == {}
    assert shown["pack"] == {}
    assert shown["local_file"] == str(tmp_path / "muru.local.toml")
    assert shown["notes"] == []

    # As text, the same settings in the form of a muru.toml.

    text = show(str(tmp_path))
    assert text.returncode == 0, text.stderr
    assert text.stdout.startswith(
        f"# The project's settings, from [tool.muru] in {tmp_path / 'pyproject.toml'}.\n"
    )
    document = tomllib.loads(text.stdout)
    assert document["entrypoint"] == "shop.wsgi:application"
    assert document["run"]["port"] == 9000


def test_a_muru_toml_is_the_file_read_and_mistakes_are_errors(tmp_path: Path) -> None:
    (tmp_path / "pyproject.toml").write_text(PYPROJECT)
    (tmp_path / "muru.toml").write_text("entrypoint = 'other:app'\n")

    shown = json.loads(show(str(tmp_path), "--json").stdout)
    assert shown["file"] == str(tmp_path / "muru.toml")
    assert shown["table"] == ""
    assert shown["settings"] == {"entrypoint": "other:app"}
    assert shown["run"] == {}
    assert len(shown["notes"]) == 1 and "is not read" in shown["notes"][0]

    # Settings Muru would refuse are refused here, as JSON with --json.

    (tmp_path / "muru.toml").write_text("[hosting]\nsite = 'shop'\n")
    refused = show(str(tmp_path), "--json")
    assert refused.returncode == 1
    assert "hosting" in json.loads(refused.stdout)["error"]

    # A directory that is not a project.

    empty = tmp_path / "empty"
    empty.mkdir()
    refused = show(str(empty), "--json")
    assert refused.returncode == 1
    assert "is not a project" in json.loads(refused.stdout)["error"]
