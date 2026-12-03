"""`muructl completion` (design specification section 13.16): the script a
shell reads to complete muructl's commands, with external commands
completed by name and what follows one handed to its own completion."""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
from pathlib import Path

import pytest
from support import server as support

# Calls the completion function as bash does for each command line, and
# prints the candidates. Written for bash 3.2, which macOS has.

HARNESS = r"""
eval "$(muructl completion bash)"
_hosting() {
  COMPREPLY=(deploy "line=[$COMP_LINE]" "words=[${COMP_WORDS[*]}]" "cword=$COMP_CWORD")
}
complete -F _hosting muructl-hosting

try() {
    COMP_LINE="$1"; COMP_POINT=${#1}; shift
    COMP_WORDS=("$@"); COMP_CWORD=$(( $# - 1 )); COMPREPLY=()
    _muructl_with_external muructl "${COMP_WORDS[COMP_CWORD]}" "${COMP_WORDS[COMP_CWORD-1]}"
    (IFS='|'; echo "${COMPREPLY[*]}")
}

try "muructl ho" muructl ho
try "muructl hosting de" muructl hosting de
try "muructl release sh" muructl release sh
try "muructl other " muructl other ""
"""


def environment(tmp_path: Path) -> dict[str, str]:
    """An environment whose PATH has muructl and two external commands."""

    path = support.muructl_path()

    if path is None:
        pytest.skip("muructl must be built")

    directory = tmp_path / "bin"
    directory.mkdir()
    (directory / "muructl").symlink_to(path)

    for name in ("hosting", "other"):
        command = directory / f"muructl-{name}"
        command.write_text("#!/bin/sh\n")
        command.chmod(command.stat().st_mode | stat.S_IXUSR)

    return {**os.environ, "PATH": f"{directory}{os.pathsep}{os.environ['PATH']}"}


def test_bash_completes_external_names_and_hands_their_arguments_on(tmp_path: Path) -> None:
    env = environment(tmp_path)

    names = subprocess.run(
        ["muructl", "completion", "--external"], capture_output=True, text=True, env=env, timeout=30
    )
    assert names.stdout.splitlines() == ["hosting", "other"]

    completed = subprocess.run(
        ["bash", "-c", HARNESS], capture_output=True, text=True, env=env, timeout=60
    )
    assert completed.returncode == 0 and completed.stderr == "", completed.stderr
    first, handed, own, files = completed.stdout.splitlines()

    # A first word: muructl's own commands and the external ones.

    assert first.split("|") == ["host", "hosting"]

    # After an external command, its own completion, called as bash
    # would call it for muructl-hosting.

    assert handed.split("|") == [
        "deploy",
        "line=[muructl-hosting de]",
        "words=[muructl-hosting de]",
        "cword=1",
    ]

    # muructl's own subcommands are muructl's to complete, and an
    # external command with no completion is left to bash's default.

    assert own == "show"
    assert files == ""


@pytest.mark.parametrize("shell", ["bash", "zsh", "fish"])
def test_each_script_is_one_its_shell_can_read(tmp_path: Path, shell: str) -> None:
    env = environment(tmp_path)

    script = subprocess.run(
        ["muructl", "completion", shell], capture_output=True, text=True, env=env, timeout=30
    )
    assert script.returncode == 0 and script.stdout, script.stderr

    if shutil.which(shell) is None:
        pytest.skip(f"{shell} is not installed")

    (tmp_path / "script").write_text(script.stdout)
    read = subprocess.run(
        [shell, "-n", str(tmp_path / "script")], capture_output=True, text=True, timeout=30
    )
    assert read.returncode == 0, read.stderr
