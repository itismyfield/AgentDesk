"""Exercise list policy through real union merges and the required PR job."""

from __future__ import annotations

import functools
import hashlib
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

from scripts.ci import rust_test_sources
from scripts.ci.script_check_registry import registry_text


ROOT = Path(__file__).resolve().parents[1]
GUARD = ROOT / "scripts/ci/list_merge_guard.py"
REASONS = "scripts/ci/test-removal-justifications.txt"
RELOCATIONS = "scripts/ci/rust_test_relocations.txt"
SOURCE_GUARDS = "scripts/ci/source_text_guard_allowlist.txt"
EXTRA_SEEDS = {
    SOURCE_GUARDS: "# Source guards\n# Crate and test\ncrate a::test | lexer | needed\n",
    RELOCATIONS: "# Relocations\ncrate src/old.rs a::test crate src/new.rs b::test\n",
    "scripts/ci/test_wait_allowlist.txt": "# Waits\nsrc/a.rs\n",
}
FILES = (REASONS, *EXTRA_SEEDS)
FIXTURE = ROOT / "tests/fixtures/list_merge/delete-modify"


def fixture_state(side):
    return {REASONS: (FIXTURE / side / Path(REASONS).name).read_text()}


SEED = {**fixture_state("base"), **EXTRA_SEEDS}


def production_body():
    script = registry_text(ROOT)
    registration = 'if run_check contracts "Union list merge guard and required CI contract"; then\n'
    return script.split(registration, 1)[1].split('"$PYTHON" -m unittest tests.test_list_merge_guard\n', 1)[0]


def install_guard(repo):
    scripts = repo.root / "scripts/ci"
    scripts.mkdir(exist_ok=True, parents=True)
    for name in ("list_merge_guard.py", "list_merge.py", "statecharts_tlc.py", "rust_test_sources.py",
                 "rust_test_relocations.py", "source_guard_rows.py", "nextest_removal.py", "merge_candidate.py",
                 "wait_allow_entries.py"):
        source = ROOT / "scripts/ci" / name
        if source.exists():
            shutil.copyfile(source, scripts / name)


def run_production(repo, **overrides):
    env = {**os.environ, "GFP_EVENT_NAME": "pull_request", "GFP_BASE_SHA": repo.base,
           "GFP_HEAD_SHA": repo.theirs, "GFP_CANDIDATE_SHA": repo.git("rev-parse", "HEAD").stdout.strip(),
           "PYTHON": sys.executable}
    env.update(overrides)
    return subprocess.run(["bash", "-euo", "pipefail", "-c", production_body()],
                          cwd=repo.root, env=env, capture_output=True, text=True)


class _GitRepo:
    def __init__(self, root: Path):
        self.root = root

    def git(self, *args, check=True):
        result = subprocess.run(["git", "-C", str(self.root), *args], text=True,
                                capture_output=True)
        if check and result.returncode:
            raise AssertionError(f"git {args}: {result.stdout}{result.stderr}")
        return result

    def write(self, path, text):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def commit(self, message):
        self.git("add", ".")
        self.git("commit", "-qm", message, "--allow-empty")
        return self.git("rev-parse", "HEAD").stdout.strip()


@functools.cache
def _base_repo():
    tmp = tempfile.TemporaryDirectory(prefix="list-base-")
    unittest.addModuleCleanup(tmp.cleanup)
    unittest.addModuleCleanup(_base_repo.cache_clear)
    seed = _GitRepo(Path(tmp.name))
    seed.git("init", "-q", "-b", "ours")
    seed.git("config", "user.email", "fixture@example.invalid")
    seed.git("config", "user.name", "List merge fixture")
    seed.git("config", "commit.gpgsign", "false")
    seed.write(".gitattributes", "".join(f"{p} merge=union\n" for p in FILES))
    for path, text in SEED.items():
        seed.write(path, text)
    return seed.root, seed.commit("base")


class MergeRepo(_GitRepo):
    def __init__(self, root: Path):
        super().__init__(root)
        template, self.base = _base_repo()
        shutil.copytree(template, root, dirs_exist_ok=True)

    def merge(self, ours=None, theirs=None):
        for path, text in (ours or {}).items():
            self.write(path, text)
        self.ours = self.commit("ours")
        self.git("checkout", "-qb", "theirs", self.base)
        for path, text in (theirs or {}).items():
            self.write(path, text)
        self.theirs = self.commit("theirs")
        self.git("checkout", "-q", "ours")
        self.merged = self.git("merge", "--no-ff", "--no-edit", "theirs", check=False)

    def guard(self, *args):
        return subprocess.run([sys.executable, str(GUARD), self.base, self.ours, self.theirs,
                               "--repo", str(self.root), *args], capture_output=True, text=True)


class UnionMergeGuardTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="list-merge-")
        self.addCleanup(self.tmp.cleanup)
        self.repo = MergeRepo(Path(self.tmp.name))

    def assert_rejected(self, message):
        result = self.repo.guard()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(message, result.stdout + result.stderr)

    def test_non_pr_ci_reads_each_input_once_and_checks_worktree(self):
        repo = self.repo
        directory = RELOCATIONS.removesuffix(".txt")
        record = f"{directory}/{hashlib.sha256(b'crate old::test').hexdigest()}.txt"
        repo.write(record, "crate src/old.rs old::test crate src/new.rs new::test\n")
        head = repo.commit("add relocation")
        trace = repo.root / ".git" / "trace.jsonl"
        env = {**os.environ, "GFP_EVENT_NAME": "push"}
        command = [sys.executable, str(GUARD), "--ci", "--repo", str(repo.root)]
        result = subprocess.run(command, env={**env, "GIT_TRACE2_EVENT": str(trace)},
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [event["argv"] for event in map(json.loads, trace.read_text().splitlines())
                 if event["event"] == "start"]
        self.assertEqual([args[-1] for args in calls if "show" in args], [f"{head}:{record}"])
        self.assertEqual(sum("cat-file" in args and "--batch" in args for args in calls), 1)
        self.assertEqual([args[-3] for args in calls if "ls-tree" in args and args[-1] == f"{directory}/"], [head])

        repo.write(REASONS, SEED[REASONS].replace("agentdesk a::test | removed | original\n", ""))
        result = subprocess.run(command, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f"FAIL {REASONS}: missing keys", result.stderr)

    def test_delete_modify_resurrection(self):
        self.repo.merge(fixture_state("ours"), fixture_state("theirs"))
        self.assertEqual(self.repo.merged.returncode, 0)
        self.assertIn("changed", (self.repo.root / REASONS).read_text())
        self.assert_rejected("unexpected keys")

    def test_modify_modify(self):
        self.repo.merge({REASONS: SEED[REASONS].replace("original", "ours")},
                        {REASONS: SEED[REASONS].replace("original", "theirs")})
        self.assertEqual(self.repo.merged.returncode, 0)
        self.assert_rejected("listed twice")

    def test_missing_row(self):
        path = "docs/statecharts/expected/New.tsv"
        self.repo.merge(theirs={path: "New.cfg\tNew\t-\n"})
        self.assertEqual(self.repo.merged.returncode, 0)
        (self.repo.root / path).unlink()
        self.assert_rejected("missing keys")

    def test_expectations_batch_per_ref_preserves_merge_and_missing_rows(self):
        repo = self.repo
        directory = "docs/statecharts/expected"
        repo.write(f"{directory}/A.tsv", "# 설명\r\nA.cfg\tA\t-\r\n")
        repo.write(f"{directory}/nested/B.tsv", "B.cfg\tB\t-")
        repo.base = repo.commit("two expectation files")
        path = f"{directory}/D.tsv"
        repo.merge({f"{directory}/C.tsv": "C.cfg\tC\t-\n"}, {path: "D.cfg\tD\t-\nE.cfg\tE\t-\n"})
        self.assertEqual(repo.merged.returncode, 0, repo.merged.stderr)

        trace = repo.root / ".git" / "trace.jsonl"
        with patch.dict(os.environ, {"GIT_TRACE2_EVENT": str(trace)}):
            result = repo.guard("--result", "HEAD")
        self.assertEqual(result.returncode, 0, result.stderr)
        repo.write(path, "E.cfg\tE\t-\n")
        missing = repo.guard()
        self.assertEqual(missing.returncode, 1, missing.stderr)
        self.assertIn(f"{directory}: missing keys=['D.cfg']", missing.stderr)

        calls = [event["argv"] for event in map(json.loads, trace.read_text().splitlines())
                 if event["event"] == "start"]
        self.assertEqual([args[-1] for args in calls if "show" in args], [])
        reads = ["batch" if "cat-file" in args else "expectations" for args in calls
                 if ("cat-file" in args and "--batch" in args) or ("ls-tree" in args and args[-1] == directory)]
        self.assertEqual(reads, ["batch"] + ["expectations", "batch"] * 4)

    def test_duplicate_wait_allowlist_row(self):
        wait = "scripts/ci/test_wait_allowlist.txt"
        self.repo.merge(theirs={wait: SEED[wait] + "src/b.rs\n"})
        self.assertEqual(self.repo.merged.returncode, 0)
        self.repo.write(wait, SEED[wait] + "src/b.rs\nsrc/b.rs\n")
        self.assert_rejected("duplicate entry src/b.rs")

    def test_overlapping_scope(self):
        row = "agentdesk zz::test | removed | "
        self.repo.merge({REASONS: SEED[REASONS] + row + "all platforms\n"},
                        {REASONS: SEED[REASONS] + row + "[platform=windows] one platform\n"})
        self.assertEqual(self.repo.merged.returncode, 0)
        self.assert_rejected("listed twice")

    def test_resolved_modify_modify_still_rejected(self):
        self.repo.merge({REASONS: SEED[REASONS].replace("original", "ours")},
                        {REASONS: SEED[REASONS].replace("original", "theirs")})
        self.repo.write(REASONS, SEED[REASONS].replace("original", "ours"))
        self.assert_rejected("different edits")

    def test_concurrent_different_additions_still_rejected_after_resolution(self):
        prefix = SEED[REASONS] + "agentdesk zz::test | removed | "
        self.repo.merge({REASONS: prefix + "ours\n"}, {REASONS: prefix + "theirs\n"})
        self.repo.write(REASONS, prefix + "ours\n")
        self.assert_rejected("different edits")

    def test_unilateral_delete_and_modify_are_preserved(self):
        self.repo.merge({REASONS: SEED[REASONS].replace("agentdesk a::test | removed | original\n", "")},
                        {SOURCE_GUARDS: SEED[SOURCE_GUARDS].replace("needed", "still needed")})
        result = self.repo.guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.repo.write(REASONS, SEED[REASONS])
        self.assert_rejected("unexpected keys")

    def test_deleted_key_cannot_be_restored_in_result(self):
        self.repo.merge({REASONS: SEED[REASONS].replace("agentdesk a::test | removed | original\n", "")})
        self.assertEqual(self.repo.merged.returncode, 0)
        self.repo.write(REASONS, SEED[REASONS])
        self.assert_rejected("unexpected keys")

    def test_identical_edits_merge_once(self):
        change = {REASONS: SEED[REASONS].replace("original", "same")}
        self.repo.merge(change, change)
        result = self.repo.guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_different_explicit_scopes_are_allowed(self):
        prefix = SEED[REASONS] + "agentdesk zz::test | removed | "
        self.repo.merge({REASONS: prefix + "[platform=linux] linux\n"},
                        {REASONS: prefix + "[platform=windows] windows\n"})
        result = self.repo.guard("--normalize")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_empty_and_malformed_result_fail(self):
        self.repo.merge()
        for content, message in (("# header only\n", "missing keys"), ("not a row\n", "need `<binary-id>")):
            with self.subTest(content=content):
                self.repo.write(REASONS, content)
                self.assert_rejected(message)

    def test_unsorted_historical_inputs_normalize_without_changing_rows(self):
        old = {REASONS: "\n".join(SEED[REASONS].splitlines()[::-1]) + "\n"}
        self.repo.merge(old)
        self.assert_rejected("not sorted")
        result = self.repo.guard("--normalize")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for path in FILES:
            self.assertEqual((self.repo.root / path).read_text(), SEED[path])

    def test_normalization_does_not_hide_duplicates_or_drop_comments(self):
        self.repo.merge()
        before = SEED[SOURCE_GUARDS] + "crate a::test | lexer | duplicate\n"
        self.repo.write(SOURCE_GUARDS, before)
        result = self.repo.guard("--normalize")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("listed twice", result.stderr)
        self.assertEqual((self.repo.root / SOURCE_GUARDS).read_text(), before)

    def test_unknown_ref_and_wrong_merge_base_fail(self):
        self.repo.merge(theirs={REASONS: SEED[REASONS].replace("original", "changed")})
        self.repo.base = "missing-ref"
        self.assert_rejected("git")
        self.repo.base = self.repo.theirs
        self.assert_rejected("merge-base")

    def test_squashed_branch_uses_actual_common_ancestor(self):
        self.repo.merge(theirs={SOURCE_GUARDS: SEED[SOURCE_GUARDS] + "crate new::test | lexer | needed\n"})
        self.repo.git("checkout", "-qB", "squashed", self.repo.base)
        self.repo.git("merge", "--squash", "theirs")
        self.repo.ours = self.repo.commit("squash landing")
        result = self.repo.guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_independent_additions_normalize_identically_in_both_directions(self):
        changes = []
        for letter in ("b", "c"):
            changes.append({SOURCE_GUARDS: SEED[SOURCE_GUARDS] + f"crate {letter}::test | lexer | needed\n",
                            REASONS: SEED[REASONS] + f"agentdesk {letter}::test | removed | {letter}\n"})
        self.repo.merge(*changes)
        self.assertEqual(self.repo.merged.returncode, 0)
        normalized = self.repo.guard("--normalize")
        self.assertEqual(normalized.returncode, 0, normalized.stdout + normalized.stderr)
        forward = {path: (self.repo.root / path).read_bytes() for path in FILES}
        self.repo.git("checkout", "-q", "--", *FILES)
        self.repo.git("checkout", "-q", "theirs")
        reverse = self.repo.git("merge", "--no-ff", "--no-edit", self.repo.ours)
        self.assertEqual(reverse.returncode, 0)
        self.repo.ours, self.repo.theirs = self.repo.theirs, self.repo.ours
        normalized = self.repo.guard("--normalize")
        self.assertEqual(normalized.returncode, 0, normalized.stdout + normalized.stderr)
        self.assertEqual(forward, {path: (self.repo.root / path).read_bytes() for path in FILES})

    def test_relocation_records_survive_independent_branch_merges(self):
        repo = self.repo
        repo.write("Cargo.toml", '[package]\nname = "crate"\n')
        repo.write("src/lib.rs", "mod left;\nmod right;\n")
        test = "#[test]\nfn moved() {}\n"
        changes, pairs = [], []
        for side in ("left", "right"):
            before, after = f"{side}::old::moved", f"{side}::new::moved"
            old_file, new_file = f"src/{side}/old.rs", f"src/{side}/new.rs"
            repo.write(f"src/{side}/mod.rs", "mod old;\n")
            repo.write(old_file, test)
            key = hashlib.sha256(f"crate {before}".encode()).hexdigest()
            changes.append({f"src/{side}/mod.rs": "mod new;\n", old_file: "", new_file: test,
                            f"scripts/ci/rust_test_relocations/{key}.txt":
                                f"crate {old_file} {before} crate {new_file} {after}\n"})
            pairs.append([["crate", before], ["crate", after]])
        repo.base = repo.commit("tests before relocation")
        repo.merge(*changes)
        self.assertEqual(repo.merged.returncode, 0, repo.merged.stderr)
        tree = repo.git("merge-tree", "--write-tree", repo.ours, repo.theirs).stdout.strip()
        self.assertEqual(tree, repo.git("rev-parse", "HEAD^{tree}").stdout.strip())
        for args in ((), ("--result", tree)):
            guarded = repo.guard(*args)
            self.assertEqual(guarded.returncode, 0, guarded.stderr)

        baseline = tempfile.TemporaryDirectory(prefix="relocations-base-")
        self.addCleanup(baseline.cleanup)
        base = Path(baseline.name) / "checkout"
        repo.git("worktree", "add", "--detach", str(base), repo.base)
        output = Path(baseline.name) / "losses.json"
        command = [sys.executable, str(ROOT / "scripts/ci/rust_test_sources.py"), "--repo-root", str(repo.root),
                   "removed", "--base-root", str(base), "--json-out", str(output)]
        result = subprocess.run(command, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(output.read_text())["relocated"],
                         {platform: pairs for platform in ("linux", "macos", "windows")}, result.stdout)

        record, row = next((path, row) for path, row in changes[0].items() if path.endswith(".txt"))
        repo.write(record, row.replace("src/left/new.rs", "src/left/wrong.rs"))
        result = subprocess.run(command, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(output.read_text())["removed"]["linux"], ["left::old::moved"])
        self.assert_rejected("merged rows differ")
        (repo.root / record).unlink()
        self.assert_rejected("missing keys")

        repo.write(record, row)
        repo.write(RELOCATIONS, SEED[RELOCATIONS] + row)
        result = subprocess.run(command, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("a test ID appears in more than one row", result.stderr)


class SourceRelocationTest(unittest.TestCase):
    def test_relocations_reuse_package_features_within_and_across_binaries(self):
        with tempfile.TemporaryDirectory() as tmp:
            base_root, head_root = Path(tmp) / "base", Path(tmp) / "head"
            features = '[features]\ndefault = ["enabled"]\nenabled = []\n'
            for root, module in ((base_root, "old"), (head_root, "new")):
                other = root / "other"
                (root / "src").mkdir(parents=True)
                (other / "src").mkdir(parents=True)
                (root / "Cargo.toml").write_text('[package]\nname = "root"\n'
                                                '[workspace]\nmembers = ["other"]\n' + features)
                (other / "Cargo.toml").write_text('[package]\nname = "other"\n' + features)
                (root / "src/within.rs").write_text(
                    'mod left { #[test] fn within() {} }\n'
                    'mod right { #[allow(dead_code)] #[test] fn within() {} }\n')
                from_root = '#[path = "../other/src/shared.rs"] mod shared;\n'
                (root / "src/lib.rs").write_text(f'#[path = "within.rs"] mod {module};\n'
                                                 + (from_root if root == base_root else ""))
                (other / "src/lib.rs").write_text("" if root == base_root else "mod shared;\n")
                (other / "src/shared.rs").write_text(
                    '#[cfg(all(unix, feature = "enabled"))]\n'
                    + ("" if root == base_root else "#[allow(dead_code)]\n") + "#[test] fn across() {}\n")

            base, _, base_libs = rust_test_sources.platform_tests(base_root)
            head, _, head_libs = rust_test_sources.platform_tests(head_root)
            with patch.object(rust_test_sources, "default_features",
                              wraps=rust_test_sources.default_features) as lookup:
                losses = rust_test_sources._source_losses(base_root, head_root, base, head, base_libs, head_libs)

            within = [(("root", f"old::{side}::within"), ("root", f"new::{side}::within"))
                      for side in ("left", "right")]
            across = [(("root", "shared::across"), ("other", "shared::across"))]
            self.assertEqual(losses["relocated"], {"linux": within + across, "macos": within + across,
                                                   "windows": within})
            self.assertEqual(losses["removed"], dict.fromkeys(rust_test_sources.PLATFORMS, []))
            self.assertCountEqual([call.args[0] for call in lookup.call_args_list],
                                  [base_root, base_root / "other", head_root, head_root / "other"])


class RequiredListGuardWiringTest(unittest.TestCase):
    def test_merge_repos_share_only_the_initial_commit_id(self):
        with tempfile.TemporaryDirectory() as first, tempfile.TemporaryDirectory() as second:
            with patch.object(subprocess, "run", wraps=subprocess.run) as run:
                left = MergeRepo(Path(first))
                right = MergeRepo(Path(second))
            self.assertLessEqual(sum("init" in call.args[0] for call in run.call_args_list), 1)
            self.assertEqual(left.base, right.base)
            left.git("checkout", "-qb", "theirs")
            left.write(REASONS, "staged\n")
            left.git("add", REASONS)
            left.write(REASONS, "unstaged\n")
            self.assertEqual(right.git("rev-parse", "HEAD").stdout.strip(), right.base)
            self.assertEqual(right.git("status", "--porcelain", "-b").stdout, "## ours\n")
            for path, text in SEED.items():
                self.assertEqual((right.root / path).read_text(), text)
            right.merge(fixture_state("ours"), fixture_state("theirs"))
            self.assertEqual(right.merged.returncode, 0, right.merged.stderr)
            self.assertIn("changed", (right.root / REASONS).read_text())
            self.assertEqual(left.git("show", f":{REASONS}").stdout, "staged\n")
            self.assertEqual((left.root / REASONS).read_text(), "unstaged\n")

    def test_union_is_checked_by_required_job_on_all_paths(self):
        attributes = subprocess.check_output(["git", "check-attr", "merge", "--", *FILES],
                                             cwd=ROOT, text=True).splitlines()
        self.assertEqual(attributes, [f"{path}: merge: agentdesk-list" for path in FILES])
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci-pr.yml").read_text())["jobs"]
        job = jobs["scripts_contracts"]
        self.assertIn("scripts_contracts", jobs["required_contexts"]["needs"])
        self.assertEqual(job["if"], "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.result != 'skipped' }}")
        checkout = next(step for step in job["steps"] if step.get("uses", "").startswith("actions/checkout@"))
        self.assertEqual(checkout["with"]["fetch-depth"], 0)
        step = next(step for step in job["steps"] if step.get("run") == "./scripts/ci-script-checks.sh")
        self.assertNotIn("if", step)
        self.assertFalse(step.get("continue-on-error", False))
        self.assertEqual(step["env"]["GFP_BASE_SHA"], "${{ github.event.pull_request.base.sha }}")
        self.assertEqual(step["env"]["GFP_HEAD_SHA"], "${{ github.event.pull_request.head.sha }}")
        self.assertEqual(step["env"]["GFP_EVENT_NAME"], "${{ github.event_name }}")
        self.assertEqual(step["env"]["GFP_CANDIDATE_SHA"], "${{ github.sha }}")
        self.assertEqual(step["env"]["SCRIPT_CHECK_SHARD"], "contracts")
        title = "Union list merge guard and required CI contract"
        body = production_body()
        from scripts.ci.script_check_inputs import skipped_checks
        for paths in ('["README.md"]', '["docs/statecharts/expected/Model.tsv"]', '[".gitattributes"]'):
            self.assertNotIn(title, skipped_checks({"GITHUB_EVENT_NAME": "pull_request",
                              "SCRIPT_CHECK_CHANGES_RESULT": "success", "SCRIPT_CHECK_CHANGED_FILES": paths}))
        with tempfile.TemporaryDirectory(prefix="list-wiring-") as directory:
            repo = MergeRepo(Path(directory))
            repo.merge(theirs={SOURCE_GUARDS: SEED[SOURCE_GUARDS] + "crate new::test | lexer | needed\n"})
            install_guard(repo)
            env = {**os.environ, "GFP_EVENT_NAME": "pull_request", "GFP_BASE_SHA": repo.ours,
                   "GFP_HEAD_SHA": repo.theirs, "GFP_CANDIDATE_SHA": repo.git("rev-parse", "HEAD").stdout.strip(),
                   "PYTHON": sys.executable}
            good = subprocess.run(["bash", "-euo", "pipefail", "-c", body],
                                  cwd=repo.root, env=env, capture_output=True, text=True)
            self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
            repo.write(SOURCE_GUARDS, SEED[SOURCE_GUARDS])
            bad = subprocess.run(["bash", "-euo", "pipefail", "-c", body],
                                 cwd=repo.root, env=env, capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("missing keys", bad.stderr)
            env.pop("GFP_HEAD_SHA")
            missing_ref = subprocess.run(["bash", "-euo", "pipefail", "-c", body],
                                         cwd=repo.root, env=env, capture_output=True, text=True)
            self.assertNotEqual(missing_ref.returncode, 0)
            self.assertIn("needs its head SHA", missing_ref.stderr)


class CandidateProvenanceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="list-candidate-")
        self.addCleanup(self.tmp.cleanup)
        self.repo = MergeRepo(Path(self.tmp.name))
        install_guard(self.repo)

    def test_stale_event_base_preserves_main_only_rows(self):
        main = SEED[SOURCE_GUARDS] + "crate main::test | lexer | main\n"
        head = SEED[REASONS] + "agentdesk zz::test | removed | head\n"
        self.repo.merge({SOURCE_GUARDS: main}, {REASONS: head})
        self.assertEqual(self.repo.merged.returncode, 0)
        result = run_production(self.repo)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("ours=" + self.repo.ours, result.stdout)

    def test_candidate_must_equal_checked_out_head(self):
        self.repo.merge()
        result = run_production(self.repo, GFP_CANDIDATE_SHA=self.repo.theirs)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("not checked-out HEAD", result.stderr)

    def test_candidate_must_have_exactly_two_parents(self):
        self.repo.merge()
        tree = self.repo.git("rev-parse", "HEAD^{tree}").stdout.strip()
        for parents in ((self.repo.ours,), (self.repo.ours, self.repo.theirs, self.repo.base)):
            with self.subTest(parents=len(parents)):
                args = [arg for parent in parents for arg in ("-p", parent)]
                candidate = self.repo.git("commit-tree", tree, *args, "-m", "invalid parent count").stdout.strip()
                self.repo.git("checkout", "-q", "--detach", candidate)
                result = run_production(self.repo)
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertIn("provenance mismatch", result.stderr)

    def test_second_parent_must_equal_event_head(self):
        self.repo.merge()
        result = run_production(self.repo, GFP_HEAD_SHA=self.repo.base)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("provenance mismatch", result.stderr)

    def test_event_base_must_be_ancestor_of_first_parent(self):
        self.repo.merge()
        tree = self.repo.git("rev-parse", self.repo.base + "^{tree}").stdout.strip()
        unrelated = self.repo.git("commit-tree", tree, "-m", "unrelated root").stdout.strip()
        result = run_production(self.repo, GFP_BASE_SHA=unrelated)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("provenance mismatch", result.stderr)

    def test_delete_modify_fixture_is_rejected_by_production_shell(self):
        self.repo.merge(fixture_state("ours"), fixture_state("theirs"))
        self.assertEqual(self.repo.merged.returncode, 0)
        result = run_production(self.repo)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("unexpected keys", result.stderr)
        result = subprocess.run([sys.executable, str(GUARD), "--base", self.repo.base,
                                 "--ours", self.repo.ours, "--theirs", self.repo.theirs,
                                 "--merged", str(self.repo.root), "--repo", str(self.repo.root)],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("unexpected keys", result.stderr)

    def test_local_api_worktree_tree_and_exit_codes(self):
        self.repo.merge()
        argv = [sys.executable, str(GUARD), "--base", self.repo.base, "--ours", self.repo.ours,
                "--theirs", self.repo.theirs, "--repo", str(self.repo.root)]
        for merged in (str(self.repo.root), self.repo.git("rev-parse", "HEAD^{tree}").stdout.strip()):
            with self.subTest(merged=merged):
                result = subprocess.run([*argv, "--merged", merged], capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.repo.write(REASONS, "# empty result\n")
        result = subprocess.run([*argv, "--merged", str(self.repo.root)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        invalid = argv.copy()
        invalid[invalid.index("--base") + 1] = "missing-ref"
        result = subprocess.run([*invalid, "--merged", str(self.repo.root)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("git", result.stderr)


if __name__ == "__main__":
    unittest.main()
