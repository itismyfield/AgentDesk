"""Merged documentation policy, real Git fixtures and required CI execution contracts."""
from __future__ import annotations

import ast
from contextlib import ExitStack
from copy import deepcopy
from functools import partial
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import yaml

from scripts.ci.check_action_pins import pinned_action

from scripts.ci.script_check_registry import registry_text
from scripts.ci.test_list_merge import FORMATS
from tests.test_list_merge_guard import REASONS, install_guard

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/landing/regen_after_merge.py"
sys.path.insert(0, str(SCRIPT.parent))
SPEC = importlib.util.spec_from_file_location("landing_regen", SCRIPT)
REGEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(REGEN)


def block(name: str, body: str = "base") -> str:
    return f"<!-- BEGIN GENERATED: {name} -->\n{body}\n<!-- END GENERATED: {name} -->\n"


class LandingRegeneration(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        temp = tempfile.TemporaryDirectory(prefix="landing-seed-")
        cls.addClassCleanup(temp.cleanup)
        cls.seed_root = Path(temp.name).resolve()
        seed = cls()
        seed.root = cls.seed_root
        cls.base = seed.prepare_base()

    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="landing-regen-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        shutil.copytree(self.seed_root, self.root, dirs_exist_ok=True)
        self.count = 0

    def prepare_base(self) -> str:
        self.git("init", "-b", "main")
        self.git("config", "user.name", "Landing fixture")
        self.git("config", "user.email", "landing@example.invalid")
        self.write("ARCHITECTURE.md", "manual header\n" + "stable prefix\n" * 8 + block("SRC TREE") + "manual middle\n" * 8
                   + block("TOP LEVEL MODULE MAP") + "stable suffix\n" * 8 + "manual footer\n")
        self.write("docs/agent-maintenance/change-surfaces.md", "manual giant\n" + block("GIANT PATHS"))
        for name in REGEN.WHOLE_FILES:
            self.write(name, "base\n")
        self.write("scripts/check_crate_cfg_test.py", "")
        self.write("scripts/check_cfg_not_test_ratchet.py", "")
        self.write("scripts/check_try_get_swallow_ratchet.py", "")
        self.write("scripts/check_dead_code_allow_ratchet.py", "")
        self.write("scripts/check_error_string_ratchet.py", "")
        self.write("docs/architecture/layers.md", "manual layers\n")
        self.write("docs/generated/README.md", "manual readme\n")
        self.write(".gitattributes", "docs/generated/route-inventory.md merge=regen-inventory\n")
        generator = '''from pathlib import Path
import re
for name in ('ARCHITECTURE.md', 'docs/agent-maintenance/change-surfaces.md'):
    p=Path(name)
    p.write_text(re.sub(r'(<!-- BEGIN GENERATED: [^>]+ -->)\\n.*?(<!-- END GENERATED: [^>]+ -->)',
                        r'\\1\\ncanonical\\n\\2', p.read_text(), flags=re.S))
for name in ('route-inventory', 'worker-inventory', 'env-reference', 'cli-reference'):
    Path('docs/generated/'+name+'.md').write_text('canonical\\n')
'''
        self.write("scripts/generate_inventory_docs.py", generator)
        self.write("scripts/generate_env_reference.py", "")
        self.write("scripts/generate_cli_reference.py", "")
        self.write("scripts/generate_user_feature_map.py", """
from argparse import ArgumentParser
from pathlib import Path
parser = ArgumentParser()
parser.add_argument('--write', action='store_true', required=True)
parser.add_argument('--base-ref', required=True)
parser.add_argument('--markdown-output', type=Path, required=True)
parser.parse_args().markdown_output.write_text('canonical\\n')
""")
        self.write("docs/e2e-continuous/bundles.schema1.json", json.dumps({
            "execution_contract": {"missing_precondition_witness": "UNEVALUABLE"},
            "scenario_catalog": {"old": {}},
        }) + "\n")
        self.write("scripts/e2e/generate_continuous_catalog.py", '''import json
from pathlib import Path
p=Path('docs/e2e-continuous/bundles.schema1.json')
data=json.loads(p.read_text())
data['scenario_catalog']={'current': {}}
p.write_text(json.dumps(data)+'\\n')
''')
        self.git("add", ".")
        self.git("commit", "-m", "base")
        return self.git("rev-parse", "HEAD").stdout.strip()

    def write(self, name: str, value: str) -> None:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value)

    def git(self, *args: str, expected: int = 0) -> subprocess.CompletedProcess:
        done = subprocess.run(["git", *args], cwd=self.root, text=True, capture_output=True)
        self.assertEqual(done.returncode, expected, done.stdout + done.stderr)
        return done

    def run_regen(self, expected: int = 0, check: bool = False, check_merge: bool = False,
                  pr_head: bool = False) -> dict:
        self.count += 1
        artifact = self.root / f"artifacts/{self.count}"
        done = subprocess.run([sys.executable, str(SCRIPT), "--worktree", str(self.root),
                               "--artifact-dir", str(artifact), *(["--check"] if check else []),
                               *(["--check-merge"] if check_merge else []), *(["--pr-head"] if pr_head else [])],
                              text=True, capture_output=True)
        self.assertEqual(done.returncode, expected, done.stdout + done.stderr)
        report = json.loads((artifact / "manifest.json").read_text())
        self.assertEqual(report["exit_code"], expected)
        return report

    def merge_fixture(self, manual_conflict: bool = False) -> None:
        self.git("switch", "-c", "ours")
        for name in ("ARCHITECTURE.md", "docs/generated/route-inventory.md"):
            p = self.root / name
            p.write_text(p.read_text().replace("base", "ours"))
        p = self.root / "ARCHITECTURE.md"
        p.write_text(p.read_text().replace("manual header", "ours header"))
        self.git("commit", "-am", "ours")
        self.git("switch", "-c", "theirs", self.base)
        for name in ("ARCHITECTURE.md", "docs/generated/route-inventory.md"):
            p = self.root / name
            p.write_text(p.read_text().replace("base", "theirs"))
        p = self.root / "ARCHITECTURE.md"
        p.write_text(p.read_text().replace("manual header" if manual_conflict else "manual footer",
                                          "theirs header" if manual_conflict else "theirs footer"))
        self.git("commit", "-am", "theirs")
        self.git("switch", "ours")
        self.git("merge", "--no-commit", "theirs", expected=1)

    def test_base_commit_is_reused_by_isolated_copies(self) -> None:
        first, second = type(self)(), type(self)()
        with ExitStack() as cleanups:
            with patch.object(subprocess, "run", wraps=subprocess.run) as run:
                for case in (first, second):
                    cleanups.callback(case.doCleanups)
                    case.setUp()
            commands = [call.args[0][1] for call in run.call_args_list if call.args[0][0] == "git"]
            self.assertEqual((commands.count("init"), commands.count("commit")), (0, 0))
            name = "ARCHITECTURE.md"
            original = (self.root / name).read_bytes()
            for path in (name, ".git/index", ".git/config", ".git/HEAD"):
                self.assertFalse((first.root / path).samefile(second.root / path))
            first.git("config", "user.name", "First fixture")
            first.write(name, "committed")
            first.git("commit", "-am", "first change")
            first.write(name, "staged")
            first.git("add", name)
            first.count += 1
            first.write(f"artifacts/{first.count}/manifest.json", "{}")
            self.assertNotEqual(first.git("rev-parse", "HEAD").stdout.strip(), self.base)
            self.assertEqual(second.base, self.base)
            self.assertEqual(second.git("rev-parse", "HEAD").stdout.strip(), self.base)
            self.assertEqual(second.git("status", "--porcelain").stdout, "")
            self.assertEqual(second.git("config", "user.name").stdout.strip(), "Landing fixture")
            self.assertEqual((second.root / name).read_bytes(), original)
            self.assertFalse((second.root / "artifacts").exists())
            self.assertEqual(second.count, 0)
        self.assertFalse(first.root.exists())
        self.assertFalse(second.root.exists())
        self.assertEqual((self.seed_root / name).read_bytes(), original)

    def test_generated_conflict_preserves_both_manual_edits_and_rerun_bytes(self) -> None:
        self.merge_fixture()
        report = self.run_regen()
        self.assertEqual(report["status"], "REGEN_OK")
        text = (self.root / "ARCHITECTURE.md").read_text()
        for phrase in ("ours header", "theirs footer", "canonical"):
            self.assertIn(phrase, text)
        self.assertEqual(self.git("diff", "--name-only", "--diff-filter=U").stdout, "")
        before = REGEN.snapshot(self.root)
        self.run_regen()
        self.assertEqual(REGEN.snapshot(self.root), before)
        self.assertEqual((self.root / "artifacts/2/regeneration.diff").read_bytes(), b"")
        self.assertIn("<<<<<<<", (self.root / "artifacts/1/regeneration.diff").read_text())
        self.assertEqual((self.root / "docs/architecture/layers.md").read_text(), "manual layers\n")

    def test_landing_prunes_production_cfg_baseline(self) -> None:
        name = "scripts/cfg_not_test_baseline.json"
        checker = "scripts/check_cfg_not_test_ratchet.py"
        self.assertIn(name, REGEN.WHOLE_FILES)
        for script in (checker, "scripts/ci/rust_include_reads.py", "scripts/rust_lex.py"):
            self.write(script, (ROOT / script).read_text())
        self.write(name, json.dumps({"src/test.rs": 1}))
        self.write("src/test.rs", "#[cfg(not(test))] fn production() {}")
        self.git("add", "scripts", "src")
        self.git("commit", "-m", "initial production cfg")
        self.write("src/test.rs", "fn shared() {}")
        self.git("commit", "-am", "remove production cfg")
        with patch.dict(os.environ, TEST_LANE_BASELINE_REF="HEAD^1"):
            report = self.run_regen()
        self.assertIn([checker, "--prune"], report["commands"])
        self.assertEqual(json.loads((self.root / name).read_text()), {})

    def test_landing_prunes_merged_try_get_swallow_baseline(self) -> None:
        name = "scripts/try_get_swallow_baseline.json"
        checker = "scripts/check_try_get_swallow_ratchet.py"
        merged_checks = [[f"scripts/check_{kind}_ratchet.py", "--prune"]
                         for kind in ("try_get_swallow", "dead_code_allow", "error_string")]
        merged_files = {name, "scripts/dead_code_allow_occurrences.json", "scripts/dead_code_inner_allow_occurrences.json",
                        "scripts/error_string_baseline.json"}
        self.run_regen()
        self.write(checker, "from pathlib import Path\nfrom scripts.check_try_get_swallow_ratchet import main\n"
                   "raise SystemExit(main(root=Path.cwd()))\n")
        self.write(name, json.dumps({"schema_version": 1, "count": 2}))
        self.write("src/lib.rs", "mod first;\nmod second;\n")
        for module in ("first", "second"):
            self.write(f"src/{module}.rs", 'fn read() { row.try_get("x").ok(); }')
        self.git("add", "ARCHITECTURE.md", "docs", "scripts", "src")
        self.git("commit", "-m", "Refs #9106")
        self.git("branch", "lane")
        for branch, module in (("lane", "first"), ("main", "second")):
            self.git("switch", branch)
            self.write(f"src/{module}.rs", 'fn read() { row.try_get("x")?; }')
            self.write(name, json.dumps({"schema_version": 1, "count": 1}))
            self.git("commit", "-am", "Refs #9106")
        self.git("merge", "-m", "Refs #9106", "lane")
        with patch.dict(os.environ, PYTHONPATH=str(ROOT), TEST_LANE_BASELINE_REF="HEAD^1", GFP_EVENT_NAME=""):
            report = self.run_regen()
            for command in merged_checks:
                self.assertIn(command, report["commands"])
            self.assertLessEqual(merged_files, report["files"].keys())
            self.assertEqual(self.git("diff", "--name-only", "HEAD").stdout.splitlines(), [name])
            self.assertEqual(json.loads((self.root / name).read_text()), {"schema_version": 1, "count": 0})
            self.run_regen()
            self.assertEqual((self.root / f"artifacts/{self.count}/regeneration.diff").read_bytes(), b"")
            self.assertEqual(self.run_regen(expected=1, check=True)["status"], "DRIFT")
            self.git("restore", name)
            base, head = self.git("rev-parse", "HEAD^1", "HEAD^1^").stdout.split()
            candidate = self.git("commit-tree", f"{base}^{{tree}}", "-p", base, "-p", head, "-m", "Refs #9106")
            self.git("switch", "--detach", head)
            with patch.dict(os.environ, GFP_EVENT_NAME="pull_request", GFP_CANDIDATE_SHA=candidate.stdout.strip(),
                            GFP_BASE_SHA=base, GFP_HEAD_SHA=head):
                report = self.run_regen(check=True, pr_head=True)
                self.assertEqual(report["status"], "REGEN_OK")
                for command in merged_checks:
                    self.assertNotIn(command, report["commands"])
                self.assertTrue(merged_files.isdisjoint(report["files"]))

    def test_merge_check_accepts_generated_conflicts_without_staging(self) -> None:
        self.merge_fixture()
        index = self.git("ls-files", "--stage").stdout
        report = self.run_regen(check_merge=True)
        self.assertEqual(report["status"], "REGEN_OK")
        self.assertEqual(self.git("ls-files", "--stage").stdout, index)
        self.assertTrue((self.root / "artifacts/1/regeneration.diff").read_bytes())

    def test_regeneration_accepts_tla_footer_in_a_pending_merge(self) -> None:
        name = "docs/statecharts/Model.tla"
        model = "---- MODULE Model ----\nValue == 1\n=====================\n"
        self.write(name, model)
        self.git("add", "--", name)
        self.git("commit", "-m", "add TLA module")
        self.git("branch", "lane")
        changed = model.replace("Value == 1", "Value == 2")
        self.write(name, changed)
        self.git("commit", "-am", "update TLA module on main")
        self.git("switch", "lane")
        self.write("docs/architecture/layers.md", "lane edit\n")
        self.git("commit", "-am", "lane edit")
        self.git("merge", "--no-commit", "main")

        self.assertEqual(self.run_regen()["status"], "REGEN_OK")
        self.assertEqual((self.root / name).read_text(), changed)

    def test_driver_registration_does_not_change_final_bytes(self) -> None:
        self.merge_fixture()
        self.run_regen()
        expected = REGEN.snapshot(self.root)
        self.git("reset", "--hard", "ours")
        self.git("config", "merge.regen-inventory.driver",
                 f"bash {ROOT}/scripts/git-merge-regen-inventory.sh %O %A %B %P")
        self.git("merge", "--no-commit", "theirs", expected=1)
        self.assertNotIn("docs/generated/route-inventory.md",
                         self.git("diff", "--name-only", "--diff-filter=U").stdout)
        self.run_regen()
        self.assertEqual(REGEN.snapshot(self.root), expected)

    def merge_endpoints(self, base: list, ours: list, theirs: list, expected: int) -> str:
        name = "docs/data/api-endpoints.json"
        self.git("config", "merge.regen-inventory.driver",
                 f"bash {ROOT}/scripts/git-merge-regen-inventory.sh %O %A %B %P")
        for branch, start, rows in (("endpoints", self.base, base), ("theirs", "endpoints", theirs),
                                    ("ours", "endpoints", ours)):
            self.git("switch", "-C", branch, start)
            self.write(".gitattributes", (ROOT / ".gitattributes").read_text())
            self.write(name, json.dumps(rows, indent=2, ensure_ascii=False) + "\n")
            self.git("add", ".")
            self.git("commit", "-m", branch)
        self.git("merge", "--no-edit", "theirs", expected=expected)
        self.assertEqual(self.git("diff", "--name-only", "--diff-filter=U").stdout,
                         f"{name}\n" if expected else "")
        return (self.root / name).read_text()

    def test_api_endpoint_merge_keeps_independent_changes_from_both_sides(self) -> None:
        self.assertEqual(
            self.git("-C", str(ROOT), "check-attr", "merge", "--", "docs/data/api-endpoints.json").stdout,
            "docs/data/api-endpoints.json: merge: regen-inventory\n")
        kept, dropped, old, edited, mine, other = (
            {"description": text, "method": method, "path": path} for text, method, path in (
                ("유지", "GET", "/kept"), ("dropped", "GET", "/dropped"), ("old", "POST", "/kept"),
                ("edited", "POST", "/kept"), ("mine", "GET", "/mine"), ("other", "GET", "/other")))
        merged = self.merge_endpoints([kept, dropped, old], [kept, old, mine],
                                      [kept, dropped, edited, other], expected=0)
        self.assertEqual(merged, json.dumps([kept, edited, mine, other], indent=2, ensure_ascii=False) + "\n")

    def test_api_endpoint_merge_rejects_ambiguous_changes(self) -> None:
        def row(value, path="/same"):
            return {"example": value, "method": "GET", "path": path}

        for reason, ours, theirs in (
            ("both edited", [row(True)], [row(1)]),
            ("edited and deleted", [row("ours")], []),
            ("duplicate key", [row("base"), row("again")], [row("base"), row("theirs", "/new")]),
        ):
            with self.subTest(reason):
                merged = self.merge_endpoints([row("base")], ours, theirs, expected=1)
                for marker in ("<<<<<<<", "=======", ">>>>>>>"):
                    self.assertIn(marker, merged)
                self.git("merge", "--abort")

    def test_landing_prepares_a_pr_head_mergeable_without_the_driver(self) -> None:
        for name in (".gitattributes", "scripts/setup-merge-drivers.sh", "scripts/landing/merge_pr_base.sh"):
            self.write(name, (ROOT / name).read_text())
        install_guard(self)
        self.write("Cargo.toml", '[package]\nname = "crate"\n')
        self.write("src/lib.rs", "#[test] fn live() {}\n")
        self.write(REGEN.FEATURE_MAP, "canonical\n")
        wanted = {}
        self.git("switch", "-c", "list-base")
        for branch, keys in (("list-base", "bce"), ("pr", "cdef"), ("target", "abef")):
            if branch != "list-base":
                self.git("switch", "-c", branch, "list-base")
            for path, (header, pattern) in FORMATS.items():
                self.write(path, header + "".join(pattern.format(key=key, value="base") for key in keys))
                wanted[path] = (header + "".join(pattern.format(key=key, value="base") for key in "adef")).encode()
            self.git("add", ".")
            self.git("commit", "-m", branch)

        source = self.root
        landing, ci = source / "landing", source / "ci"
        self.git("clone", "-qb", "pr", str(source), str(landing))
        self.git("clone", "-qb", "target", str(source), str(ci))
        self.root = landing
        self.git("config", "user.name", "Landing fixture")
        self.git("config", "user.email", "landing@example.invalid")
        self.git("config", "--get", "merge.agentdesk-list.driver", expected=1)
        done = subprocess.run(["bash", "scripts/landing/merge_pr_base.sh", "origin/target"], cwd=landing,
                              capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        prepared = self.git("rev-parse", "HEAD").stdout.strip()
        prepared_tree = self.git("rev-parse", "HEAD^{tree}").stdout.strip()

        with self.subTest(check="prepared PR head"):
            self.run_regen(check=True, pr_head=True)

        self.root = ci
        self.git("config", "user.name", "CI fixture")
        self.git("config", "user.email", "ci@example.invalid")
        self.git("config", "--get", "merge.agentdesk-list.driver", expected=1)
        target = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("fetch", str(landing), "pr")
        candidate_tree = self.git("merge-tree", "--write-tree", target, prepared).stdout.strip()
        self.assertEqual(candidate_tree, prepared_tree)
        self.git("merge", "--no-ff", "--no-edit", "FETCH_HEAD")
        self.assertEqual(self.git("rev-parse", "HEAD^{tree}").stdout.strip(), candidate_tree)
        self.assertEqual(REGEN.snapshot(ci, FORMATS), wanted)
        self.check_candidate(target, prepared)

    def check_candidate(self, target: str, prepared: str) -> None:
        guard = subprocess.run(
            [sys.executable, "scripts/ci/list_merge_guard.py", "--ci"], cwd=self.root, text=True, capture_output=True,
            env={**os.environ, "GFP_EVENT_NAME": "pull_request", "GFP_BASE_SHA": target,
                 "GFP_HEAD_SHA": prepared, "GFP_CANDIDATE_SHA": self.git("rev-parse", "HEAD").stdout.strip()},
        )
        self.assertEqual(guard.returncode, 0, guard.stdout + guard.stderr)

    def removal_project(self, source: str, rows: str) -> None:
        install_guard(self)
        for path, (header, _) in FORMATS.items():
            self.write(path, header + (rows if path == REASONS else ""))
        self.write("Cargo.toml", '[package]\nname = "crate"\n')
        self.write("src/lib.rs", source)
        self.write(REGEN.FEATURE_MAP, "canonical\n")
        self.git("add", ".")
        self.git("commit", "-m", "previous batch")

    def test_parallel_removals_pass_pr_head_and_candidate_checks(self) -> None:
        old, lost = "#[test] fn old() {}\n", "#[test] fn lost() {}\n"
        self.removal_project(old + lost, "")
        self.git("branch", "member")
        for branch, remaining, removed in (("member", old, "lost"), ("main", lost, "old")):
            self.git("switch", branch)
            self.write("src/lib.rs", remaining)
            self.write(REASONS, FORMATS[REASONS][0] + f"crate {removed} | removed | {branch}\n")
            self.git("commit", "-am", branch)
        self.git("switch", "-c", "landing")
        self.git("merge", "--no-commit", "member", expected=1)
        self.write("src/lib.rs", "\n")
        self.git("add", "src/lib.rs")
        self.run_regen()
        self.git("commit", "-m", "land")
        self.assertEqual(self.git("show", f"HEAD:{REASONS}").stdout, FORMATS[REASONS][0] +
                         "crate lost | removed | member\ncrate old | removed | main\n")
        target, prepared = self.git("rev-parse", "main", "landing").stdout.split()
        self.run_regen(check=True, pr_head=True)
        self.git("switch", "main")
        self.git("merge", "--no-ff", "--no-edit", "landing")
        self.check_candidate(target, prepared)

    def test_landing_prunes_previous_removals_without_list_edits(self) -> None:
        self.removal_project("#[test] fn live() {}\n", "crate gone | removed | previous batch\n"
                             "crate li* | removed | [platform=windows] previous batch\n")
        self.git("switch", "-c", "member")
        self.write("docs/architecture/layers.md", "unrelated change\n")
        self.git("commit", "-am", "docs")
        self.git("switch", "main")
        self.git("merge", "--no-ff", "--no-commit", "member")
        self.run_regen()
        self.git("commit", "-m", "land")
        self.assertEqual(self.git("show", f"HEAD:{REASONS}").stdout, FORMATS[REASONS][0])
        self.run_regen(check=True, pr_head=True)

    def test_landing_keeps_member_windows_loss_and_prunes_obsolete_scope(self) -> None:
        header = FORMATS[REASONS][0]
        obsolete = "crate gone | removed | [platform=windows] previous batch\n"
        fresh = "crate live | removed | [platform=windows] member\n"
        self.removal_project("#[cfg(windows)] #[test] fn live() {}\n", obsolete)
        self.git("switch", "-c", "member")
        self.write("src/lib.rs", "\n")
        self.write(REASONS, header + obsolete + fresh)
        self.git("commit", "-am", "drop live on Windows")
        self.git("switch", "main")
        self.git("merge", "--no-ff", "--no-commit", "member")
        self.run_regen()
        self.assertEqual(self.git("show", f":{REASONS}").stdout, header + fresh)

    def test_regeneration_drops_only_landed_removals_from_merged_reasons(self) -> None:
        name = REASONS
        header = FORMATS[name][0]
        added = "crate added | removed | head only\n"
        landed = "crate gone::back | removed | previous batch\n"
        retained = ("crate mac | removed | macOS only\n"
                    "crate scoped | removed | [platform=windows] keep scope\n"
                    "crate win | removed | Windows only\n")
        fresh = "crate lost | removed | this batch\n"
        native = ('#[cfg(unix)] #[test] fn scoped() {}\n'
                  '#[cfg(target_os = "macos")] #[test] fn mac() {}\n'
                  '#[cfg(windows)] #[test] fn win() {}\n')
        self.removal_project(native + "mod missing;\n#[test] fn lost() {}\n", landed + retained)
        self.git("switch", "-c", "member")
        self.write("src/lib.rs", native + "#[test] fn added() {}\n")
        self.write(name, header + added + landed + fresh + retained)
        self.git("commit", "-am", "remove lost")
        self.git("switch", "main")
        self.git("merge", "--no-ff", "--no-commit", "member")
        self.write("src/lib.rs", "mod missing;\n")
        self.run_regen(check_merge=True)
        self.assertEqual((self.root / name).read_text(), header + added + landed + fresh + retained)
        self.git("restore", "src/lib.rs")
        self.run_regen()
        self.assertEqual(self.git("show", f":{name}").stdout, header + added + fresh + retained)
        self.git("commit", "-m", "land")
        self.run_regen(check=True, pr_head=True)

        def guard(result: str, expected: int) -> None:
            done = subprocess.run(
                [sys.executable, str(self.root / "scripts/ci/list_merge_guard.py"), "--repo", str(self.root),
                 "--base", "HEAD^1", "--ours", "HEAD^1", "--theirs", "member", "--merged", result],
                text=True, capture_output=True,
            )
            self.assertEqual(done.returncode, expected, done.stdout + done.stderr)

        guard(str(self.root), 0)
        self.write("src/lib.rs", native + "mod gone { #[test] fn back() {} }\n")
        guard(str(self.root), 1)
        guard(self.git("rev-parse", "HEAD^{tree}").stdout.strip(), 0)

    def test_check_detects_a_resurrected_list_row_in_a_merge_commit(self) -> None:
        name = "scripts/ci/test_wait_allowlist.txt"
        header, pattern = FORMATS[name]
        rows = {key: pattern.format(key=key, value="base") for key in "abcd"}
        self.write(name, header + rows["b"] + rows["c"])
        self.run_regen()
        self.git("add", "--", *REGEN.OUTPUTS, name)
        self.git("commit", "-m", "canonical base")
        self.git("branch", "theirs")
        self.git("switch", "-c", "ours")
        self.write(name, header + rows["c"] + rows["d"])
        self.git("commit", "-am", "remove b and add d")
        self.git("switch", "theirs")
        self.write(name, header + rows["a"] + rows["b"] + rows["c"])
        self.git("commit", "-am", "add a")
        self.git("switch", "ours")
        self.git("merge", "--no-commit", "theirs", expected=1)
        self.run_regen()
        self.git("commit", "-m", "canonical merge")
        self.assertEqual(self.run_regen(check=True)["status"], "REGEN_OK")

        tampered = header + "".join(rows.values())
        self.write(name, tampered)
        self.git("commit", "-a", "--amend", "-m", "merge that resurrects b")
        for pr_head in (False, True):
            with self.subTest(pr_head=pr_head):
                report = self.run_regen(expected=1, check=True, pr_head=pr_head)
                self.assertEqual(report["status"], "DRIFT")
                diff = self.root / f"artifacts/{self.count}/head.diff"
                self.assertIn(f"+++ b/{name}\n", diff.read_text())
                self.assertIn("-" + rows["b"], diff.read_text())
        self.assertEqual(self.git("show", f":{name}").stdout, tampered)

    def test_a_row_removed_before_its_move_to_an_entry_file_drops_the_file(self) -> None:
        listed, entry = "scripts/ci/test_wait_allowlist.txt", "scripts/ci/test_wait_allowlist.d/src__a.rs.txt"
        self.write(listed, "src/a.rs\nsrc/b.rs\n")
        self.run_regen()
        self.git("add", "--", *REGEN.OUTPUTS, listed)
        self.git("commit", "-m", "canonical base")
        self.git("branch", "theirs")
        self.git("switch", "-c", "ours")
        self.write(listed, "src/b.rs\n")
        self.write(entry, "src/a.rs\n")
        self.git("add", ".")
        self.git("commit", "-m", "move a into its own file")
        self.git("switch", "theirs")
        self.write(listed, "src/b.rs\n")
        self.git("commit", "-am", "a waits with a cap now")
        self.git("switch", "ours")
        self.git("merge", "--no-commit", "theirs")
        self.run_regen()
        self.assertFalse((self.root / entry).exists())
        self.assertEqual(self.git("ls-files", "--", entry).stdout, "")
        self.git("commit", "-m", "canonical merge")
        self.assertEqual(self.run_regen(check=True)["status"], "REGEN_OK")
        self.write(entry, "src/a.rs\n")
        self.git("add", entry)
        self.git("commit", "--amend", "-m", "merge that keeps the dropped row")
        # Each check deletes the file from the worktree; HEAD still has it, so later checks must keep failing.
        for pr_head in (False, False, True):
            self.assertEqual(self.run_regen(expected=1, check=True, pr_head=pr_head)["status"], "DRIFT")
        # An empty file kept in HEAD is drift too, not equal to the absent one.
        self.write(entry, "")
        self.git("add", entry)
        self.git("commit", "--amend", "-m", "merge that keeps an empty dropped row file")
        self.assertEqual(self.run_regen(expected=1, check=True)["status"], "DRIFT")

    def test_a_pending_merge_that_already_removed_an_entry_file_regenerates_twice(self) -> None:
        listed, entry = "scripts/ci/test_wait_allowlist.txt", "scripts/ci/test_wait_allowlist.d/src__a.rs.txt"
        self.write(listed, "src/b.rs\n")
        self.write(entry, "src/a.rs\n")
        self.run_regen()
        self.git("add", ".")
        self.git("commit", "-m", "canonical base with a moved row")
        self.git("branch", "theirs")
        self.git("switch", "-c", "ours")
        self.write("docs/architecture/layers.md", "ours layers\n")
        self.git("commit", "-am", "unrelated")
        self.git("switch", "theirs")
        self.git("rm", "-q", entry)
        self.git("commit", "-m", "a waits with a cap now")
        self.git("switch", "ours")
        self.git("merge", "--no-commit", "theirs")
        for _ in range(2):
            self.run_regen()
            self.assertFalse((self.root / entry).exists())
            self.assertEqual(self.git("ls-files", "--", entry).stdout, "")
        self.git("commit", "-m", "canonical merge")
        self.assertEqual(self.run_regen(check=True)["status"], "REGEN_OK")

    def test_landing_preserves_reviewed_pins_after_protected_body_changes(self) -> None:
        from scripts import check_legacy_supervision_census as census

        pin_path = "scripts/check_legacy_supervision_census.py"
        source_path = "src/services/discord/runtime_bootstrap.rs"
        original = "fn run_bot() {\n    start();\n    serve();\n    finish();\n}\n"
        pinned = census.digest(original)
        self.write(pin_path, f"PROTECTED = {{'{source_path}': {{'run_bot': '{pinned}'}}}}\n")
        self.write(source_path, original)
        self.run_regen()
        self.git("add", "--", *REGEN.OUTPUTS, pin_path, source_path)
        self.git("commit", "-m", "reviewed base")
        base = self.git("rev-parse", "HEAD").stdout.strip()

        for branch, old, new in (("ours", "start", "prepare"), ("theirs", "finish", "release")):
            self.git("switch", "-c", branch, base)
            self.write(source_path, original.replace(old, new))
            self.git("commit", "-am", branch)
        self.git("switch", "ours")
        self.git("merge", "--no-commit", "theirs")

        before = (self.root / pin_path).read_bytes()
        self.run_regen()
        self.run_regen(check=True)
        self.assertEqual((self.root / pin_path).read_bytes(), before)
        self.assertEqual(self.git("diff", "HEAD", "--", pin_path).stdout, "")
        source = (self.root / source_path).read_text()
        self.assertEqual(source, original.replace("start", "prepare").replace("finish", "release"))
        pins = ast.literal_eval(before.decode().split(" = ", 1)[1])
        with patch.object(census.classifier, "_scan_inputs", return_value=([self.root / source_path], set())), \
                patch.object(census, "audit", partial(census.audit, protected=pins)):
            ok, report = census.check(self.root)
        self.assertFalse(ok)
        self.assertIn("B1_DORMANT=FAIL", report)
        self.assertIn("protected boot/RETIRED body changed; after review re-pin", report)

        self.git("merge", "--abort")
        for branch in ("ours", "theirs"):
            self.git("switch", branch)
            body = (self.root / source_path).read_text()
            self.write(pin_path, before.decode().replace(pinned, census.digest(body)))
            self.git("commit", "-am", f"reviewed {branch} pin")
        self.git("switch", "ours")
        self.git("merge", "--no-commit", "theirs", expected=1)
        conflicted = (self.root / pin_path).read_bytes()
        report = self.run_regen(expected=2)
        self.assertIn(pin_path, report["raw_conflicts"])
        self.assertEqual(self.git("diff", "--name-only", "--diff-filter=U").stdout.strip(), pin_path)
        self.assertEqual((self.root / pin_path).read_bytes(), conflicted)

    def test_duplicate_markers_fail_before_generator(self) -> None:
        self.merge_fixture()
        p = self.root / "ARCHITECTURE.md"
        p.write_text(p.read_text() + block("SRC TREE", "extra"))
        before = REGEN.snapshot(self.root)
        self.run_regen(expected=2)
        self.assertEqual(REGEN.snapshot(self.root), before)
        self.assertFalse((self.root / "artifacts/1/generator.log").exists())

    def test_missing_reversed_nested_or_conflicted_markers_fail(self) -> None:
        self.merge_fixture()
        p = self.root / "ARCHITECTURE.md"
        original = p.read_text()
        mutations = [
            original.replace("<!-- END GENERATED: SRC TREE -->", ""),
            original.replace("<!-- BEGIN GENERATED: SRC TREE -->", "END_PLACEHOLDER")
                    .replace("<!-- END GENERATED: SRC TREE -->", "<!-- BEGIN GENERATED: SRC TREE -->")
                    .replace("END_PLACEHOLDER", "<!-- END GENERATED: SRC TREE -->"),
            "<!-- BEGIN GENERATED: SRC TREE -->\n" + block("TOP LEVEL MODULE MAP")
                    + "<!-- END GENERATED: SRC TREE -->\n",
            original.replace("<<<<<<< HEAD\n", "<<<<<<< HEAD\n<!-- BEGIN GENERATED: SRC TREE -->\n"),
            original + block("UNKNOWN"),
            original.replace("<!-- BEGIN GENERATED: SRC TREE -->", "inline <!-- BEGIN GENERATED: SRC TREE -->"),
        ]
        for data in mutations:
            with self.subTest(data=data[:80]):
                p.write_text(data)
                self.run_regen(expected=2)
                self.assertEqual(p.read_text(), data)

    def test_manual_conflict_and_unowned_path_conflict_fail(self) -> None:
        self.merge_fixture(manual_conflict=True)
        self.run_regen(expected=2)
        self.assertIn("<<<<<<<", (self.root / "ARCHITECTURE.md").read_text())
        self.git("merge", "--abort")
        self.git("switch", "-c", "manual-ours", self.base)
        self.write("docs/architecture/layers.md", "ours\n")
        self.git("commit", "-am", "manual ours")
        self.git("switch", "-c", "manual-theirs", self.base)
        self.write("docs/architecture/layers.md", "theirs\n")
        self.git("commit", "-am", "manual theirs")
        self.git("switch", "manual-ours")
        self.git("merge", "--no-commit", "manual-theirs", expected=1)
        self.run_regen(expected=2)

    def test_staged_manual_conflict_markers_still_fail(self) -> None:
        name = "docs/architecture/layers.md"
        self.write(name, "ours\n=======\ntheirs\n")
        self.git("add", "--", name)
        report = self.run_regen(expected=2)
        self.assertIn(f"manual conflict markers: {name}", report["error"])

    def test_generator_cannot_change_manual_regions(self) -> None:
        p = self.root / "scripts/generate_inventory_docs.py"
        p.write_text(p.read_text() + "\np=Path('ARCHITECTURE.md')\np.write_text(p.read_text()+'lost manual boundary\\n')\n")
        before = REGEN.snapshot(self.root)
        self.run_regen(expected=2)
        self.assertEqual(REGEN.snapshot(self.root), before)
        self.assertIn("lost manual boundary", (self.root / "artifacts/1/regeneration.diff").read_text())

    def test_catalog_regeneration_preserves_manual_contract(self) -> None:
        report = self.run_regen()
        value = json.loads((self.root / "docs/e2e-continuous/bundles.schema1.json").read_text())
        self.assertEqual(value["scenario_catalog"], {"current": {}})
        self.assertEqual(value["execution_contract"], {"missing_precondition_witness": "UNEVALUABLE"})
        self.assertEqual(report["status"], "REGEN_OK")

    def test_catalog_generator_cannot_change_remove_or_add_manual_fields(self) -> None:
        name = "scripts/e2e/generate_continuous_catalog.py"
        original = (self.root / name).read_text()
        for mutation in (
                "data['execution_contract']['missing_precondition_witness']='PASS'",
                "del data['execution_contract']",
                "data['new_contract']='unreviewed'",
                "data['execution_contract']['missing_precondition_witness']=False"):
            with self.subTest(mutation=mutation):
                self.write(name, original + mutation + "\np.write_text(json.dumps(data)+'\\n')\n")
                before = REGEN.snapshot(self.root)
                report = self.run_regen(expected=2)
                self.assertIn("manual JSON fields", report["error"])
                self.assertEqual(REGEN.snapshot(self.root), before)

    def test_mixed_json_invalid_catalog_and_duplicate_manual_keys_are_rejected(self) -> None:
        for data in (b'{}', b'[]', b'{"scenario_catalog": []}',
                     b'{"scenario_catalog": {}, "contract": 1, "contract": 2}'):
            with self.subTest(data=data), self.assertRaises(ValueError):
                REGEN.json_manual_bytes(data, ("scenario_catalog",))

    def test_landing_check_rejects_only_stale_feature_map_markdown(self) -> None:
        self.run_regen()
        name = "docs/user-feature-map.md"
        self.write(name, "stale\n")
        self.git("add", "docs", "ARCHITECTURE.md", "scripts/generate_user_feature_map.py")
        self.git("commit", "-qm", "stale feature map only")
        for pr_head in (False, True):
            report = self.run_regen(expected=1, check=True, pr_head=pr_head)
            self.assertEqual(report["status"], "DRIFT")
            self.assertIn(name, (self.root / f"artifacts/{self.count}/head.diff").read_text())
        self.assertFalse((self.root / "docs/generated/user-feature-coverage.json").exists())
        self.git("rm", "-f", name)
        self.git("commit", "-qm", "missing feature map")
        missing = self.run_regen(expected=1, check=True)
        self.assertEqual(missing["head_missing_outputs"], [name])

    def test_pr_head_check_accepts_stale_outputs_but_fails_on_generator_error(self) -> None:
        baselines = ("scripts/crate_cfg_test_baseline.txt", "scripts/cfg_not_test_baseline.json")
        for checker, name in zip(("check_crate_cfg_test", "check_cfg_not_test_ratchet"), baselines):
            self.write(f"scripts/{checker}.py", f"from pathlib import Path\nPath({name!r}).write_text('{{}}\\n')\n")
        self.run_regen()
        self.git("add", "--", *REGEN.OUTPUTS)
        self.git("commit", "-qm", "current generated outputs")
        self.write("docs/generated/route-inventory.md", "stale\n")
        architecture = self.root / "ARCHITECTURE.md"
        architecture.write_text(architecture.read_text().replace("canonical", "stale", 1))
        for name in baselines:
            self.write(name, self.git("show", f"{self.base}:{name}").stdout)
        catalog = "docs/e2e-continuous/bundles.schema1.json"
        self.write(catalog, self.git("show", f"{self.base}:{catalog}").stdout)
        self.git("commit", "-qam", "stale generated outputs")
        self.assertEqual(self.run_regen(check=True, pr_head=True)["status"], "REGEN_OK")
        self.assertEqual(self.run_regen(expected=1, check=True)["status"], "DRIFT")
        diff = (self.root / f"artifacts/{self.count}/head.diff").read_text()
        for name in (*baselines, catalog):
            self.assertIn(f"+++ b/{name}\n", diff)
        self.write("scripts/generate_cli_reference.py", "raise SystemExit(9)\n")
        report = self.run_regen(expected=2, check=True, pr_head=True)
        self.assertEqual(report["status"], "CHECK_FAIL")
        self.assertIn("exit status 9", report["error"])

    def test_landing_rejects_successful_writer_without_feature_map_output(self) -> None:
        self.run_regen()
        self.git("add", "ARCHITECTURE.md", "docs")
        self.git("commit", "-qm", "clean generated documents")
        self.write("scripts/generate_user_feature_map.py", "")
        report = self.run_regen(expected=2, check=True)
        self.assertEqual(report["status"], "CHECK_FAIL")
        self.assertIn("landing-feature-map.md", report["error"])

    def test_generator_failure_is_not_no_change(self) -> None:
        self.write("scripts/generate_env_reference.py", "raise SystemExit(9)\n")
        report = self.run_regen(expected=2, check=True)
        self.assertEqual(report["status"], "CHECK_FAIL")
        self.assertIn("exit status 9", report["error"])
        self.assertFalse((self.root / "artifacts/1/head.diff").exists())

    def test_a_failed_regeneration_does_not_restore_an_absent_output_as_empty(self) -> None:
        self.write("scripts/generate_env_reference.py", "raise SystemExit(9)\n")
        (self.root / "docs/generated/env-reference.md").unlink()
        self.run_regen(expected=2)
        self.assertFalse((self.root / "docs/generated/env-reference.md").exists())

    def test_check_rejects_drift_against_head_even_after_prior_refresh(self) -> None:
        self.run_regen()
        self.run_regen(expected=1, check=True)
        self.assertTrue((self.root / "artifacts/2/head.diff").read_bytes())
        self.assertEqual((self.root / "artifacts/2/regeneration.diff").read_bytes(), b"")
        self.git("add", "--", *REGEN.OUTPUTS)
        self.git("commit", "-m", "reviewed generated correction")
        self.run_regen(check=True)

    def test_check_rejects_committed_output_deletion_and_records_addition(self) -> None:
        self.run_regen()
        self.git("add", "--", *REGEN.OUTPUTS)
        self.git("commit", "-m", "current generated docs")
        name = "docs/generated/env-reference.md"
        self.git("rm", "--", name)
        self.git("commit", "-m", "delete generated output")
        report = self.run_regen(expected=1, check=True)
        self.assertEqual(report["status"], "DRIFT")
        diff = (self.root / "artifacts/2/head.diff").read_text()
        self.assertIn("--- /dev/null", diff)
        self.assertIn("+++ b/" + name, diff)
        self.assertIn("+canonical", diff)
        self.assertEqual((self.root / name).read_text(), "canonical\n")

    def test_evidence_failure_and_restore_write_errors_do_not_stop_other_restores(self) -> None:
        original_diff = REGEN.write_diff
        original_write = Path.write_bytes
        cases = ((2, True, None), (3, True, None), (2, True, 0),
                 (3, True, 2), (2, False, 1), (3, False, 2))
        for number, (failed_generator, diff_error, failed_restore) in enumerate(cases):
            with self.subTest(generator=failed_generator, diff_error=diff_error, restore=failed_restore):
                for command in REGEN.COMMANDS[1:]:
                    self.write(command[0], "")
                self.write(REGEN.COMMANDS[failed_generator - 1][0], "raise SystemExit(9)\n")
                before = REGEN.snapshot(self.root)
                state = {"restoring": False, "attempts": []}
                artifact = self.root / f"fault-artifacts/{number}"

                def record_diff(*args):
                    state["restoring"] = True
                    if diff_error:
                        raise OSError("injected diff I/O error")
                    return original_diff(*args)

                def restore_write(path, data):
                    if state["restoring"] and str(path.relative_to(self.root)) in REGEN.OUTPUTS:
                        name = str(path.relative_to(self.root))
                        state["attempts"].append(name)
                        if failed_restore is not None and name == REGEN.OUTPUTS[failed_restore]:
                            raise OSError("injected restore I/O error")
                    return original_write(path, data)

                with patch.object(REGEN, "write_diff", side_effect=record_diff), \
                     patch.object(Path, "write_bytes", new=restore_write):
                    self.assertEqual(REGEN.regenerate(self.root, artifact, check=True), 2)
                self.assertEqual(state["attempts"], list(REGEN.OUTPUTS))
                report = json.loads((artifact / "manifest.json").read_text())
                self.assertEqual((report["status"], report["exit_code"]), ("CHECK_FAIL", 2))
                if diff_error:
                    self.assertIn("injected diff I/O error", str(report["evidence_errors"]))
                expected_errors = {} if failed_restore is None else {
                    REGEN.OUTPUTS[failed_restore]: "injected restore I/O error"}
                self.assertEqual(report.get("restore_errors", {}), expected_errors)
                for name in REGEN.OUTPUTS:
                    if failed_restore is None or name != REGEN.OUTPUTS[failed_restore]:
                        self.assertEqual((self.root / name).read_bytes(), before[name])
                for name, data in before.items():
                    (self.root / name).write_bytes(data)

    def test_markerless_legacy_doc_is_not_silently_overwritten(self) -> None:
        self.write("ARCHITECTURE.md", "legacy manual architecture\n")
        self.run_regen(expected=2)
        self.assertEqual((self.root / "ARCHITECTURE.md").read_text(), "legacy manual architecture\n")

    def test_unexpected_tracked_write_fails(self) -> None:
        p = self.root / "scripts/generate_cli_reference.py"
        p.write_text("from pathlib import Path\nPath('docs/generated/README.md').write_text('oops')\n")
        self.run_regen(expected=2)

    def test_large_tracked_file_is_hashed_in_chunks_and_tail_write_fails(self) -> None:
        data = bytes(range(256)) * 8192 + b"x"
        tracked = self.root / "large.bin"
        tracked.write_bytes(data)
        self.write("scripts/generate_cli_reference.py",
                   "with open('large.bin', 'r+b') as f:\n    f.seek(-1, 2)\n    f.write(b'y')\n")
        self.git("add", ".")
        self.git("commit", "-m", "track large binary and tail-writing generator")
        original_open = Path.open

        def bounded_open(path, *args, **kwargs):
            stream = original_open(path, *args, **kwargs)
            if path == tracked:
                read, readinto = stream.read, stream.readinto

                def bounded_read(size=-1):
                    self.assertTrue(0 < size < len(data), f"whole-file read: {size}")
                    return read(size)

                def bounded_readinto(buffer):
                    self.assertLess(len(buffer), len(data))
                    return readinto(buffer)

                stream.read = bounded_read
                stream.readinto = bounded_readinto
            return stream

        artifact = self.root / "artifacts"
        with patch.object(Path, "open", new=bounded_open):
            hashes = REGEN.outside_hashes(self.root, REGEN.OUTPUTS)
            self.assertEqual(hashes[tracked.name], hashlib.sha256(data).hexdigest())
            self.assertEqual(REGEN.regenerate(self.root, artifact, check=True, pr_head=True), 2)
        report = json.loads((artifact / "manifest.json").read_text())
        self.assertEqual(report["error"], "generator changed an unowned tracked path")


class LandingRequiredCI(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.source_jobs = yaml.safe_load((ROOT / ".github/workflows/ci-pr.yml").read_text())["jobs"]

    def setUp(self) -> None:
        self.jobs = deepcopy(self.source_jobs)
        self.steps = self.jobs["scripts_guards"]["steps"]
        self.gate = next(step for step in self.steps if step.get("name") == "Run script checks")
        self.block = ROOT / "scripts/ci/checks.d/0980-generated-documentation.sh"

    def test_workflow_is_parsed_once_without_sharing_gate_edits(self) -> None:
        class Fixture(LandingRequiredCI):
            pass

        self.addCleanup(Fixture.doClassCleanups)
        with patch.object(yaml, "safe_load", wraps=yaml.safe_load) as parse:
            Fixture.setUpClass()
            self.addCleanup(Fixture.tearDownClass)
            first, second = Fixture(), Fixture()
            self.addCleanup(first.doCleanups)
            self.addCleanup(second.doCleanups)
            first.setUp()
            first.gate["env"]["SCRIPT_CHECK_SHARD"] = "changed"
            second.setUp()
        self.assertEqual(parse.call_count, 1)
        self.assertEqual(second.gate["env"]["SCRIPT_CHECK_SHARD"], "guards")
        self.assertEqual(Fixture.source_jobs, self.jobs)

    def test_head_check_and_diff_upload_are_required_and_unconditional(self) -> None:
        self.assertIn("scripts_guards", self.jobs["required_contexts"]["needs"])
        job = self.jobs["scripts_guards"]
        self.assertNotIn("continue-on-error", job)
        gate = self.gate
        self.assertNotIn("if", gate)
        self.assertNotIn("continue-on-error", gate)
        self.assertEqual(gate["run"], "./scripts/ci-script-checks.sh")
        self.assertEqual(gate["env"]["SCRIPT_CHECK_SHARD"], "guards")
        block = self.block.read_text()
        self.assertIn('if run_check guards "Check generated documentation at PR head"; then', block)
        self.assertIn('git worktree add --detach "$worktree" "$GFP_HEAD_SHA"', block)
        self.assertEqual(gate["env"]["GFP_HEAD_SHA"], "${{ github.event.pull_request.head.sha }}")
        self.assertIn('"$PYTHON" scripts/landing/regen_after_merge.py --check --pr-head', block)
        upload = next(step for step in self.steps if step.get("name") == "Upload landing regeneration diff")
        self.assertEqual(upload["if"], "always()")
        self.assertTrue(pinned_action(upload["uses"], "actions/upload-artifact"))
        self.assertEqual(upload["with"]["path"], "target/landing-regen/")
        self.assertEqual(upload["with"]["if-no-files-found"], "error")
        self.assertIn('if run_check contracts "Landing regeneration contracts"; then\n'
                      '"$PYTHON" -m unittest -v tests.test_landing_regeneration\nfi',
                      registry_text(ROOT))

    def test_head_check_recovers_expired_runner_temp_and_cleans_up_on_reuse(self) -> None:
        with tempfile.TemporaryDirectory(prefix="landing reuse ") as raw, patch.dict(os.environ):
            root = Path(raw).resolve()
            repo = root / "repo"
            runner_temp = root / "temp"
            repo.mkdir()
            runner_temp.mkdir()
            git = partial(subprocess.check_output, cwd=repo, text=True)
            git(["git", "init", "-q"])
            (repo / "FEATURES.md").write_text("stale\n")
            git(["git", "add", "FEATURES.md"])
            git(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-qm", "fixture"])
            sha = git(["git", "rev-parse", "HEAD"]).strip()
            worktree = runner_temp / "landing-regen-head"
            git(["git", "worktree", "add", "--detach", str(worktree), sha], stderr=subprocess.PIPE)
            shutil.rmtree(worktree)  # Simulate RUNNER_TEMP cleanup after a cancelled job.
            script = repo / "scripts/landing/regen_after_merge.py"
            script.parent.mkdir(parents=True)
            script.write_text(
                "import sys\nfrom pathlib import Path\n"
                "assert Path(sys.argv[4], '.git').is_file()\n"
                "output = Path(sys.argv[sys.argv.index('--artifact-dir') + 1])\n"
                "output.mkdir(parents=True, exist_ok=True)\n"
                "with (output / 'manifest.json').open('x') as manifest:\n"
                "    manifest.write('{}')\n"
                "Path(sys.argv[4], 'FEATURES.md').write_text('regenerated\\n')\n"
            )
            from tests.test_ci_script_checks_registry import runner_root, run_runner

            (runner_root(repo) / self.block.name).write_bytes(self.block.read_bytes())
            os.environ.pop("RUNNER_TEMP", None)
            hosted = {"RUNNER_TEMP": str(runner_temp)}
            for runner_env in (hosted, hosted, {}):
                result = run_runner(repo, "--check", "Check generated documentation at PR head",
                                    TMPDIR=str(runner_temp), GFP_HEAD_SHA=sha, GFP_EVENT_NAME="pull_request", **runner_env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(list(runner_temp.iterdir()), [])
                self.assertNotIn(str(runner_temp), git(["git", "worktree", "list", "--porcelain"]))


if __name__ == "__main__":
    unittest.main()
