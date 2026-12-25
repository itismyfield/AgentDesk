import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from unittest import mock

from tests.test_nextest_ci import BASE_CONFIG, BIN, Fixture, ROOT, junit, nci


class BaseRerun(Fixture):
    def setUp(self):
        super().setUp()
        self.repo = self.dir / "checkout"
        self.repo.mkdir()

        def git(*args):
            return subprocess.check_output(["git", *args], cwd=self.repo, text=True).strip()

        git("init", "-q", "-b", "main")
        git("config", "user.name", "Fixture")
        git("config", "user.email", "fixture@example.com")
        self.write("checkout/.config/nextest.toml", BASE_CONFIG)
        marker = self.write("checkout/tree", "base")
        git("add", ".")
        git("commit", "-qm", "base")
        self.base = git("rev-parse", "HEAD")
        git("switch", "-qc", "pr")
        marker.write_text("pr")
        git("commit", "-qam", "pr")
        git("switch", "-q", "main")
        git("merge", "-q", "--no-ff", "pr", "-m", "merge")
        self.sha = git("rev-parse", "HEAD")
        (self.repo / "scripts").symlink_to(ROOT / "scripts", target_is_directory=True)
        names = [f"m::id{i}" for i in range(6)]
        self.base_plan = self.plan_ok(names, sha=self.base, out="artifact/plan")
        self.base_plan["identity"]["run_id"] = "42"
        self.update_plan("artifact", self.base_plan)
        self.plan_doc = self.plan_ok(names, sha=self.sha, mode="all-once", out="nextest/plan")
        self.plan_doc["pr_scope"] = {"mode": "scoped", "reason": "fixture", "scope_workers": 1}
        self.update_plan("nextest", self.plan_doc)
        for directory in ("artifact", "nextest"):
            shutil.copyfile(self.archive, self.dir / directory / self.archive.name)
        self.summary = self.dir / "job-summary.md"
        self.env = {
            "BASE_SHA": self.base, "GITHUB_SHA": self.sha, "GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": "1",
            "RUNNER_TEMP": str(self.dir), "GITHUB_WORKSPACE": str(self.repo), "GITHUB_REPOSITORY": "owner/repo",
            "GITHUB_STEP_SUMMARY": str(self.summary), "RUNNER_ENVIRONMENT": "self-hosted",
            "GH_TOKEN": "fixture", "PATH": f"{self.dir}/bin:{Path(sys.executable).parent}:{os.environ['PATH']}",
        }
        self.enterContext(mock.patch.dict(os.environ, self.env))
        self.tool("gh", """
import json, os, shutil, sys
from pathlib import Path
root = Path(os.environ['RUNNER_TEMP'])
assert os.environ['GH_TOKEN'] == 'fixture'
source = 'ci-main.yml' if (root/'dispatched').exists() else 'ci-main-build.yml'
run = {'id': 42, 'event': 'push', 'path': '.github/workflows/' + source, 'head_branch': 'main',
       'conclusion': 'failure', 'head_sha': os.environ['BASE_SHA'],
       'head_repository': {'full_name':'owner/repo'}, 'repository': {'full_name':'owner/repo'}}
if sys.argv[1] == 'api':
    (root/'queried').touch()
    workflow = sys.argv[2].removeprefix('repos/owner/repo/actions/workflows/').split('/runs?')[0]
    assert workflow in ('ci-main-build.yml', 'ci-main.yml')
    if (root/'api-failure').exists(): sys.exit(1)
    if (root/'foreign').exists(): run['head_repository'] = {'full_name':'other/repo'}
    print(json.dumps({'workflow_runs': [run] if workflow == source else []}))
else:
    args = sys.argv[1:]
    assert args[:3] == ['run','download','42'] and args[args.index('--name')+1] == 'nextest-plan'
    assert args[args.index('--repo')+1] == 'owner/repo'
    if (root/'missing').exists(): sys.exit(1)
    shutil.copytree(root/'artifact', args[args.index('--dir')+1], dirs_exist_ok=True)
""")
        self.tool("cargo-nextest", """
import json, os, re, sys, tomllib
from pathlib import Path
args = sys.argv[1:]
assert args[:2] == ['nextest', 'run'] and '--archive-file' in args
profile = tomllib.loads(Path(args[args.index('--config-file')+1]).read_text())['profile']['ci']
selected = sorted(re.findall(r'test\\(=([\\w:]+)\\)', profile['default-filter']))
root = Path(os.environ['RUNNER_TEMP'])
failure = json.loads((root/'failure').read_text())
phase = (Path(args[args.index('--workspace-remap')+1])/'tree').read_text()
if 'GH_TOKEN' in os.environ: (root/'token-exposed').touch()
assert (Path.cwd()/'tree').read_text() == phase
assert (Path(os.environ['GITHUB_WORKSPACE'])/'tree').read_text() == phase
assert os.environ['GITHUB_SHA'] == failure[phase+'_sha']
assert len(selected) and (phase != 'base' or profile['retries'] == 0)
with (root/'calls').open('a') as out: out.write(json.dumps([phase, selected])+'\\n')
embedded = root/'checkout'
readers = failure['repo_readers'] if (embedded/'tree').read_text() == 'pr' else []
bad = {*failure[phase], *readers} & set(selected)
cases = ''.join('<testcase name="%s" time="1">%s</testcase>' % (n, '<failure/>' if n in bad else '') for n in selected)
extract = Path(args[args.index('--extract-to')+1])
built_at = '/elsewhere' if (root/'built-elsewhere').exists() else str(embedded)
(extract/'target/nextest').mkdir(parents=True, exist_ok=True)
(extract/'target/nextest/cargo-metadata.json').write_text(json.dumps({'workspace_root': built_at}))
out = extract/'nextest/ci/junit.xml'
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text('<testsuites><testsuite name="agentdesk">'+cases+'</testsuite></testsuites>')
if phase == 'pr' and os.environ.get('FIXTURE_RUN_EXIT'): sys.exit(int(os.environ['FIXTURE_RUN_EXIT']))
sys.exit(100 if bad else 0)
""")
        self.result = self.dir / "nextest-result"
        self.plan_path = self.dir / "nextest/plan/plan.json"

    def tool(self, name, body):
        script = self.write(f"bin/{name}", f"#!{sys.executable}\n{body}")
        script.chmod(0o755)

    def update_plan(self, folder, plan):
        plan["plan_digest"] = nci._plan_digest(plan)
        self.write(f"{folder}/plan/plan.json", plan)

    def worker(self, index, base_failed, infra=False, head_failed=2, repo_readers=0):
        names = sorted(self.worker_tests(self.plan_doc, index))
        self.write("failure", {"pr": names[:head_failed], "base": names[:base_failed],
                               "repo_readers": names[:repo_readers], "pr_sha": self.sha, "base_sha": self.base})
        verified, error = self.run_cli("verify-archive", "--plan", self.plan_path, "--worker", index,
                                       "--archive", self.archive, "--config", self.plan_path.parent/f"worker-{index}.toml",
                                       "--sha", self.sha, "--record", self.result)
        self.assertEqual(verified, 0, error)
        if infra:
            self.write("missing", "")
        proc = subprocess.run(["bash", "scripts/ci/nextest-pr-worker.sh", str(index), "scope" if not index else "full"],
                              cwd=self.repo, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        return proc, names[:head_failed]

    def assert_pr_checkout(self):
        self.assertEqual(subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.repo, text=True).strip(), self.sha)
        self.assertEqual((self.repo/"tree").read_text(), "pr")
        subprocess.run(["git", "diff", "--quiet", "HEAD"], cwd=self.repo, check=True)

    def test_repository_reader_broken_only_by_the_pr_stays_red(self):
        proc, failed = self.worker(1, 0, repo_readers=2)
        self.assertEqual(json.loads((self.dir/"calls").read_text().splitlines()[-1]), ["base", failed])
        self.assertEqual(proc.returncode, 100, proc.stdout)
        self.assertEqual(json.loads((self.result/"base-failed-tests.json").read_text())["tests"], [])
        self.assert_pr_checkout()

    def test_unplaced_or_unverified_base_source_never_excuses_a_failure(self):
        lock = self.repo/".git/index.lock"
        for marker in (lock, self.dir/"built-elsewhere"):
            with self.subTest(marker=marker.name):
                marker.write_text("")
                proc, _ = self.worker(1, 2)
                marker.unlink()
                self.assertEqual(proc.returncode, 100, proc.stdout)
                self.assertIn("Cannot verify base rerun", proc.stdout)
                self.assertFalse((self.result/"base-failed-tests.json").exists())
                self.assert_pr_checkout()

    def test_scope_and_full_workers_admit_only_complete_base_failure_evidence(self):
        results = self.dir / "nextest-results"
        results.mkdir()
        for index in (0, 1):
            proc, failed = self.worker(index, 2)
            self.assertEqual(proc.returncode, 0, proc.stdout)
            self.assertEqual((self.result/"exit-code").read_text().strip(), "100")
            self.assertEqual(json.loads((self.result/"base-failed-tests.json").read_text())["tests"],
                             [[BIN, name] for name in failed])
            self.assert_pr_checkout()
            self.assertEqual(json.loads((self.dir/"calls").read_text().splitlines()[-1]), ["base", failed])
            self.result.rename(results/f"worker-{index}")
        self.assertFalse((self.dir/"token-exposed").exists())
        scope = self.dir / "observation.json"
        rc, error = self.run_cli("audit", "--plan", self.plan_path, "--results", results,
                                 "--json-out", self.dir/"verdict", "--summary-out", self.dir/"summary",
                                 "--pr-scope-out", scope, "--pr-scope-result", "success", "--pr-full-result", "success")
        self.assertEqual(rc, 0, error)
        summary = (self.dir/"summary").read_text()
        for index in (0, 1):
            for name in sorted(self.worker_tests(self.plan_doc, index))[:2]:
                self.assertIn(name, summary)
                self.assertIn(name, self.summary.read_text())
        self.assertIn(self.base, summary)
        self.assertIn("42", summary)
        self.assertEqual(json.loads(scope.read_text())["scope_state"], "passed")
        self.assertEqual(json.loads(scope.read_text())["full_state"], "complete")
        self.assertEqual(nci.audit(self.plan_doc, results)["verdict"], "fail")
        import reuse_pr_sweep
        with mock.patch.dict(os.environ, {"GITHUB_EVENT_PATH": str(self.write("event", {"number": 7, "pull_request": {}})),
                                          "FULL_SCRIPT_CHECKS": "true"}):
            with self.assertRaisesRegex(ValueError, "not reusable"):
                reuse_pr_sweep.record()
        proof = results/"worker-0/base-failed-tests.json"
        evidence = json.loads(proof.read_text())
        for key, value in (("base_sha", self.sha), ("tests", []), ("base_run_id", "bogus"), ("base_run_id", 999)):
            proof.write_text(json.dumps({**evidence, key: value}))
            self.assertEqual(nci.audit(self.plan_doc, results, base_sha=self.base)["verdict"], "fail")
        proof.write_text(json.dumps(evidence))
        base_plan = results/"worker-0/base-plan.json"
        raw = base_plan.read_bytes()
        base_plan.unlink()
        self.assertEqual(nci.audit(self.plan_doc, results, base_sha=self.base)["verdict"], "fail")
        base_plan.write_bytes(raw)
        (results/"worker-0/base-junit.xml").unlink()
        self.assertEqual(nci.audit(self.plan_doc, results, base_sha=self.base)["verdict"], "fail")

    def test_dispatched_full_sweep_build_also_replays_the_base(self):
        self.write("dispatched", "")
        proc, failed = self.worker(1, 2)
        self.assertEqual(proc.returncode, 0, proc.stdout)
        self.assertEqual(json.loads((self.dir/"calls").read_text().splitlines()[-1]), ["base", failed])

    def test_mixed_base_result_keeps_worker_and_evidence_red(self):
        proc, failed = self.worker(0, 1)
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(json.loads((self.dir/"calls").read_text().splitlines()[-1]), ["base", failed])
        self.assertIn(failed[0], self.summary.read_text())
        rc, _ = self.run_cli("audit-scope-worker", "--plan", self.plan_path, "--worker", 0, "--record", self.result)
        self.assertNotEqual(rc, 0)

    def test_missing_or_invalid_artifact_never_excuses_a_failure(self):
        for damage in ("missing", "api-failure", "foreign", "digest", "scope", "run", "sha"):
            with self.subTest(damage=damage):
                if damage in ("api-failure", "foreign"):
                    self.write(damage, "")
                if damage == "digest":
                    (self.dir/"artifact"/self.archive.name).write_bytes(b"wrong")
                else:
                    shutil.copyfile(self.archive, self.dir/"artifact"/self.archive.name)
                if damage in ("scope", "run", "sha"):
                    self.base_plan["identity"].update({"scope": "linux-lib", "run_id": "42", "sha": self.base})
                    self.base_plan["identity"][{"scope":"scope", "run":"run_id", "sha":"sha"}[damage]] = "incorrect"
                    self.update_plan("artifact", self.base_plan)
                proc, _ = self.worker(1, 2, infra=damage == "missing")
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("Cannot verify base rerun", proc.stdout)
                self.assertFalse((self.result/"base-failed-tests.json").exists())
                self.assertNotIn('["base",', (self.dir/"calls").read_text())
                for marker in ("missing", "api-failure", "foreign"):
                    (self.dir/marker).unlink(missing_ok=True)

    def test_base_junit_rejects_missing_extra_duplicate_skipped_retried_or_inconsistent_results(self):
        from nextest_base_rerun import reproduced
        wanted = {(BIN, "a"), (BIN, "b")}
        a, b = ("a", "<failure/>", 1), ("b", "", 1)
        for items, code in (([a], 100), ([a, b, ("c", "", 1)], 100), ([a, a], 100), ([a, ("b", "<skipped/>", 1)], 100),
                            ([a, ("b", '<rerunFailure time="1"/>', 1)], 100), ([a, b], 0), ([a, b], 1)):
            with self.subTest(items=items, code=code), self.assertRaises(nci.PlanError):
                reproduced(self.write("replay.xml", junit(items)), nci._reported_cases, wanted, code)

    def test_clean_head_and_runner_errors_do_not_fetch_a_base(self):
        for head_failed, code in ((0, 0), (0, 100), (2, 102)):
            with self.subTest(code=code), mock.patch.dict(os.environ, {"FIXTURE_RUN_EXIT": str(code)}):
                proc, _ = self.worker(1, 2, head_failed=head_failed)
                self.assertEqual(proc.returncode, code, proc.stdout)
                self.assertFalse((self.dir/"queried").exists())
                self.assertFalse((self.result/"base-failed-tests.json").exists())
