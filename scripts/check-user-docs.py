"""Check that the user documentation describes what Muru does, not what is to come.

The tutorials, how-to guides, reference and How Muru works pages, and the
pages at the top of docs/ (the home page, the learning path, the blog posts
and the workshops), say how Muru works and how to use it. What is still to
come belongs in the issue tracker, which stays current; a promise in a user
page goes stale the day the work ships. This lists status notes and
phrases that announce future work in those pages. A limit is stated as it
is ("trailers are not sent"), which this leaves alone.

Usage: check-user-docs.py [FILE...]

With no files, every user page under docs/ is checked; files outside the
user pages are skipped. Exits 1 when any page has one.
"""

from __future__ import annotations

import re
import subprocess
import sys

USER_PAGES = re.compile(r"^docs/(?:[^/]+\.md|(?:tutorials|howto|reference|how-it-works)/.*\.md)$")

FUTURE = re.compile(
    r"\{admonition\} Status"
    r"|still to come|coming soon"
    r"|not yet (?:supported|implemented|available|built)"
    r"|in a (?:later|future) (?:release|version)"
    r"|(?:is|are) planned|planned for|will be added",
    re.IGNORECASE,
)


def pages(arguments: list[str]) -> list[str]:
    """Pick the user pages to check: those named, or every one in the repository."""

    if not arguments:
        arguments = subprocess.run(
            ["git", "ls-files", "docs"], capture_output=True, text=True, check=True
        ).stdout.split()

    return [path for path in arguments if USER_PAGES.match(path)]


def paragraphs(text: str) -> list[tuple[int, str]]:
    """Split a page into paragraphs, each with the number of its first line.

    A paragraph's lines are joined with single spaces, so that a phrase
    wrapped across two lines is matched as it reads.
    """

    found: list[tuple[int, str]] = []
    start = 0
    lines: list[str] = []

    for number, line in enumerate(text.splitlines(), start=1):
        if line.strip():
            if not lines:
                start = number

            lines.append(line.strip())
        elif lines:
            found.append((start, " ".join(lines)))
            lines = []

    if lines:
        found.append((start, " ".join(lines)))

    return found


def main() -> int:
    """Report each paragraph that announces future work, and fail if there is one."""

    found = False

    for path in pages(sys.argv[1:]):
        with open(path, encoding="utf-8") as handle:
            text = handle.read()

        for number, paragraph in paragraphs(text):
            match = FUTURE.search(paragraph)

            if match:
                around = paragraph[max(0, match.start() - 40) : match.end() + 40]
                print(f"{path}:{number}: ...{around}...")
                found = True

    if found:
        print(
            "user pages describe what Muru does; work still to come belongs in the issue "
            "tracker, and a limit is stated as it is",
            file=sys.stderr,
        )
        return 1

    return 0


if __name__ == "__main__":
    sys.exit(main())
