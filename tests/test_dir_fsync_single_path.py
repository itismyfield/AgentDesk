import tempfile
import unittest
from pathlib import Path

from scripts.check_dir_fsync_single_path import audit

CANONICAL = "src/domain/file_sync.rs"
HELPER = '    fs::File::open(parent.unwrap_or_else(|| Path::new(".")))?.sync_all()\n'


def tree(files: dict[str, str]) -> Path:
    root = Path(tempfile.mkdtemp())
    for relative, text in {CANONICAL: HELPER, **files}.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return root


class DirFsyncSinglePathTests(unittest.TestCase):
    def test_repository_has_exactly_the_canonical_helper(self):
        self.assertEqual(audit(Path(__file__).resolve().parents[1]), [])

    def test_inline_copies_are_rejected(self):
        for text in (
            "        File::open(parent)?.sync_all()?;\n",
            '        let directory =\n            std::fs::File::open(parent).map_err(|err| format!("{err}"))?;\n'
            '        sync_atomic_file(&directory, label, "parent")\n',
            "    let d = std::fs::File::open(\n        parent,\n    )?;\n    d.sync_all()?;\n",
            "    let d = File::open(&root)?;\n    d.sync_data()?;\n",
            "    OpenOptions::new().read(true).open(parent)?.sync_all()?;\n",
        ):
            with self.subTest(text=text):
                findings = audit(tree({"src/server/drift.rs": text}))
                self.assertEqual(len(findings), 1)
                self.assertIn("src/server/drift.rs", findings[0])


if __name__ == "__main__":
    unittest.main()
