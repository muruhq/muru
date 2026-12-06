"""Check that text users see names no design document and has no gaps.

Messages, warnings, errors and help are written for users, who have no
reason to know the specification's sections, the implementation phases
or the decision records, and a reference to them goes stale. This lists
string literals in the Rust crates and the runtime library that name a
section, a phase or an ADR by number; comments and docstrings, which are
for the code's readers, are left alone. The help muructl renders from doc
comments is checked by a unit test in muructl, since clap assembles it.
The `.proto` files `muructl proto` gives out to clients of the admin API
are checked whole, comments included, since their comments document the
clients' generated stubs.

It also lists string literals with a run of spaces in the middle of a
sentence (issue 1216), in those sources and in the scripts under
scripts/, which print messages too: a long literal broken across source
lines without a backslash at the end of the line keeps the next line's
indentation in the message. A run after a label of one or two words, as
in `state       {}`, lines up a column and is left alone, as are the
strings of a Rust test module, which hold the columns of tables.

Usage: check-user-text.py [FILE...]

With no files, every Rust source under crates/, every module of the
runtime library, every file given out under proto/muru/admin/ and every
script under scripts/ is checked; named files outside those, and tests,
are skipped. Exits 1 when any string names one or has a gap.
"""

from __future__ import annotations

import ast
import re
import subprocess
import sys

DESIGN = re.compile(r"\b(?:sections? [0-9]|phase [0-9]|ADR [0-9]|appendix [A-Z]\b)", re.IGNORECASE)

# A run of four or more spaces between two words of a line of text, and
# what counts as a line: a newline, or the escape that writes one.

GAP = re.compile(r"(\S) {4,}(?=\S)")
LINES = re.compile(r"\n|\\n")

# How many words come before a run in the middle of a sentence; fewer is
# a label with its column lined up.

SENTENCE_WORDS = 3
RAW = re.compile(r'r(#*)"')
CHARACTER = re.compile(r"'(?:\\.|[^\\'])'")
TEST_MODULE = re.compile(r"#\[cfg\(test\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{")


def rust_strings(text: str) -> list[tuple[int, str]]:
    """Find the string literals of Rust source, with their offsets, skipping comments."""

    return rust_scan(text)[0]


def rust_scan(text: str) -> tuple[list[tuple[int, str]], str]:
    """Find the string literals of Rust source, with their offsets, and blank the rest.

    The source is returned with its comments, string literals and character
    literals blanked and its newlines kept, for finding its test modules.
    """

    found = []
    masked = list(text)
    index = 0

    def blank(start: int, end: int) -> None:
        for at in range(start, min(end, len(text))):
            if text[at] != "\n":
                masked[at] = " "

    while index < len(text):
        if text.startswith("//", index):
            end = text.find("\n", index)
            end = len(text) if end < 0 else end
            blank(index, end)
            index = end
            continue

        if text.startswith("/*", index):
            end = text.find("*/", index)
            end = len(text) if end < 0 else end + 2
            blank(index, end)
            index = end
            continue

        previous = text[index - 1] if index else " "

        if text[index] == "r" and not (previous.isalnum() or previous == "_"):
            raw = RAW.match(text, index)

            if raw:
                close = '"' + raw.group(1)
                end = text.find(close, raw.end())
                end = len(text) if end < 0 else end + len(close)
                found.append((index, text[index:end]))
                blank(index, end)
                index = end
                continue

        if text[index] == "'":
            character = CHARACTER.match(text, index)

            if character:
                blank(index, character.end())
                index = character.end()
            else:
                index += 1

            continue

        if text[index] == '"':
            end = index + 1

            while end < len(text) and text[end] != '"':
                end += 2 if text[end] == "\\" else 1

            found.append((index, text[index : end + 1]))
            blank(index, end + 1)
            index = end + 1
            continue

        index += 1

    return found, "".join(masked)


def rust_test_modules(masked: str) -> list[tuple[int, int]]:
    """Find the spans of the `#[cfg(test)]` modules of Rust source blanked by `rust_scan`."""

    spans = []

    for module in TEST_MODULE.finditer(masked):
        depth = 0

        for at in range(module.end() - 1, len(masked)):
            if masked[at] == "{":
                depth += 1
            elif masked[at] == "}":
                depth -= 1

                if depth == 0:
                    spans.append((module.start(), at))
                    break

    return spans


def python_strings(text: str) -> list[tuple[int, str]]:
    """Find the string constants of Python source that are not docstrings, with their lines."""

    tree = ast.parse(text)
    docstrings = set()

    for node in ast.walk(tree):
        if (
            isinstance(node, ast.Module | ast.FunctionDef | ast.AsyncFunctionDef | ast.ClassDef)
            and node.body
            and isinstance(node.body[0], ast.Expr)
        ):
            docstrings.add(id(node.body[0].value))

    return [
        (node.lineno, node.value)
        for node in ast.walk(tree)
        if isinstance(node, ast.Constant)
        and isinstance(node.value, str)
        and id(node) not in docstrings
    ]


def gaps(value: str) -> list[str]:
    """Find the runs of spaces in the middle of a sentence of a string, each with its words."""

    found = []

    for line in LINES.split(value):
        for run in GAP.finditer(line):
            before = line[: run.start(1) + 1].split()

            if len(before) >= SENTENCE_WORDS:
                found.append(" ".join(before[-3:]) + run.group(0)[1:] + line[run.end() :][:20])

    return found


def checked(name: str) -> bool:
    """Say whether a file holds text users see: source, a runtime module or a .proto given out."""

    source = name.startswith("crates/") and name.endswith(".rs")
    runtime = name.startswith("packages/muru/python/muru/") and name.endswith(".py")
    return (source or runtime or given_out(name)) and "/tests/" not in name


def script(name: str) -> bool:
    """Say whether a file is a script under scripts/, whose messages are checked for gaps alone."""

    return name.startswith("scripts/") and name.endswith(".py")


def given_out(name: str) -> bool:
    """Say whether a file is a .proto file `muructl proto` gives out."""

    return name.startswith("proto/muru/admin/") and name.endswith(".proto")


def default_files() -> list[str]:
    """List the Rust sources and the runtime library's modules git knows."""

    listed = subprocess.run(
        [
            "git",
            "ls-files",
            "crates/*.rs",
            "packages/muru/python/muru/*.py",
            "proto/*.proto",
            "scripts/*.py",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    return [name for name in listed.stdout.split() if checked(name) or script(name)]


def main(arguments: list[str]) -> int:
    """Check the files named, or every one, and say which strings name the design."""

    if arguments:
        files = [name for name in arguments if checked(name) or script(name)]
    else:
        files = default_files()

    problems = []
    gapped = []

    for name in files:
        with open(name, encoding="utf-8") as source:
            text = source.read()

        tests: list[tuple[int, int]] = []

        if given_out(name):
            strings = [(line, value, 0) for line, value in enumerate(text.splitlines(), start=1)]
        elif name.endswith(".rs"):
            found, masked = rust_scan(text)
            tests = rust_test_modules(masked)
            strings = [(text.count("\n", 0, at) + 1, value, at) for at, value in found]
        else:
            strings = [(line, value, 0) for line, value in python_strings(text)]

        for line, value, at in strings:
            if checked(name) and DESIGN.search(value):
                problems.append(f"{name}:{line}: {' '.join(value.split())[:120]}")

            if given_out(name) or any(start <= at < end for start, end in tests):
                continue

            gapped.extend(f"{name}:{line}: {gap!r}" for gap in gaps(value.strip('"')))

    for problem in problems:
        print(problem)

    if problems:
        print("text users see names a design section, phase or ADR; describe it instead")

    for gap in gapped:
        print(gap)

    if gapped:
        print(
            "a string has a run of spaces in the middle of a sentence; join its lines with "
            "single spaces, ending a line that breaks it with a backslash"
        )

    return 1 if problems or gapped else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
