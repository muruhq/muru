"""`muructl source list` and `muructl source pack` (design specification
section 8.8): the files that are a project's source, and the archive of
them, the same bytes for the same files."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import tarfile
from pathlib import Path

import pytest
from support import server as support

FILES = {
    "pyproject.toml": (
        "[tool.muru]\nentrypoint = 'shop:app'\n\n"
        "[tool.muru.pack]\ninclude = ['staticfiles/**']\nexclude = ['tests']\n"
    ),
    "shop/__init__.py": "app = None\n",
    "shop/templates/index.html": "<p>shop</p>\n",
    "tests/test_shop.py": "def test_nothing(): pass\n",
    ".gitignore": "*.log\nstaticfiles/\n*.tar\n",
    "debug.log": "noise\n",
    "staticfiles/site.css": "body {}\n",
    "muru.local.toml": "[run]\nport = 9100\n",
    ".venv/pyvenv.cfg": "home = /usr\n",
    ".venv/lib/site.py": "",
    "shop/__pycache__/__init__.cpython-313.pyc": "",
}

PACKED = [
    ".gitignore",
    "pyproject.toml",
    "shop/__init__.py",
    "shop/templates/index.html",
    "staticfiles/site.css",
]


def source(*arguments: str, cwd: Path) -> subprocess.CompletedProcess[bytes]:
    path = support.muructl_path()

    if path is None:
        pytest.skip("muructl must be built")

    return subprocess.run(
        [str(path), "source", *arguments], capture_output=True, cwd=cwd, timeout=60
    )


def project(directory: Path) -> Path:
    for relative, content in FILES.items():
        path = directory / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)

    return directory


def git(directory: Path, *arguments: str) -> None:
    subprocess.run(
        [
            "git",
            "-C",
            str(directory),
            "-c",
            "user.name=Muru",
            "-c",
            "user.email=muru@example.com",
            "-c",
            "commit.gpgsign=false",
            *arguments,
        ],
        check=True,
        capture_output=True,
        timeout=30,
    )


def test_a_pack_is_the_listed_files_and_reports_its_digest_and_commit(tmp_path: Path) -> None:
    directory = project(tmp_path / "shop")
    git(directory, "init", "-q", "-b", "main")
    git(directory, "add", "-A")
    git(directory, "commit", "-q", "-m", "first")

    # The list is what would be packed: the project's files, without what
    # .gitignore leaves out except what the pack table adds back, and
    # without what the table takes out.

    listed = source("list", cwd=directory)
    assert listed.returncode == 0, listed.stderr
    assert listed.stdout.decode().splitlines() == PACKED

    as_json = json.loads(source("list", "--json", cwd=directory).stdout)
    assert [file["path"] for file in as_json["files"]] == PACKED
    assert as_json["count"] == len(PACKED)
    assert as_json["size"] == sum(len(FILES[path]) for path in PACKED)

    # The pack, written into the project it packs, is not part of it.

    archive = directory / "shop.tar"
    packed = source("pack", "-o", "shop.tar", "--json", cwd=directory)
    assert packed.returncode == 0, packed.stdout + packed.stderr
    report = json.loads(packed.stdout)

    assert report["project"] == str(directory.resolve())
    assert report["archive"] == str(archive.resolve())
    assert report["format"] == "tar"
    assert report["digest"] == "sha256:" + hashlib.sha256(archive.read_bytes()).hexdigest()
    assert report["size"] == archive.stat().st_size
    assert report["files"] == len(PACKED)
    assert report["metadata"]["ref"] == "refs/heads/main"
    assert len(report["metadata"]["commit"]) == 40
    assert "dirty" not in report["metadata"]

    with tarfile.open(archive) as unpacked:
        members = unpacked.getmembers()

        assert [member.name for member in members] == PACKED
        assert {(member.uid, member.gid, member.uname, member.gname) for member in members} == {
            (0, 0, "", "")
        }
        assert {member.mtime for member in members} == {946684800}
        assert {member.mode for member in members} == {0o644}
        extracted = unpacked.extractfile("shop/__init__.py")
        assert extracted is not None and extracted.read() == b"app = None\n"

    # A flag adds to the table, and a change in the checkout is said.

    less = json.loads(source("list", "--exclude", "*.html", "--json", cwd=directory).stdout)
    assert "shop/templates/index.html" not in [file["path"] for file in less["files"]]

    (directory / "shop" / "__init__.py").write_text("app = 1\n")
    changed = json.loads(source("pack", "-o", "shop.tar", "--json", cwd=directory).stdout)
    assert changed["digest"] != report["digest"]
    assert changed["metadata"]["dirty"] == "true"

    bare = json.loads(
        source("pack", "-o", "shop.tar", "--json", "--no-git-metadata", cwd=directory).stdout
    )
    assert bare["metadata"] == {} and bare["digest"] == changed["digest"]


def test_the_same_tree_gives_the_same_bytes_anywhere(tmp_path: Path) -> None:
    # Two copies of one tree, in directories of other names, made at
    # other times, with other modes beyond the executable bit, and one of
    # them a git checkout: the archives are the same, byte for byte.

    first = project(tmp_path / "one" / "shop")
    second = project(tmp_path / "two" / "site")
    git(second, "init", "-q", "-b", "main")
    os.utime(second / "shop" / "__init__.py", (1, 1))
    (second / "pyproject.toml").chmod(0o600)

    one = source("pack", "-o", "-", cwd=first)
    two = source("pack", str(second), "-o", "-", cwd=tmp_path)

    assert one.returncode == 0 and two.returncode == 0, one.stderr + two.stderr
    assert one.stdout == two.stdout
    assert b"digest sha256:" + hashlib.sha256(one.stdout).hexdigest().encode() in one.stderr

    # An executable file is another archive, as its mode is part of it.

    (second / "shop" / "__init__.py").chmod(0o755)
    assert source("pack", str(second), "-o", "-", cwd=tmp_path).stdout != one.stdout


def test_what_cannot_be_packed_is_refused_and_nothing_is_written(tmp_path: Path) -> None:
    directory = project(tmp_path / "shop")
    (directory / "media").symlink_to("/srv/media")

    refused = source("pack", "-o", str(tmp_path / "shop.tar"), "--json", cwd=directory)
    assert refused.returncode == 1
    error = json.loads(refused.stdout)["error"]
    assert error.startswith("media is a symbolic link to /srv/media, outside the project")
    assert not (tmp_path / "shop.tar").exists()
    assert [path.name for path in tmp_path.iterdir()] == ["shop"]

    # Left out, the rest packs; a link that stays inside is kept as one.

    (directory / "latest.html").symlink_to("shop/templates/index.html")
    packed = source("pack", "-o", str(tmp_path / "shop.tar"), "--exclude", "media", cwd=directory)
    assert packed.returncode == 0, packed.stderr

    with tarfile.open(tmp_path / "shop.tar") as unpacked:
        link = unpacked.getmember("latest.html")
        assert link.issym() and link.linkname == "shop/templates/index.html"

    # JSON and the archive cannot share standard output.

    both = source("pack", "-o", "-", "--json", cwd=directory)
    assert both.returncode == 1 and b'"error"' in both.stdout
