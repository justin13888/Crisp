#!/usr/bin/env python3
"""Checks that every Dockerfile pins its base images by digest.

A ``FROM`` must name a tag and a digest (``image:tag@sha256:...``): the digest
fixes what is built, and the tag is what Dependabot follows to raise it. An
earlier stage of the same file and ``scratch`` need neither.

    just dockerfiles-check
"""

from __future__ import annotations

import re
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

DOCKERFILE = re.compile(r"(?:.+\.)?(?:dockerfile|containerfile)(?:\..+)?", re.IGNORECASE)
PINNED = re.compile(r"(?:[^\s@]+/)?[^\s/:@]+:[\w][\w.-]*@sha256:[0-9a-f]{64}")


def instructions(text: str) -> Iterator[tuple[int, list[str]]]:
    """Each instruction's words and first line number, continuations joined."""
    words: list[str] = []
    start = 0
    for number, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        # Docker skips these even in the middle of a continued instruction.
        if not line or line.startswith("#"):
            continue
        if not words:
            start = number
        words += line.removesuffix("\\").split()
        if not line.endswith("\\"):
            yield start, words
            words = []
    if words:
        yield start, words


def violations(text: str) -> list[tuple[int, str]]:
    """The line number and image of every ``FROM`` that is not pinned."""
    found: list[tuple[int, str]] = []
    stages = {"scratch"}
    for number, words in instructions(text):
        if not words or words[0].upper() != "FROM":
            continue
        arguments = [word for word in words[1:] if not word.startswith("--")]
        image = arguments[0] if arguments else ""
        if image.lower() not in stages and not PINNED.fullmatch(image):
            found.append((number, image))
        if len(arguments) == 3 and arguments[1].upper() == "AS":
            stages.add(arguments[2].lower())
    return found


def dockerfiles(root: Path) -> list[str]:
    """Tracked and untracked-but-not-ignored Dockerfiles, by relative path."""
    result = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    )
    return sorted(
        path
        for path in result.stdout.split("\0")
        if DOCKERFILE.fullmatch(path.rsplit("/", 1)[-1]) and (root / path).is_file()
    )


def main(root: Path = REPO_ROOT) -> int:
    """Run the check; return the process exit status."""
    paths = dockerfiles(root)
    if not paths:
        print("dockerfiles: found no Dockerfile to check", file=sys.stderr)
        return 1
    failed = False
    for path in paths:
        for number, image in violations((root / path).read_text(encoding="utf-8")):
            failed = True
            print(
                f"{path}:{number}: FROM {image} is not pinned; write image:tag@sha256:<digest>",
                file=sys.stderr,
            )
    if failed:
        return 1
    print(f"dockerfiles: ok ({len(paths)} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
