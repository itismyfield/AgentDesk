"""Exercise the reuse workflow's Git, GitHub Actions and artifact boundaries."""

from contextlib import chdir, redirect_stdout
import hashlib
from io import BytesIO, StringIO
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

from tests import test_comment_only_ci_gate as workflow_fixtures
from tests import test_nextest_ci as fixtures
from tests import test_nextest_timings as timing_fixtures
from tests import test_pr_nextest as plan_fixtures

from scripts.ci import reuse_pr_sweep, script_check_inputs


class PrCacheGate(unittest.TestCase):
    def test_pr_sweep_policy_drives_the_plan_script_checks_and_proof_together(self):
        jobs = workflow_fixtures.WorkflowSimulation(workflow_fixtures.HEAVY_RAW, "false").jobs
        policy = next(step for step in jobs["changes"]["steps"] if step.get("id") == "sweep_policy")
        record = next(step for step in jobs["test_evidence"]["steps"] if step.get("id") == "sweep_proof")
        confirm = next(step for step in jobs["test_evidence"]["steps"]
                       if step.get("name") == "Confirm reusable sweep publication")
        plan_step = next(step for step in jobs["rust_build"]["steps"] if step.get("id") == "plan")
        render = workflow_fixtures.render
        evaluate = workflow_fixtures.evaluate
        planner = plan_fixtures.PrNextestTest()
        planner.setUp()
        self.addCleanup(planner.doCleanups)

        for base, head, attempt, same_repo, rust, full, proof in (
            ("main", "topic", "1", "true", "true", True, True),
            ("lower", "land/upper", "1", "true", "true", True, True),
            ("lower", "topic", "1", "true", "true", False, False),
            ("main", "topic", "2", "true", "true", True, False),
            ("main", "topic", "1", "false", "true", True, False),
            ("main", "topic", "1", "true", "false", True, False),
        ):
            with self.subTest(base=base, head=head, attempt=attempt, same_repo=same_repo, rust=rust):
                with tempfile.TemporaryDirectory() as directory:
                    output = Path(directory) / "output"
                    subprocess.run(["bash", "-e", "-c", policy["run"]], check=True, env={
                        **os.environ, "GITHUB_OUTPUT": str(output), "BASE_REF": base, "HEAD_REF": head,
                        "RUN_ATTEMPT": attempt, "SAME_REPO": same_repo, "RUST_TESTS": rust,
                    })
                    outputs = dict(line.split("=", 1) for line in output.read_text().splitlines())
                lookup = {"needs.changes.result": "success", "steps.audit.outcome": "success",
                          **{f"needs.changes.outputs.{key}": value for key, value in outputs.items()}}.get
                self.assertEqual(evaluate(record["if"], lookup), proof)
                self.assertFalse(evaluate(confirm["if"], {"steps.sweep_upload.outcome": "failure"}.get))
                for name in ("scripts", "scripts_guards", "scripts_census", "scripts_contracts", "scripts_contracts2"):
                    step = next(step for step in jobs[name]["steps"] if step.get("name") == "Run script checks")
                    checks = script_check_inputs.skipped_checks({
                        "GITHUB_EVENT_NAME": "pull_request",
                        "SCRIPT_CHECK_CHANGES_RESULT": render(step["env"]["SCRIPT_CHECK_CHANGES_RESULT"], lookup),
                        "SCRIPT_CHECK_CHANGED_FILES": '["src/config.rs"]',
                    })
                    self.assertEqual("Shell test suites (tests/*.sh)" not in checks, proof)
                wave = render(plan_step["env"]["PR_FULL_SWEEP"], lookup)
                with patch.dict(os.environ, {"PR_FULL_SWEEP": wave, "GITHUB_HEAD_REF": head}):
                    plan = planner.pr_plan([*plan_fixtures.NAMES, *(f"m::t{i}" for i in range(20))], workers=12)
                self.assertEqual(plan["pr_scope"]["scope_workers"] == 0, full)
                self.assertEqual(plan["universe_count"], 24)
                if full:
                    self.assertEqual(len(plan["workers"]), 12)

    def test_reuse_preserves_current_pr_cap_and_main_only_sources_leave_pr_checks_required(self):
        simulate = workflow_fixtures.WorkflowSimulation
        paths = workflow_fixtures.HEAVY_RAW
        full = simulate(paths, "false", sweep_cache="full")
        self.assertEqual(full.results["rust_build"], "skipped")
        self.assertEqual(full.gate(), "success")
        needs = {job: {"result": full.results[job]} for job in full.jobs["required_contexts"]["needs"]}
        needs["changes"]["outputs"] = full.changes
        with patch.dict(os.environ, {"PINS_OUTCOME": "success", "RUN_CANCELLED": "true"}):
            with redirect_stdout(StringIO()) as output:
                rc = fixtures.nci.main(["required-gate", "--needs-json", json.dumps(needs)])
        self.assertEqual(rc, 1)
        self.assertIn("run cancelled", output.getvalue())
        rejected_cap = simulate(paths, "false", sweep_cache="full", cap_outcome="failure")
        self.assertEqual(rejected_cap.results["scripts"], "success")
        self.assertEqual(rejected_cap.results["rust_tests"], "success")
        main_proof = simulate(paths, "false", sweep_cache="sweep")
        self.assertEqual(main_proof.results["rust_tests"], "skipped")
        self.assertEqual(main_proof.results["test_non_lib"], "skipped")
        self.assertEqual(main_proof.results["base_compare"], "success")
        self.assertEqual(main_proof.gate(), "success")
        missing_base = simulate(paths, "false", sweep_cache="sweep", forced={"base_compare": "skipped"})
        self.assertEqual(missing_base.gate(), "failure")


class ReusePrSweep(fixtures.Fixture):
    def setUp(self):
        super().setUp()
        self.repo = "owner/repo"
        self.head = {"sha": "d" * 40, "ref": "land/batch-example", "repo": {"full_name": self.repo}}
        self.checkout = self.dir / "checkout"
        self.checkout.mkdir()
        self.git("init", "-q")
        before = self.commit("base")
        self.landed = self.commit("landed")
        self.tree = self.git("rev-parse", "HEAD^{tree}")
        self.event = self.write("push.json", {"before": before})
        self.merge = fixtures.SHA
        self.plan = self.plan_ok([f"m::test_{i}" for i in range(12)], workers=12, mode="all-once")
        with patch.dict(os.environ, {"GITHUB_RUN_ATTEMPT": "1"}):
            self.worker_artifacts(self.plan, results="nextest-results")
        self.run = {
            "id": 7, "event": "pull_request", "path": ".github/workflows/ci-pr.yml",
            "repository": {"full_name": self.repo}, "head_repository": {"full_name": self.repo},
            "head_sha": self.head["sha"], "head_branch": self.head["ref"],
            "run_attempt": 1, "status": "completed", "conclusion": "success",
            "created_at": "2026-12-05T00:00:00Z",
        }
        self.pull = {
            "number": 123, "merged_at": "2026-12-05T00:01:00Z", "merge_commit_sha": self.landed,
            "base": {"ref": "main", "repo": {"full_name": self.repo}}, "head": self.head,
        }
        self.merge_commit = {"sha": self.merge, "tree": {"sha": self.tree},
                             "parents": [{"sha": before}, {"sha": self.head["sha"]}]}
        self.jobs = [{"name": name, "status": "completed", "conclusion": "success"} for name in (
            "Rust tests build and plan", "Rust tests base comparison", "Rust tests evidence",
            "Non-lib tests", "Lint runner", "CI required", "Script checks runner",
            "Script checks runner (guards)", "Script checks runner (census)",
            "Script checks runner (contracts)", "Script checks runner (contracts2)",
            *(f"Rust tests (worker {i})" for i in range(12)),
        )]
        next(j for j in self.jobs if j["name"] == "Rust tests evidence")["steps"] = [
            {"name": name, "conclusion": "success"}
            for name in ("Audit worker results", "Confirm reusable sweep publication")
        ]

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.checkout), *args], text=True).strip()

    def commit(self, source):
        (self.checkout / "source").write_text(source)
        self.git("add", "source")
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.com", "commit", "-qm", source)
        return self.git("rev-parse", "HEAD")

    def invoke(self, *, omitted=None, expired=False, tampered=False, pr=False, endpoints_extra=None,
               full_scripts=True, indexed=False):
        producer_event = self.write("producer.json", {"number": 123, "pull_request": {}})
        producer_output = self.dir / "producer-output"
        with chdir(self.checkout), patch.dict(os.environ, {
            "GITHUB_EVENT_PATH": str(producer_event), "GITHUB_OUTPUT": str(producer_output),
            "RUNNER_TEMP": str(self.dir), "FULL_SCRIPT_CHECKS": "true",
        }):
            reuse_pr_sweep.main("record")
        self.assertEqual(producer_output.read_text().splitlines()[-1], f"tree={self.git('rev-parse', 'HEAD^{tree}')}")
        blob = BytesIO()
        with ZipFile(blob, "w") as archive:
            archive.write(self.dir / "plan/plan.json", "nextest/plan/plan.json")
            if full_scripts:
                archive.write(self.dir / "nextest-results/sweep-context.json", "nextest-results/sweep-context.json")
            for path in (self.dir / "nextest-results").glob("worker-*/*"):
                if (path.parent.name, path.name) != omitted:
                    archive.write(path, f"nextest-results/{path.parent.name}/{path.name}")
        data = blob.getvalue()
        proof = {"name": f"nextest-reuse-{self.tree if pr or indexed else self.merge}", "expired": expired, "id": 17,
                 "size_in_bytes": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
                 "workflow_run": {"id": 7}}
        endpoints = {
            f"commits/{self.landed}/pulls?per_page=100": [self.pull],
            f"actions/workflows/ci-pr.yml/runs?event=pull_request&head_sha={self.head['sha']}&per_page=20":
                {"workflow_runs": [] if indexed else [self.run]},
            "actions/runs/7/artifacts?per_page=100": {"artifacts": [proof]},
            f"actions/artifacts?name=nextest-reuse-{self.tree}&per_page=30": {"artifacts": [proof]},
            f"git/commits/{self.merge}": self.merge_commit,
            "actions/artifacts/17/zip": data + b"x" if tampered else data,
            "actions/runs/7/attempts/1/jobs?per_page=100": {"jobs": self.jobs},
            "actions/runs/7": self.run,
            **(endpoints_extra or {}),
        }

        def api(repo, endpoint):
            self.assertEqual(repo, self.repo)
            result = endpoints[endpoint]
            return result if isinstance(result, bytes) else json.dumps(result).encode()

        env = {"GITHUB_REPOSITORY": self.repo, "GITHUB_SHA": self.landed, "GITHUB_EVENT_PATH": str(self.event),
               "RUNNER_TEMP": str(self.dir), "GITHUB_STEP_SUMMARY": str(self.dir / "summary"),
               "GITHUB_OUTPUT": str(self.dir / "outputs")}
        with patch.object(reuse_pr_sweep, "api", side_effect=api), patch.dict(os.environ, env), chdir(self.checkout):
            with redirect_stdout(StringIO()) as output:
                reuse_pr_sweep.main("pr" if pr else None)
        return output.getvalue()

    def test_matching_tree_reuses_full_sweep_and_changed_main_tree_falls_back(self):
        # A different commit ID models a squash merge. The first push carries the same tree.
        self.assertNotEqual(self.merge, self.landed)
        self.assertIn("Reused full sweep for PR #123", self.invoke())
        bundle = self.dir / "nextest-reused"
        plan = reuse_pr_sweep.nextest.load_plan(bundle / "plan.json")
        self.assertEqual(plan["identity"]["sha"], self.landed)
        self.assertEqual(plan["universe_digest"], self.plan["universe_digest"])
        self.assertEqual(plan["reused_from"]["sha"], self.merge)
        self.assertEqual(len(list(bundle.glob("nextest-worker-*-attempt-1/junit.xml"))), 12)
        self.assertEqual((self.dir / "outputs").read_text(), "matched=true\n")

        # Model a PR that landed after another merge changed its final tree.
        (self.dir / "outputs").unlink()
        shutil.rmtree(bundle)
        self.git("reset", "--hard", self.merge_commit["parents"][0]["sha"])
        intervening = self.commit("another merge")
        self.landed = self.commit("landed with another PR's changes")
        self.pull["merge_commit_sha"] = self.landed
        self.event.write_text(json.dumps({"before": intervening}))
        self.assertIn("tree or parents differ", self.invoke())
        self.assertFalse(bundle.exists())
        self.assertFalse((self.dir / "outputs").exists())

    def test_only_complete_first_attempt_from_the_base_repository_can_be_reused(self):
        non_lib = next(job for job in self.jobs if job["name"] == "Non-lib tests")
        evidence = next(job for job in self.jobs if job["name"] == "Rust tests evidence")
        confirmation = next(step for step in evidence["steps"]
                            if step["name"] == "Confirm reusable sweep publication")
        for target, changes, options in (
            (self.pull, {"head": {**self.head, "repo": {"full_name": "fork/repo"}}}, {}),
            (self.run, {"run_attempt": 2}, {}),
            (self.run, {"conclusion": "cancelled"}, {}),
            ({}, {}, {"expired": True}),
            ({}, {}, {"tampered": True}),
            ({}, {}, {"full_scripts": False}),
            ({}, {}, {"omitted": ("worker-0", "junit.xml")}),
            (non_lib, {"conclusion": "skipped"}, {}),
            (confirmation, {"conclusion": "skipped"}, {}),
        ):
            with self.subTest(changes=changes, options=options), patch.dict(target, changes):
                self.assertIn("will run the full sweep", self.invoke(**options))
                self.assertFalse((self.dir / "nextest-reused").exists())
                self.assertFalse((self.dir / "outputs").exists())

    def test_main_finds_the_original_proof_when_the_landed_pr_reused_it(self):
        before = self.merge_commit["parents"][0]["sha"]
        base_tree = self.git("rev-parse", f"{before}^{{tree}}")
        self.assertIn("Reused full sweep for PR #123", self.invoke(indexed=True, endpoints_extra={
            f"git/commits/{before}": {"sha": before, "tree": {"sha": base_tree}},
        }))
        self.assertEqual((self.dir / "outputs").read_text(), "matched=true\n")

    def test_stacked_pr_rebase_reuses_pr_checks_only_while_base_tree_matches(self):
        old_base = self.merge_commit["parents"][0]["sha"]
        base_tree = self.git("rev-parse", f"{old_base}^{{tree}}")
        head = self.landed
        git_identity = ("-c", "user.name=Fixture", "-c", "user.email=fixture@example.com")
        squash = self.git(*git_identity, "commit-tree", base_tree, "-m", "lower PR squash")
        rebased = self.git(*git_identity, "commit-tree", self.tree, "-p", squash, "-m", "rebased upper PR")
        self.landed = self.git(*git_identity, "commit-tree", self.tree, "-p", squash, "-p", rebased, "-m", "merge ref")
        self.git("branch", "origin/main", squash)
        self.git("checkout", "-q", "--detach", self.landed)
        self.event.write_text(json.dumps({"number": 123, "pull_request": {
            "head": {**self.head, "sha": rebased}, "base": {**self.pull["base"], "sha": squash}
        }}))
        endpoints = {
            f"git/commits/{old_base}": {"sha": old_base, "tree": {"sha": base_tree}},
            f"git/commits/{self.head['sha']}": {"tree": {"sha": self.tree}},
            f"compare/{old_base}...{self.head['sha']}?per_page=1": {"merge_base_commit": {"sha": old_base}},
        }
        self.assertIn("Reuse full from Actions run 7", self.invoke(pr=True, endpoints_extra=endpoints))
        outputs = self.dir / "outputs"
        self.assertEqual(outputs.read_text(), "mode=full\n")
        outputs.unlink()

        compare_route = f"compare/{old_base}...{self.head['sha']}?per_page=1"
        head_route = f"git/commits/{self.head['sha']}"
        for route, response in (
            (compare_route, {"merge_base_commit": {"sha": self.head["sha"]}}),
            (head_route, {"tree": {"sha": base_tree}}),
        ):
            with self.subTest(route=route):
                self.assertIn("Reuse sweep", self.invoke(pr=True, endpoints_extra={**endpoints, route: response}))
                outputs.unlink()
        event = json.loads(self.event.read_text())
        self.event.write_text(json.dumps({**event, "number": 456}))
        self.assertIn("Reuse sweep", self.invoke(pr=True, endpoints_extra=endpoints))
        outputs.unlink()
        self.event.write_text(json.dumps(event))

        endpoints[f"git/commits/{old_base}"]["tree"]["sha"] = self.tree
        self.assertIn("comparison base tree changed", self.invoke(pr=True, endpoints_extra=endpoints))
        self.assertFalse(outputs.exists())

        # The full main suite proves the sweep, leaving the PR-only gate to this PR.
        self.run.update(path=".github/workflows/ci-main.yml", event="push", head_sha=self.merge, head_branch="main")
        self.merge_commit["parents"] = [{"sha": old_base}]
        evidence = next(job for job in self.jobs if job["name"] == "Rust tests evidence")
        self.jobs = [evidence, *(job for job in self.jobs if job["name"].startswith("Rust tests (worker "))]
        self.jobs.extend({"name": name, "status": "completed", "conclusion": "success"} for name in (
            "Rust tests build and plan", "Main non-lib tests", "Main lint and non-lib tests",
            "Main script checks", "Main script checks (guards)", "Main script checks (census)",
            "Main script checks (contracts)", "Main script checks (contracts2)",
        ))
        endpoints[f"git/commits/{old_base}"]["tree"]["sha"] = base_tree
        self.assertIn("Reuse sweep from Actions run 7", self.invoke(pr=True, endpoints_extra=endpoints))
        self.assertEqual(outputs.read_text(), "mode=sweep\n")


class ReusedArtifacts(unittest.TestCase):
    def test_successful_main_reuse_supplies_all_timings_and_the_exact_base_plan(self):
        timings = timing_fixtures.TimingsScript()
        timings.setUp()
        self.addCleanup(timings.doCleanups)
        normal = timing_fixtures.worker_artifacts(2)
        bundled = {**normal["nextest-baseline"], **{
            f"{name}/junit.xml": files["junit.xml"]
            for name, files in normal.items() if "junit.xml" in files
        }}
        rc, argv, err, summary = timings.run_script({
            "runs": [timing_fixtures.main_run(7)],
            "artifacts": {"7": {"nextest-reused": bundled}},
        })
        self.assertEqual(rc, 0, err)
        self.assertEqual(argv[::2], ["--timings"] * 12)
        self.assertIn("12 JUnit reports from CI Main run 7", summary)

        comparison = fixtures.ScriptRepo()
        comparison.setUp()
        self.addCleanup(comparison.doCleanups)
        head = comparison.head_plan(["m::a", "m::b"])
        baseline = comparison.baseline(["m::a"])
        reused = comparison.dir / "artifacts/7/nextest-reused"
        reused.mkdir(parents=True)
        shutil.copyfile(baseline, reused / "plan.json")
        rc, output, summary, cargo = comparison.run_script(
            head, **comparison.main_runs(("7", "push", "completed", "success", None, False)))
        self.assertEqual(rc, 0, output)
        self.assertIn(f"baseline for {comparison.base_sha} from run 7 (completed/success)", summary)
        self.assertNotIn("archive", cargo)
