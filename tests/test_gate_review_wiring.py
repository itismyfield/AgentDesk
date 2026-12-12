from __future__ import annotations

import os
import json
from fnmatch import fnmatchcase
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import yaml

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import generate_inventory_docs as inventory
from check_generated_doc_drift import GENERATED_DOCS as DOCS
from scripts.ci.script_check_registry import registry_text

ROOT = Path(__file__).resolve().parents[1]


class GateReviewWiring(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.git("init", "-q")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.test")
        for path in DOCS:
            self.write(path, "committed\n")
        self.write("docs/generated/manual.md", "manual\n")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.base = self.git("rev-parse", "HEAD").stdout.strip()

    def git(self, *args):
        return subprocess.run(["git", "-C", str(self.root), *args],
                              check=True, capture_output=True, text=True)

    def write(self, path, text):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def drift(self, root=None):
        return subprocess.run([sys.executable, str(ROOT / "scripts/check_generated_doc_drift.py"),
                               "--repo-root", str(root or self.root)], capture_output=True, text=True)

    def test_drift_warns_with_candidate_and_exact_files(self):
        self.write(DOCS[3], "regenerated\n")
        result = self.drift()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("::warning", result.stdout)
        self.assertIn(DOCS[3], result.stdout)
        self.assertIn(self.base, result.stdout)
        self.assertEqual(self.git("rev-parse", "HEAD").stdout.strip(), self.base)

    def test_manual_generated_directory_file_is_outside_drift_scope(self):
        self.write("docs/generated/manual.md", "changed manual text\n")
        result = self.drift()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("::warning", result.stdout)

    def test_git_exception_is_failure(self):
        result = self.drift(self.root / "absent")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("::warning", result.stdout)

    def test_diff_exception_is_not_classified_as_drift(self):
        probe = self.root / "bin/git"
        probe.parent.mkdir()
        probe.write_text("#!/bin/sh\ncase \"$3\" in\nrev-parse) echo " + self.base +
                         ";;\n*) echo 'fixture git diff crashed' >&2; exit 128;;\nesac\n")
        probe.chmod(0o755)
        result = subprocess.run([sys.executable, str(ROOT / "scripts/check_generated_doc_drift.py"),
                                 "--repo-root", str(self.root)], capture_output=True, text=True,
                                env={**os.environ, "PATH": f"{probe.parent}:{os.environ['PATH']}"})
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("::warning", result.stdout)
        self.assertIn("fixture git diff crashed", result.stderr)

    def test_main_push_regenerates_only_owned_docs(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/regen-docs.yml").read_text())
        triggers = workflow.get("on", workflow.get(True))
        self.assertIn("push", triggers)
        self.assertEqual(triggers["push"]["branches"], ["main"])
        paths = triggers["push"]["paths"]
        self.assertTrue({"src/**", "docs/data/**", "docs/user-feature-map.rows.yaml",
                         "tests/e2e/tui_relay/scenarios/**"}.issubset(paths))
        self.assertEqual(workflow["concurrency"], {"group": "regen-docs-main", "cancel-in-progress": True})
        self.assertEqual(workflow["permissions"], {"contents": "write", "pull-requests": "write"})
        steps = workflow["jobs"]["regen"]["steps"]
        checkout = next(step for step in steps if step.get("uses", "").startswith("actions/checkout@"))
        self.assertEqual(checkout["with"]["ref"], "main")
        commands = "\n".join(step.get("run", "") for step in steps)
        for generator in ("inventory_docs", "cli_reference", "env_reference", "user_feature_map"):
            script = f"scripts/generate_{generator}.py"
            self.assertIn(script, paths)
            self.assertIn(f"python3 {script}", commands)
        self.assertIn("--review-docs-only --sync-giant-docs", commands)
        self.assertIn("generate_user_feature_map.py --write --base-ref HEAD", commands)
        self.assertIn("gh pr create --base main", commands)
        self.assertNotIn("gh pr merge", commands)
        self.assertNotIn("--force", commands)
        self.assertIn('git push origin "HEAD:refs/heads/$branch"', commands)
        self.assertIn('branch="regen-docs/${DOCS_BASE:0:12}-$patch"', commands)
        self.assertEqual(steps[-1]["if"], "steps.drift.outputs.has_drift == 'true'")
        self.assertEqual(steps[-1]["env"]["GH_TOKEN"], "${{ github.token }}")
        self.assertNotIn("--admin", commands)
        owned = {*DOCS, "docs/agent-maintenance/change-surfaces.md", "docs/user-feature-map.md"}
        self.assertFalse(any(fnmatchcase(path, pattern) for path in owned for pattern in paths))
        drift = next(step for step in steps if step.get("id") == "drift")
        output = self.root / "output"
        for path in owned:
            self.write(path, "regenerated\n")
        self.write("docs/generated/manual.md", "manual change\n")
        for expected in ("true", "false"):
            subprocess.run(["bash", "-c", drift["run"]], cwd=self.root, check=True,
                           env={**os.environ, "GITHUB_OUTPUT": str(output)})
            self.assertEqual(output.read_text().splitlines()[-1], f"has_drift={expected}")
            staged = self.git("diff", "--cached", "--name-only").stdout.splitlines()
            self.assertEqual(set(staged), owned if expected == "true" else set())
            if staged:
                self.git("commit", "-qm", "refresh")

    def test_weekly_regeneration_git_failure_is_fatal(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/regen-docs.yml").read_text())
        step = next(step for step in workflow["jobs"]["regen"]["steps"] if step.get("id") == "drift")
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(["bash", "-c", step["run"]], cwd=tmp,
                                    env={**os.environ, "GITHUB_OUTPUT": str(Path(tmp) / "output")},
                                    capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)

    def test_audit_shard_runs_severity_harness_regressions(self):
        source = registry_text(ROOT).splitlines()
        start = source.index('if run_check cargo "Maintainability audit tests"; then') + 1
        body = "\n".join(source[start:source.index("fi", start)])
        self.write("tests/__init__.py", "")
        self.write("tests/test_audit_maintainability.py", """import unittest
class FooterViewWritesCheck(unittest.TestCase):
    def test_fixture(self): pass
class GiantFileRatchetCheck(unittest.TestCase):
    def test_fixture(self): pass
class HarnessCli(unittest.TestCase):
    def test_warning_blocker_regression(self): self.fail('severity harness executed')
""")
        result = subprocess.run(["bash", "-euo", "pipefail", "-c", body], cwd=self.root,
                                env={**os.environ, "PYTHON": sys.executable},
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("severity harness executed", result.stderr)

    def hook(self, *, fail=False):
        for path in (".githooks/pre-push", "scripts/resolve-python-runner.sh"):
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / path, target)
        shutil.copyfile(ROOT / "scripts/check_generated_doc_drift.py",
                        self.root / "scripts/check_generated_doc_drift.py")
        for generator, targets in (("inventory_docs", DOCS[:3]),
                                   ("env_reference", DOCS[3:4]),
                                   ("cli_reference", DOCS[4:])):
            body = "raise RuntimeError('fixture scanner crashed')\n" if fail else (
                "from pathlib import Path\n" +
                "\n".join(f"Path({path!r}).write_text('regenerated\\n')" for path in targets))
            self.write(f"scripts/generate_{generator}.py", body)
        self.write("src/lib.rs", "fn changed() {}\n")
        self.git("add", ".")
        self.git("commit", "-qm", "change source")
        head = self.git("rev-parse", "HEAD").stdout.strip()
        result = subprocess.run(["bash", str(self.root / ".githooks/pre-push")],
                                input=f"refs/heads/topic {head} refs/heads/topic {self.base}\n",
                                cwd=self.root, env={**os.environ, "PYTHON": sys.executable,
                                                   "GIT_AUTO_REGEN_DOCS": "0"},
                                capture_output=True, text=True)
        return head, result

    def test_push_hook_warns_without_amending_or_staging(self):
        head, result = self.hook()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("::warning", result.stdout)
        self.assertEqual(self.git("rev-parse", "HEAD").stdout.strip(), head)
        self.assertEqual(self.git("diff", "--cached", "--name-only").stdout, "")
        self.assertEqual(set(self.git("diff", "--name-only").stdout.splitlines()), set(DOCS))

    def test_push_hook_generator_exception_fails(self):
        head, result = self.hook(fail=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("fixture scanner crashed", result.stderr + result.stdout)
        self.assertEqual(self.git("rev-parse", "HEAD").stdout.strip(), head)

    def real_generator_fixture(self, *, existing_snapshots):
        for relative in (".githooks/pre-push", "scripts/resolve-python-runner.sh",
                         "scripts/check_generated_doc_drift.py", "scripts/generate_inventory_docs.py",
                         "scripts/generate_env_reference.py", "scripts/generate_cli_reference.py",
                         "scripts/env_descriptions.py", "scripts/rust_lex.py", "scripts/rust_cfg.py"):
            target = self.root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, target)
        for name in inventory.TOP_LEVEL_MODULE_PURPOSES:
            if name.endswith("/"):
                (self.root / "src" / name).mkdir(parents=True, exist_ok=True)
            else:
                self.write("src/" + name, "")
        self.write("src/lib.rs", "pub mod server;\npub mod cli;\n")
        self.write("src/server/mod.rs", "pub mod routes;\npub mod worker_registry;\n")
        self.write("src/server/routes/mod.rs",
                   "pub fn compose_api_router() -> Router { Router::new().merge(fixture::router()) }\n")
        self.write("src/server/routes/fixture.rs", """pub fn router() -> Router {
    Router::new().route("/fixture", get(handler))
}
async fn handler() {}
""")
        self.write("src/server/web_surface.rs", "pub fn router() -> Router { Router::new() }\n")
        self.write("src/server/worker_registry.rs", "pub(crate) const WORKER_SPECS: &[WorkerSpec] = [\n];\n")
        self.write("src/cli/mod.rs", "pub mod args;\n")
        self.write("src/cli/args.rs", """#[derive(Parser)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}
#[derive(Subcommand)]
pub enum Commands { Fixture }
""")
        self.write("scripts/giant_file_registry.toml",
                   "grandfathered = []\ngrandfathered_baseline_paths = []\n")
        self.write("scripts/giant_file_closed_issue_transition_list.txt", "")
        self.write("scripts/giant_file_issue_metadata.json", json.dumps({
            "schema_version": 2, "refreshed_at": "2026-10-13T00:00:00Z", "issues": [],
            "ratchets": {name: 0 for name in inventory.GIANT_FILE_ISSUE_RATCHET_KEYS},
        }))
        self.write("ARCHITECTURE.md", "\n".join(("# Reviewed architecture", "",
                   inventory.ARCHITECTURE_SRC_TREE_START, "stale", inventory.ARCHITECTURE_SRC_TREE_END,
                   inventory.ARCHITECTURE_TOP_LEVEL_MAP_START, "stale",
                   inventory.ARCHITECTURE_TOP_LEVEL_MAP_END, "")))
        self.write("docs/agent-maintenance/change-surfaces.md", "manual\n")
        for name in DOCS[1:]:
            self.write(name, "stale\n")
        if existing_snapshots:
            for name in ("module-inventory.md", "giant-file-registry.md"):
                self.write("docs/generated/" + name, "preserve checkout-local snapshot\n")
        self.git("add", ".")
        self.git("commit", "-qm", "real generator fixture")

    def all_file_bytes(self):
        return {path.relative_to(self.root).as_posix(): path.read_bytes()
                for path in self.root.rglob("*")
                if path.is_file() and ".git" not in path.relative_to(self.root).parts}

    def assert_real_output_scope(self, *, weekly):
        for existing in (False, True):
            with self.subTest(existing_snapshots=existing):
                self.real_generator_fixture(existing_snapshots=existing)
                before = self.all_file_bytes()
                env = {**os.environ, "PYTHON": sys.executable, "PYTHONDONTWRITEBYTECODE": "1"}
                if weekly:
                    workflow = yaml.safe_load((ROOT / ".github/workflows/regen-docs.yml").read_text())
                    step = next(step for step in workflow["jobs"]["regen"]["steps"]
                                if step.get("name") == "Generate inventory docs")
                    result = subprocess.run(["bash", "-euo", "pipefail", "-c", step["run"]],
                                            cwd=self.root, env=env, capture_output=True, text=True)
                else:
                    head = self.git("rev-parse", "HEAD").stdout.strip()
                    result = subprocess.run(["bash", str(self.root / ".githooks/pre-push")],
                                            input=f"refs/heads/topic {head} refs/heads/topic {self.base}\n",
                                            cwd=self.root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                after = self.all_file_bytes()
                changed = {path for path in before.keys() | after.keys()
                           if before.get(path) != after.get(path)}
                expected = set(DOCS)
                if weekly:
                    expected.add("docs/agent-maintenance/change-surfaces.md")
                self.assertEqual(changed, expected, result.stdout)
                self.assertEqual(self.git("diff", "--cached", "--name-only").stdout, "")

    def test_push_hook_real_generators_write_only_five_docs(self):
        self.assert_real_output_scope(weekly=False)

    def test_weekly_real_generators_write_only_inventory_and_reference_docs(self):
        self.assert_real_output_scope(weekly=True)

    def test_document_only_push_warns_for_each_generated_path_without_changing_head(self):
        self.real_generator_fixture(existing_snapshots=True)
        env = {**os.environ, "PYTHON": sys.executable, "PYTHONDONTWRITEBYTECODE": "1"}
        for script, args in (("inventory_docs", ["--review-docs-only"]),
                             ("env_reference", []), ("cli_reference", [])):
            subprocess.run([sys.executable, f"scripts/generate_{script}.py", *args],
                           cwd=self.root, env=env, check=True, capture_output=True, text=True)
        self.git("add", ".")
        self.git("commit", "-qm", "synchronized generated docs")
        for path in DOCS:
            with self.subTest(path=path):
                base = self.git("rev-parse", "HEAD").stdout.strip()
                original = (self.root / path).read_bytes()
                content = original.decode()
                if path == "ARCHITECTURE.md":
                    content = content.replace(inventory.ARCHITECTURE_SRC_TREE_START,
                                              inventory.ARCHITECTURE_SRC_TREE_START + "\nmanual generated drift", 1)
                else:
                    content += "\nmanual generated drift\n"
                self.write(path, content)
                self.git("add", path)
                self.git("commit", "-qm", "document-only change")
                head = self.git("rev-parse", "HEAD").stdout.strip()
                self.assertEqual(self.git("diff", "--name-only", base, head).stdout.strip(), path)
                before = self.all_file_bytes()
                result = subprocess.run(["bash", str(self.root / ".githooks/pre-push")],
                                        input=f"refs/heads/topic {head} refs/heads/topic {base}\n",
                                        cwd=self.root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                self.assertIn("::warning", result.stdout)
                self.assertIn(head, result.stdout)
                self.assertEqual(self.git("rev-parse", "HEAD").stdout.strip(), head)
                self.assertEqual(self.git("diff", "--cached", "--name-only").stdout, "")
                self.assertEqual((self.root / path).read_bytes(), original)
                after = self.all_file_bytes()
                self.assertEqual({name for name in before.keys() | after.keys()
                                  if before.get(name) != after.get(name)}, {path})
                self.git("add", path)
                self.git("commit", "-qm", "generator correction")

    def test_manual_document_only_push_does_not_trigger_generation(self):
        self.real_generator_fixture(existing_snapshots=True)
        base = self.git("rev-parse", "HEAD").stdout.strip()
        self.write("docs/generated/manual.md", "manual document-only change\n")
        self.git("add", "docs/generated/manual.md")
        self.git("commit", "-qm", "manual document-only change")
        head = self.git("rev-parse", "HEAD").stdout.strip()
        before = self.all_file_bytes()
        result = subprocess.run(["bash", str(self.root / ".githooks/pre-push")],
                                input=f"refs/heads/topic {head} refs/heads/topic {base}\n",
                                cwd=self.root, env={**os.environ, "PYTHON": sys.executable},
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("::warning", result.stdout)
        self.assertEqual(self.git("rev-parse", "HEAD").stdout.strip(), head)
        self.assertEqual(self.all_file_bytes(), before)


if __name__ == "__main__":
    unittest.main()
