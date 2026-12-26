"""Tests for scripts/check_dockerfiles.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path

import check_dockerfiles as gate

DIGEST = "@sha256:" + "0123456789abcdef" * 4


class Violations(unittest.TestCase):
    def test_a_tag_with_a_digest_is_pinned(self) -> None:
        for image in ("debian:bookworm-slim", "docker.io/oven/bun:1-slim", "host:5000/a/b:1.2"):
            with self.subTest(image):
                self.assertEqual(gate.violations(f"FROM {image}{DIGEST} AS app\n"), [])

    def test_anything_less_is_refused(self) -> None:
        for image in (
            "debian",
            "debian:bookworm-slim",
            "host:5000/debian",
            f"debian{DIGEST}",  # no tag for the update bot to follow
            f"host:5000/debian{DIGEST}",
            f"debian:bookworm-slim{DIGEST[:-1]}",
            f"debian:bookworm-slim{DIGEST}0",
            "$BASE",
        ):
            with self.subTest(image):
                self.assertEqual(gate.violations(f"# base\nFROM {image}\n"), [(2, image)])

    def test_earlier_stages_and_scratch_need_no_digest(self) -> None:
        text = f"FROM a:1{DIGEST} AS Build\nFROM build AS app\nFROM scratch\nCOPY --from=app / /\n"
        self.assertEqual(gate.violations(text), [])

    def test_a_later_stage_is_not_yet_a_stage(self) -> None:
        text = f"FROM app\nFROM a:1{DIGEST} AS app\n"
        self.assertEqual(gate.violations(text), [(1, "app")])

    def test_case_flags_and_continuations_hide_nothing(self) -> None:
        text = "from --platform=$BUILDPLATFORM \\\n  # why\n\n  debian:12 as app\n"
        self.assertEqual(gate.violations(text), [(1, "debian:12")])

    def test_a_continued_line_is_not_an_instruction(self) -> None:
        text = f"FROM a:1{DIGEST}\nRUN echo \\\n  from debian\n"
        self.assertEqual(gate.violations(text), [])


class Main(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        subprocess.run(["git", "init", "-q", directory.name], check=True)

    def run_gate(self, files: dict[str, str]) -> tuple[int, str]:
        for path, text in files.items():
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            (self.root / path).write_text(text, encoding="utf-8")
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            return gate.main(self.root), err.getvalue()

    def test_passes_when_every_file_is_pinned(self) -> None:
        self.assertEqual(self.run_gate({"a/Dockerfile": f"FROM a:1{DIGEST}\n"}), (0, ""))

    def test_names_each_unpinned_from_under_any_dockerfile_name(self) -> None:
        names = ("a/Dockerfile", "b.Dockerfile", "Dockerfile.dev", "c/Containerfile")
        status, err = self.run_gate({name: "FROM a:1\n" for name in names})
        self.assertEqual(status, 1)
        for name in names:
            self.assertIn(f"{name}:1: FROM a:1 ", err)

    def test_finding_nothing_to_check_fails(self) -> None:
        self.assertEqual(self.run_gate({"README.md": "FROM a:1\n"})[0], 1)


if __name__ == "__main__":
    unittest.main()
