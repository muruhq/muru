"""Check that names and text use US English spelling, as AGENTS.md requires.

The word list is the en-GB to en-US dictionary that codespell ships, read
from the installed package, so the check needs no network. It is extended
with the words in MORE_WORDS, and with a rule for the "-ise" family
("containerised", "stabilisation") that the dictionary only partly lists.

codespell itself looks at whole words, so it misses a UK spelling inside a
name. This splits every name into its parts first, on anything that is not
a letter (underscores, dots, hyphens, digits) and on camel case, so
`muru_capacity_utilisation`, `normalised_path` and `UtilisationWindow` are
all caught. The path of each file is checked as well as its text.

Usage: check-us-spelling.py [FILE...]

With no files, every file git tracks or would track is checked. Exits 1
when a UK spelling is found, after listing each with the US one.
"""

from __future__ import annotations

import re
import subprocess
import sys
from importlib import resources

# Files that are not Muru's own text: vendored scripts and lock files. The
# changelog's released entries name things as they were, and unreleased
# entries live in changelog.d, which is checked, but for the fragment that
# lists the names this spelling replaced. This file holds the UK words it
# looks for.

EXCLUDED = re.compile(
    r"^(?:CHANGELOG\.md|(?:.*/)?(?:Cargo|uv)\.lock"
    r"|changelog\.d/1385\.changed\.md"
    r"|crates/muru-dashboard/static/(?:htmx|uPlot)[^/]*"
    r"|scripts/check-us-spelling\.py"
    r"|scratch/.*)$"
)

# Words that stay. "cancelled" and "cancelling" match Python's CancelledError
# and gRPC's CANCELLED status, and Muru spells its own names the same way.

ALLOWED = frozenset({"cancelled", "cancelling"})

# Text that stays as it is written wherever it appears: the names of
# decision records, which issues link to, and names other projects define.

KEPT = (
    "0016-licence-and-hosting",
    "0045-repositories-and-images-under-the-muruhq-organisation",
    "0139-a-requests-waits-are-totalled-by-the-worker-and-sent-ahead-of-the-frame-that-ends-the-response",
)

# UK spellings the codespell dictionary does not list.

MORE_WORDS = {
    "dialled": "dialed",
    "dialling": "dialing",
    "learnt": "learned",
    "misspelt": "misspelled",
    "neighbourhood": "neighborhood",
    "panelled": "paneled",
    "spelt": "spelled",
    "tunnelled": "tunneled",
    "tunnelling": "tunneling",
    "uncoloured": "uncolored",
}

# A word ending in "-ise", "-ised", "-isation" and so on takes "z" in US
# spelling unless it is one of these, which are spelled with "s" everywhere.
# Each entry is the start of a word, so "advertis" covers "advertise",
# "advertised" and "advertising".

ISE_SUFFIX = re.compile(r"^([a-z]{2,}?)is(e|ed|es|er|ers|ing|able|ation|ations)$")

ISE_IN_BOTH = (
    "advertis",
    "advis",
    "anis",
    "apprais",
    "aris",
    "bois",
    "bruis",
    "chastis",
    "circumcis",
    "compris",
    "compromis",
    "concis",
    "cruis",
    "demis",
    "despis",
    "devis",
    "disguis",
    "enterpris",
    "excis",
    "exercis",
    "expertis",
    "franchis",
    "guis",
    "improvis",
    "incis",
    "likewis",
    "merchandis",
    "nois",
    "otherwis",
    "paradis",
    "pois",
    "prais",
    "precis",
    "premis",
    "promis",
    "rais",
    "reprais",
    "revis",
    "ris",
    "supervis",
    "surmis",
    "surpris",
    "televis",
    "treatis",
    "turquois",
    "wis",
)

WORD_RUN = re.compile(r"[A-Za-z]+")
CAMEL_PART = re.compile(r"[A-Z]+(?![a-z])|[A-Z]?[a-z]+")


def dictionary() -> dict[str, str]:
    """Read codespell's en-GB to en-US list and add the words it lacks."""

    source = resources.files("codespell_lib") / "data" / "dictionary_en-GB_to_en-US.txt"
    words: dict[str, str] = {}

    for line in source.read_text(encoding="utf-8").splitlines():
        uk, arrow, us = line.partition("->")

        if arrow:
            words[uk.strip().lower()] = us.strip().rstrip(",")

    words.update(MORE_WORDS)

    return words


def us_spelling(word: str, words: dict[str, str]) -> str | None:
    """Give the US spelling of one lower-case word, or None when it has none."""

    if word in ALLOWED:
        return None

    if word in words:
        return words[word]

    match = ISE_SUFFIX.match(word)

    if match is None:
        return None

    stem = match.group(1) + "is"

    if any(stem.endswith(kept) for kept in ISE_IN_BOTH):
        return None

    return f"{match.group(1)}iz{match.group(2)}"


def findings(text: str, words: dict[str, str]) -> list[tuple[str, str]]:
    """List each UK spelling in a piece of text with its US spelling."""

    for kept in KEPT:
        text = text.replace(kept, " ")

    found: list[tuple[str, str]] = []

    for run in WORD_RUN.findall(text):
        for part in CAMEL_PART.findall(run):
            us = us_spelling(part.lower(), words)

            if us is not None:
                found.append((part, us))

    return found


def files(arguments: list[str]) -> list[str]:
    """Pick the files to check: those named, or every one git knows of."""

    if not arguments:
        arguments = subprocess.run(
            ["git", "ls-files", "--cached", "--others", "--exclude-standard"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.splitlines()

    return [path for path in arguments if not EXCLUDED.match(path)]


def main(arguments: list[str]) -> int:
    """Report every UK spelling in the files and their paths."""

    words = dictionary()
    count = 0

    for path in files(arguments):
        for uk, us in findings(path, words):
            print(f"{path}: file name: {uk} -> {us}")
            count += 1

        try:
            with open(path, encoding="utf-8") as handle:
                lines = handle.read().splitlines()
        except (OSError, UnicodeDecodeError):
            continue

        for number, line in enumerate(lines, start=1):
            for uk, us in findings(line, words):
                print(f"{path}:{number}: {uk} -> {us}")
                count += 1

    if count:
        print(
            f"{count} UK spellings found; use the US spelling (AGENTS.md, Writing style)",
            file=sys.stderr,
        )
        return 1

    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
