"""Exercise the merge driver's CLI with each tracked list format."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
FORMATS = {
    "scripts/ci/test-removal-justifications.txt": ("# Removals\n", "crate {key}::test | removed | {value}\n"),
    "scripts/ci/source_text_guard_allowlist.txt": ("# Guards\n# Rows\n", "crate {key}::test | lexer | {value}\n"),
    "scripts/ci/rust_test_relocations.txt": (
        "# Relocations\n", "crate src/old.rs {key}::test crate src/{value}.rs next_{key}::test\n"),
    "scripts/ci/test_wait_allowlist.txt": ("# Waits\n", "src/{key}.rs\n"),
}


class ListMergeDriverTest(unittest.TestCase):
    def test_wait_allowlist_single_pass(self):
        with patch.object(sys, "path", [str(ROOT / "scripts/ci"), *sys.path]):
            from list_merge import GuardError, parse
            from rust_test_sources import WAIT_ALLOWLIST, parse_wait_allowlist

        class CountedText(str):
            splits = 0

            def splitlines(self, keepends=False):
                self.splits += 1
                return super().splitlines(keepends)

        valid = CountedText("  # Waits\r\n\t\r\n src/b.rs \t\r\nsrc/a.rs")
        self.assertEqual(parse(WAIT_ALLOWLIST, valid, "ours"),
                         {"src/b.rs": " src/b.rs \t", "src/a.rs": "src/a.rs"})
        invalid = CountedText(valid + "\n src/a.rs \n  # see #8895\nsrc/b.rs\n")
        problems = [
            f"{WAIT_ALLOWLIST}:5 duplicate entry src/a.rs",
            f"{WAIT_ALLOWLIST}:6 comment names an issue number",
            f"{WAIT_ALLOWLIST}:7 duplicate entry src/b.rs",
        ]
        with self.assertRaises(GuardError) as error:
            parse(WAIT_ALLOWLIST, invalid, "ours")
        self.assertEqual(str(error.exception), "ours: " + "\n".join(problems))
        self.assertEqual(parse_wait_allowlist(str(invalid)),
                         (["src/b.rs", "src/a.rs", "src/a.rs", "src/b.rs"], problems))
        self.assertEqual((valid.splits, invalid.splits), (1, 1))

    def test_three_way_row_contract(self):
        for path, (header, pattern) in FORMATS.items():
            def row(key, value="base"):
                return pattern.format(key=key, value=value)

            cases = {
                "additions, deletion and sorting": (
                    row("c") + row("b"), row("d") + row("c"), row("a") + row("b") + row("c"),
                    row("a") + row("c") + row("d")),
                "exact duplicates": ("", row("a") * 2, row("a"), row("a")),
                "same edit": (row("a"), row("a", "Same"), row("a", "Same"), row("a", "Same")),
                "deletion versus edit": (row("a"), "", row("a", "Changed"), ""),
            }
            if "{value}" in pattern:
                cases["different edits"] = (row("a"), row("a", "Left"), row("a", "Right"), None)

            for case, (base, ours, theirs, expected) in cases.items():
                with self.subTest(path=path, case=case), tempfile.TemporaryDirectory() as directory:
                    inputs = [Path(directory) / side for side in ("base", "ours", "theirs")]
                    for file, content in zip(inputs, (base, ours, theirs), strict=True):
                        file.write_text(header + content, encoding="utf-8")
                    result = subprocess.run(
                        [sys.executable, str(ROOT / "scripts/ci/list_merge.py"), *inputs, path],
                        capture_output=True, text=True,
                    )
                    if expected is None:
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertIn("different edits", result.stderr)
                        expected = ours
                    else:
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertEqual(inputs[1].read_bytes(), (header + expected).encode("utf-8"))


class RegisteredLaneMergeTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(sys, "path", [str(ROOT / "scripts"), *sys.path]))
        self.enterContext(patch.dict(os.environ, {
            **{name: value for name, value in os.environ.items() if not name.startswith("GIT_")},
            "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "lane", "GIT_AUTHOR_EMAIL": "lane@example.invalid",
            "GIT_COMMITTER_NAME": "lane", "GIT_COMMITTER_EMAIL": "lane@example.invalid",
        }, clear=True))
        import lane_host_adapter
        self.adapter = lane_host_adapter

    def advance(self, path, base, ours, theirs, attributes=True):
        directory = self.enterContext(tempfile.TemporaryDirectory())
        origin, tree = Path(directory) / "origin", Path(directory) / "lane"
        git = self.adapter.git
        subprocess.run(["git", "init", "-q", "-b", "main", str(origin)], check=True)

        def commit(root, content):
            file = root / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(content, encoding="utf-8")
            git(root, "add", "--all")
            git(root, "commit", "-m", "change")

        if attributes:
            (origin / ".gitattributes").write_bytes((ROOT / ".gitattributes").read_bytes())
        commit(origin, base)
        subprocess.run(["git", "clone", "-q", str(origin), str(tree)], check=True)
        git(tree, "checkout", "-b", "lane")
        commit(origin, theirs)
        git(tree, "fetch", "origin")
        (tree / path).write_text(ours, encoding="utf-8")
        (tree / "wip.txt").write_text("unfinished\n", encoding="utf-8")
        expected = git(origin, "rev-parse", "HEAD")
        error = None
        try:
            self.adapter.advance(tree, "origin/main", expected, 7438)
        except ValueError as refused:
            error = str(refused)
        self.assertEqual(git(tree, "status", "--porcelain"), "")
        self.assertFalse((tree / ".git/MERGE_HEAD").exists())
        self.assertEqual((tree / "wip.txt").read_text(encoding="utf-8"), "unfinished\n")
        self.assertIn("WIP Refs #7438", git(tree, "log", "--format=%s").splitlines())
        merged = subprocess.run(["git", "-C", str(tree), "merge-base", "--is-ancestor", expected, "HEAD"])
        self.assertEqual(merged.returncode == 0, error is None)
        return (tree / path).read_text(encoding="utf-8"), error

    def test_unregistered_clone_keeps_independent_rows(self):
        for path, (header, pattern) in FORMATS.items():
            with self.subTest(path=path):
                base, ours, theirs = (pattern.format(key=key, value="base") for key in "abc")
                merged, error = self.advance(path, header + base, header + base + ours, header + base + theirs)
                self.assertIsNone(error)
                self.assertEqual(merged, header + base + ours + theirs)

    def test_conflicting_edits_are_refused(self):
        path = "scripts/ci/test-removal-justifications.txt"
        header, pattern = FORMATS[path]
        cases = {
            path: [header + pattern.format(key="a", value=value) for value in ("base", "Left", "Right")],
            "src/lib.rs": ["fn base() {}\n", "fn left() {}\n", "fn right() {}\n"],
        }
        for file, (base, ours, theirs) in cases.items():
            with self.subTest(path=file):
                content, error = self.advance(file, base, ours, theirs)
                self.assertEqual(error, f"could not merge origin/main; conflicts: {file}")
                self.assertEqual(content, ours)

    def test_other_repository_uses_plain_merge(self):
        path = "scripts/ci/test_wait_allowlist.txt"
        merged, error = self.advance(path, "b\nm\na\n", "ours\nb\nm\na\n", "b\nm\na\ntheirs\n", False)
        self.assertIsNone(error)
        self.assertEqual(merged, "ours\nb\nm\na\ntheirs\n")
        content, error = self.advance(path, "a\n", "a\nb\n", "a\nc\n", False)
        self.assertEqual(error, f"could not merge origin/main; conflicts: {path}")
        self.assertEqual(content, "a\nb\n")
