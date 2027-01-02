import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
ROUTE = "docs/generated/route-inventory.md"
WORKER = "docs/generated/worker-inventory.md"


class InventoryMergeDriverTest(unittest.TestCase):
    def test_read_only_merges_preserve_worktree(self):
        for command in ("merge-tree", "log"):
            with self.subTest(command=command), tempfile.TemporaryDirectory() as directory:
                repo = Path(directory)

                def git(*args):
                    return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()

                git("init", "-q", "-b", "main")
                git("config", "user.name", "Inventory Test")
                git("config", "user.email", "inventory@example.invalid")
                shutil.copy(ROOT / ".gitattributes", repo)
                scripts = repo / "scripts"
                scripts.mkdir()
                for name in ("setup-merge-drivers.sh", "git-merge-regen-inventory.sh",
                             "rust_cfg.py", "rust_lex.py"):
                    shutil.copy(ROOT / "scripts" / name, scripts)
                shutil.copy(ROOT / "scripts/generate_inventory_docs.py", scripts / "inventory.py")
                (scripts / "generate_inventory_docs.py").write_text(
                    "import inventory as inv\n"
                    "inv.generated_documents = lambda: {\n"
                    f"    inv.REPO_ROOT / {ROUTE!r}: 'generated route\\n',\n"
                    f"    inv.REPO_ROOT / {WORKER!r}: 'generated worker\\n',\n"
                    "    inv.ARCHITECTURE_DOC: 'generated architecture\\n',\n"
                    "}\n"
                    "raise SystemExit(inv.main())\n"
                )
                subprocess.check_output(["bash", "scripts/setup-merge-drivers.sh"], cwd=repo)
                (repo / ROUTE).parent.mkdir(parents=True)
                (repo / ROUTE).write_text("base\n")
                (repo / WORKER).write_text("tracked worker\n")
                git("add", ".")
                git("commit", "-qm", "base")
                git("checkout", "-qb", "other")
                (repo / ROUTE).write_text("other\n")
                git("commit", "-qam", "other")
                git("checkout", "-q", "main")
                (repo / ROUTE).write_text("main\n")
                git("commit", "-qam", "main")
                (repo / WORKER).write_text("local worker edits\n")

                def snapshot():
                    return ((repo / ROUTE).read_bytes(), (repo / WORKER).read_bytes(),
                            git("status", "--porcelain", "--untracked-files=all"))

                before = snapshot()
                if command == "merge-tree":
                    tree = git("merge-tree", "--write-tree", "main", "other").splitlines()[-1]
                    self.assertEqual(git("show", f"{tree}:{ROUTE}"), "generated route")
                else:
                    merge = git("commit-tree", "HEAD^{tree}", "-p", "main", "-p", "other", "-m", "merge")
                    self.assertIn("-generated route", git("log", "-1", "--remerge-diff", "--format=", merge))
                self.assertEqual(snapshot(), before)
