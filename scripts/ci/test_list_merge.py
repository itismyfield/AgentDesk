"""Exercise the merge driver's CLI with each tracked list format."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
FORMATS = {
    "docs/statecharts/expected.tsv": ("# Configs\n", "{key}.cfg\tModel\t{value}\n"),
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
