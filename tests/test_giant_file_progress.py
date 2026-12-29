from __future__ import annotations

import functools
import importlib
import io
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from collections import Counter
from contextlib import redirect_stderr
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
P = PROGRESS = importlib.import_module("giant_file_progress")
G = P.inventory
META_ROOT = ("shrink", "team", "2026-08-31", "#4712", "")


class GiantFileCandidateBaseTest(unittest.TestCase):
    """Real Git DAG regressions for #5904/#5905's stale event-base failure."""

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name) / "repo"
        self.repo.mkdir()
        self.evidence = Path(self.temp.name) / "evidence.json"
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "candidate@example.invalid")
        self.git("config", "user.name", "Candidate Base Test")
        self.put(P.EVALUATOR, Path(P.__file__).read_text(encoding="utf-8"))
        self.put(P.REGISTRY, "# fixture registry\n")
        self.put(P.TRANSITION, "# unchanged transition\n")
        self.put("src/fixture.rs", "pub fn fixture() {}\n" * 1200)
        self.event_base = self.commit("event base")
        self.git("checkout", "-qb", "pr")
        self.put("docs/pr.txt", "PR-only change\n")
        self.head = self.commit("PR head")
        self.git("checkout", "-q", "main")
        # Another PR shrinks a giant before GitHub synthesizes our candidate.
        self.put("src/fixture.rs", "pub fn fixture() {}\n" * 1100)
        self.put("docs/unrelated.txt", "another PR\n")
        self.comparison_base = self.commit("main advanced")
        self.git("merge", "--no-ff", "-qm", "candidate", "pr")
        self.candidate = self.git("rev-parse", "HEAD")
        self.parents = [self.candidate, self.comparison_base, self.head]
        patch = mock.patch.object(P, "ROOT", self.repo)
        patch.start()
        self.addCleanup(patch.stop)

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.repo, check=True,
                              capture_output=True, text=True).stdout.strip()

    def put(self, path, text):
        target = self.repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def resolve(self, *, event_base=None, head=None, parents=None):
        return P.pr_comparison_base(
            self.candidate, event_base or self.event_base, head or self.head,
            self.parents if parents is None else parents)

    def run_candidate(self, *, event_base=None, head=None, candidate=None):
        env = {"GFP_EVENT_NAME": "pull_request", "GFP_REPOSITORY": "itismyfield/AgentDesk",
               "GFP_HEAD_REPOSITORY": "itismyfield/AgentDesk",
               "GFP_CANDIDATE_SHA": candidate or self.candidate,
               "GFP_BASE_SHA": event_base or self.event_base,
               "GFP_HEAD_SHA": head or self.head}
        # This fixture isolates provenance, archive/diff selection and evidence;
        # real inventory parsing remains covered by the existing integration tests.
        def snapshot(root, evaluation_date=None):
            return {"overdue": ["src/fixture.rs"],
                    "modules": {"src/fixture.rs": len((root / "src/fixture.rs").read_text().splitlines())},
                    "raw_modules": {"src/fixture.rs": len((root / "src/fixture.rs").read_text().splitlines())},
                    "registrations": {"src/fixture.rs": META_ROOT}}
        with mock.patch.dict(P.os.environ, env, clear=True), mock.patch.object(
                P, "EVIDENCE", self.evidence), mock.patch.object(
                G, "giant_file_snapshot", side_effect=snapshot) as scan, mock.patch.object(
                P, "archive", wraps=P.archive) as archive, mock.patch.object(
                P, "diff_facts", wraps=P.diff_facts) as diff, redirect_stderr(io.StringIO()):
            rc = P.main()
        return rc, json.loads(self.evidence.read_text()), scan, archive, diff

    def test_equal_and_advanced_event_bases_resolve_to_candidate_parent(self):
        self.assertEqual(self.resolve(event_base=self.comparison_base), self.comparison_base)
        self.assertEqual(self.resolve(), self.comparison_base)

    def test_reverse_ancestry_and_unrelated_base_are_rejected(self):
        tree = self.git("rev-parse", self.comparison_base + "^{tree}")
        newer = self.git("commit-tree", tree, "-p", self.comparison_base, "-m", "newer")
        unrelated = self.git("commit-tree", tree, "-m", "unrelated root")
        for event_base in (newer, unrelated):
            with self.subTest(event_base=event_base), self.assertRaisesRegex(RuntimeError, "provenance mismatch"):
                self.resolve(event_base=event_base)

    def test_shape_order_candidate_and_head_bindings_are_not_relaxed(self):
        bad = [[], [self.candidate], [self.candidate, self.comparison_base],
               [self.candidate, self.comparison_base, self.head, self.event_base],
               [self.candidate, self.head, self.comparison_base],
               [self.head, self.comparison_base, self.head],
               [self.candidate, self.comparison_base, self.event_base]]
        for parents in bad:
            with self.subTest(parents=parents), self.assertRaisesRegex(RuntimeError, "provenance mismatch"):
                self.resolve(parents=parents)
        with self.assertRaisesRegex(RuntimeError, "provenance mismatch"):
            self.resolve(head=self.event_base)

    def test_missing_object_and_git_operational_error_fail_closed(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.resolve(event_base="0" * 40)
        with mock.patch.object(P, "git", side_effect=subprocess.CalledProcessError(128, "git")):
            with self.assertRaises(subprocess.CalledProcessError):
                self.resolve()

    def test_main_uses_actual_parent_for_archive_diff_and_evidence(self):
        rc, evidence, _, _, _ = self.run_candidate()
        self.assertEqual(rc, 0, evidence)
        self.assertEqual(evidence["selector"], "pr_giant_warnings")
        self.assertEqual(evidence["event_base_sha"], self.event_base)
        self.assertEqual(evidence["comparison_base_sha"], self.comparison_base)
        self.assertEqual(evidence["merge_first_parent"], self.comparison_base)
        self.assertEqual(evidence["base_tree"], self.git("rev-parse", self.comparison_base + "^{tree}"))
        self.assertNotEqual(evidence["base_tree"], self.git("rev-parse", self.event_base + "^{tree}"))
        self.assertEqual(evidence["changed_files"], 1)
        self.assertEqual(evidence["retired"], [])

    def test_later_origin_advance_does_not_change_candidate_evidence(self):
        self.git("update-ref", "refs/remotes/origin/main", self.comparison_base)
        first = self.run_candidate()
        # Even a completely unrelated mutable ref must not participate in a
        # verdict already pinned to the event candidate's immutable objects.
        tree = self.git("rev-parse", self.candidate + "^{tree}")
        unrelated = self.git("commit-tree", tree, "-m", "unrelated tip")
        self.git("update-ref", "refs/remotes/origin/main", unrelated)
        second = self.run_candidate()
        self.assertEqual((first[0], second[0]), (0, 0))
        self.assertEqual(first[1], second[1])

    def test_invalid_provenance_fails_before_snapshot_and_diff(self):
        for options in ({"head": self.event_base}, {"event_base": self.head},
                        {"candidate": self.head}):
            with self.subTest(options=options):
                rc, evidence, scan, archive, diff = self.run_candidate(**options)
                self.assertEqual(rc, 2, evidence)
                self.assertEqual(evidence["verdict"], "fail")
                scan.assert_not_called()
                archive.assert_not_called()
                diff.assert_not_called()

    def test_advanced_base_does_not_hide_giant_growth(self):
        self.git("checkout", "-qf", "--detach", self.candidate)
        self.put("src/fixture.rs", "pub fn fixture() {}\n" * 1101)
        self.git("add", "-A")
        changed = self.git("commit-tree", self.git("write-tree"), "-p", self.comparison_base,
                           "-p", self.head, "-m", "integration candidate with giant growth")
        self.git("checkout", "-qf", "--detach", changed)
        rc, evidence, _, _, _ = self.run_candidate(candidate=changed)
        self.assertEqual(rc, 0, evidence)
        self.assertIn("giant growth: src/fixture.rs: +1 raw lines", "; ".join(evidence["warnings"]))
        self.assertEqual(evidence["event_base_sha"], self.event_base)
        self.assertEqual(evidence["comparison_base_sha"], self.comparison_base)


class GiantRealSnapshotTest(unittest.TestCase):
    git, put, commit = (GiantFileCandidateBaseTest.git, GiantFileCandidateBaseTest.put,
                        GiantFileCandidateBaseTest.commit)

    @staticmethod
    @functools.cache
    def _template():
        temp = tempfile.TemporaryDirectory()
        unittest.addModuleCleanup(temp.cleanup)
        unittest.addModuleCleanup(GiantRealSnapshotTest._template.cache_clear)
        seed = GiantRealSnapshotTest()
        seed.repo = Path(temp.name)
        seed.git("init", "-q", "-b", "main")
        seed.git("config", "user.email", "snapshot@example.invalid")
        seed.git("config", "user.name", "Snapshot Fixture")
        seed.put("src/fixture.rs", "pub fn fixture() {}\n" * 1200)
        seed.put(P.EVALUATOR, Path(P.__file__).read_text())
        seed.put(P.REGISTRY, 'grandfathered=[]\ngrandfathered_baseline_paths=[]\n'
            '[[entry]]\nfile="src/fixture.rs"\ndecision="shrink"\nowner="team"\n'
            'deadline="2026-08-31"\ndecompose_issue="#4712"\n')
        seed.put(P.TRANSITION, "# no transitions\n")
        return seed.repo

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name) / "repo"
        shutil.copytree(GiantRealSnapshotTest._template(), self.repo)
        self.evidence = Path(self.temp.name) / "evidence.json"
        self.put(P.METADATA, json.dumps({"schema_version": 2,
            "refreshed_at": G.now_utc().isoformat(timespec="seconds").replace("+00:00", "Z"),
            "ratchets": {"closed_deadline_entries": 0, "transition_list_entries": 0},
            "issues": [{"number": 4712, "state": "open", "title": "split fixture",
                        "owners": ["team"], "files": ["src/fixture.rs"]}]}))
        self.base = self.commit("base")
        patch = mock.patch.object(P, "ROOT", self.repo)
        patch.start()
        self.addCleanup(patch.stop)

    def run_pr(self, files):
        self.git("checkout", "-qf", "--detach", self.base)
        self.put("docs/change.txt", "fixture change\n")
        for path, text in files.items():
            if isinstance(text, bytes):
                (self.repo / path).write_bytes(text)
            else:
                self.put(path, text)
        head = self.commit("head")
        self.git("checkout", "-qf", "--detach", self.base)
        self.git("merge", "--no-ff", "-qm", "candidate", head)
        env = {"GFP_EVENT_NAME": "pull_request", "GFP_REPOSITORY": "itismyfield/AgentDesk",
               "GFP_HEAD_REPOSITORY": "trusted/AgentDesk", "GFP_CANDIDATE_SHA": self.git("rev-parse", "HEAD"),
               "GFP_BASE_SHA": self.base, "GFP_HEAD_SHA": head}
        err = io.StringIO()
        with mock.patch.dict(P.os.environ, env, clear=True), mock.patch.object(P, "EVIDENCE", self.evidence), redirect_stderr(err):
            rc = P.main()
        return rc, json.loads(self.evidence.read_text()), err.getvalue()

    @mock.patch.dict(P.os.environ, GITHUB_ACTIONS="false", GFP_EVENT_NAME="")
    def test_production_cache_tracks_analyzer_imports_across_runs(self):
        scripts = self.repo / "scripts"
        for path in (ROOT / "scripts").rglob("*.py"):
            self.put(path.relative_to(ROOT), path.read_text(encoding="utf-8"))
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        self.put("src/fixture.rs", 'fn f() { sqlx::query("SELECT 1"); }\n#[cfg(test)] mod tests {}\n' +
                 "pub fn fixture() {}\n" * 1200)
        program = """
import sys
from pathlib import Path
sys.path.insert(0, str(Path.cwd()))
from ci.rust_test_sources import walk
root = Path.cwd().parent
source = root / 'src/fixture.rs'
def report_imports():
    for module in sys.modules.copy().values():
        path = getattr(module, '__file__', None)
        if path and Path(path).is_relative_to(Path.cwd()):
            print(Path(path).relative_to(Path.cwd()).as_posix())
inventory = walk(source, root, production=True)
report_imports()
from rust_sql_inventory import collect_sql
result = collect_sql(root, inventory)
assert result['counts']['literal'] == 1
report_imports()
from check_config_snapshot_readers import production_sources
from generate_inventory_docs import test_line_numbers
from audit_maintainability.checks.giant_file_ratchet import CHECK
assert not production_sources(root, [source], set(), [])[1]
assert test_line_numbers(source.read_text(), source) == {2}
assert any(row.extra.get('delta') == '2' for row in CHECK.runner(set()))
"""

        def scan():
            imports = subprocess.check_output([sys.executable, "-IB", "-c", program], cwd=scripts, text=True)
            return imports.splitlines(), set((self.repo / ".git").rglob("*.marshal"))

        imports, entries = scan()
        self.assertTrue(imports)
        self.assertEqual(len(entries), 5)
        self.put("scripts/unrelated.py", "x = 1")
        self.assertEqual(scan()[1], entries)
        expected = Counter(imports)
        expected.update({"check_config_snapshot_readers.py": 1, "rust_production.py": 1, "rust_cfg.py": 2,
                         "ci/rust_test_sources.py": 3, "rust_lex.py": 3, "giant_file_progress.py": 1,
                         "audit_maintainability/checks/giant_files.py": 1,
                         "audit_maintainability/checks/giant_file_ratchet.py": 1})
        expected["generate_inventory_docs.py"] = 2
        for name, affected in expected.items():
            with self.subTest(module=name):
                with (scripts / name).open("a") as script:
                    script.write("\n")
                before = entries
                _, entries = scan()
                self.assertEqual(len(entries - before), affected)

    def test_audit_reuses_only_base_module_counts_outside_ci(self):
        from audit_maintainability.checks import giant_file_ratchet as audit

        def run(ci="false"):
            err = io.StringIO()
            with mock.patch.dict(P.os.environ, {"GITHUB_ACTIONS": ci, "GFP_EVENT_NAME": ""}), \
                    mock.patch.multiple(audit.common, REPO_ROOT=self.repo, SRC_ROOT=self.repo / "src"), \
                    redirect_stderr(err):
                return list(audit.CHECK.runner(set())), err.getvalue()

        self.put("src/extra.rs", "pub fn extra() {}\n" * 1000)
        self.git("update-ref", "refs/remotes/origin/main", self.commit("unregistered giant"))
        self.put("src/fixture.rs", "pub fn fixture() {}\n" * 1201)
        grown = self.commit("growth")
        initial = run("true")
        self.assertFalse((self.repo / ".git/adk-module-layer-cache").exists())
        self.assertIn("+1 raw lines", initial[0][0].message)
        self.assertIn("unregistered giant: 'src/extra.rs'", initial[1])
        self.assertEqual(run(), initial)
        with mock.patch.object(audit._INVENTORY, "collect_modules", side_effect=OSError("base source unavailable")):
            self.assertEqual(run(), initial)
            with self.assertRaisesRegex(OSError, "base source unavailable"):
                run("true")
        self.git("update-ref", "refs/remotes/origin/main", grown)
        self.assertEqual(run(), ([], initial[1]))

    def test_real_snapshot_one_line_shrink_equal_and_growth_pass(self):
        for size, warns in ((1199, False), (1200, False), (1201, True)):
            rc, evidence, err = self.run_pr({"src/fixture.rs": "pub fn fixture() {}\n" * size})
            self.assertEqual(rc, 0, (evidence, err))
            self.assertEqual(any("giant growth" in w for w in evidence["warnings"]), warns)

    def test_real_snapshot_archive_restores_files_and_rejects_symlink(self):
        snapshot = Path(self.temp.name) / "snapshot"
        snapshot.mkdir()
        P.archive(self.base, snapshot)
        expected = sorted(self.git("ls-tree", "-r", "--name-only", self.base).splitlines())
        extracted = sorted(path.relative_to(snapshot).as_posix()
                           for path in snapshot.rglob("*") if path.is_file())
        self.assertEqual(extracted, expected)
        self.assertEqual((snapshot / "src/fixture.rs").read_text(), "pub fn fixture() {}\n" * 1200)

        (self.repo / "docs").mkdir(exist_ok=True)
        (self.repo / "docs/link").symlink_to("../src/fixture.rs")
        linked = self.commit("symlink")
        rejected = Path(self.temp.name) / "rejected"
        rejected.mkdir()
        with self.assertRaises(RuntimeError):
            P.archive(linked, rejected)
        self.assertEqual(list(rejected.iterdir()), [])

    def test_real_snapshot_new_giant_warns(self):
        rc, evidence, _ = self.run_pr({"src/new.rs": "pub fn new() {}\n" * 1000})
        self.assertEqual(rc, 0, evidence)
        self.assertTrue(any("src/new.rs" in warning for warning in evidence["warnings"]))

    def test_real_snapshot_inline_test_growth_warns_in_raw_delta(self):
        text = "pub fn fixture() {}\n" * 1200 + "#[cfg(test)]\nmod tests {\nfn test_helper() {}\n}\n"
        rc, evidence, err = self.run_pr({"src/fixture.rs": text})
        self.assertEqual(rc, 0, evidence)
        self.assertIn("src/fixture.rs: +4 raw lines", err)
        self.assertIn("production LoC 1200 -> 1200", err)

    def test_real_snapshot_unreadable_source_measurement_fails(self):
        rc, evidence, _ = self.run_pr({"src/fixture.rs": b"\xff"})
        self.assertEqual(rc, 2, evidence)
        self.assertEqual(evidence["verdict"], "fail")

    def test_real_snapshot_invalid_metadata_document_fails(self):
        rc, evidence, _ = self.run_pr({P.METADATA: "{broken"})
        self.assertEqual(rc, 2, evidence)
        self.assertEqual(evidence["verdict"], "fail")
