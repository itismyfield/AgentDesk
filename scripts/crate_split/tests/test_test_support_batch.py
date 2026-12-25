import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts.crate_split.tests.test_test_support import Fixture, verify


class ExtractBatch(unittest.TestCase):
    def test_extract_queries_paths_once_per_commit(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        fx = Fixture(tmp.name)
        bundle = fx.repo / verify.BUNDLES
        bundle.write_text("[]\n")
        (fx.repo / "README.md").write_text("unselected\n")
        base = fx.commit("add bundles")
        bundle.unlink()
        crate_file = fx.repo / "crates/fixture.txt"
        crate_file.parent.mkdir()
        crate_file.write_text("head\n")
        head = fx.commit("replace bundles with a crate")

        common = {"Cargo.toml", "src/lib.rs", "src/core.rs", "src/app.rs", "src/decoy.rs",
                  "scripts/crate_split/partition.json", verify.EXCLUDE}
        for sha, extra, contents in ((base, verify.BUNDLES, "[]\n"), (head, "crates/fixture.txt", "head\n")):
            with self.subTest(commit=sha):
                dest = Path(tmp.name) / sha
                dest.mkdir()
                with mock.patch.object(subprocess, "run", wraps=subprocess.run) as run:
                    verify.extract(fx.repo, sha, dest)
                files = {path.relative_to(dest).as_posix() for path in dest.rglob("*") if path.is_file()}
                self.assertEqual(files, common | {extra})
                self.assertEqual((dest / extra).read_text(), contents)
                self.assertEqual(sum("ls-tree" in call.args[0] for call in run.call_args_list), 1)


if __name__ == "__main__":
    unittest.main()
