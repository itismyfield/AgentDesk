"""Exercise the merge driver's CLI with each tracked list format."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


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
