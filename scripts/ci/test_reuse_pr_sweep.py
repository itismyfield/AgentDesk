"""Exercise the reuse workflow's Git, GitHub Actions and artifact boundaries."""

from contextlib import chdir, redirect_stdout
import hashlib
from io import BytesIO, StringIO
import json
import os
from pathlib import Path
import shutil
import subprocess
import unittest
from unittest.mock import patch
from zipfile import ZipFile

from tests import test_nextest_ci as fixtures
from tests import test_nextest_timings as timing_fixtures

from scripts.ci import reuse_pr_sweep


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
            self.worker_artifacts(self.plan)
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
            for name in ("Audit worker results", "Upload reusable sweep evidence")
        ]

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.checkout), *args], text=True).strip()

    def commit(self, source):
        (self.checkout / "source").write_text(source)
        self.git("add", "source")
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.com", "commit", "-qm", source)
        return self.git("rev-parse", "HEAD")

    def invoke(self, *, omitted=None, expired=False, tampered=False):
        blob = BytesIO()
        with ZipFile(blob, "w") as archive:
            archive.write(self.dir / "plan/plan.json", "nextest/plan/plan.json")
            for path in (self.dir / "results").glob("worker-*/*"):
                if (path.parent.name, path.name) != omitted:
                    archive.write(path, f"nextest-results/{path.parent.name}/{path.name}")
        data = blob.getvalue()
        endpoints = {
            f"commits/{self.landed}/pulls?per_page=100": [self.pull],
            f"actions/workflows/ci-pr.yml/runs?event=pull_request&head_sha={self.head['sha']}&per_page=20":
                {"workflow_runs": [self.run]},
            "actions/runs/7/artifacts?per_page=100": {"artifacts": [{
                "name": f"nextest-reuse-{self.merge}", "expired": expired, "id": 17,
                "size_in_bytes": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest(),
            }]},
            f"git/commits/{self.merge}": self.merge_commit,
            "actions/artifacts/17/zip": data + b"x" if tampered else data,
            "actions/runs/7/attempts/1/jobs?per_page=100": {"jobs": self.jobs},
            "actions/runs/7": self.run,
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
                reuse_pr_sweep.main()
        return output.getvalue()

    def test_matching_tree_reuses_full_sweep_and_changed_main_tree_falls_back(self):
        # A different commit ID models a squash merge. The first push carries the same tree.
        self.assertNotEqual(self.merge, self.landed)
        self.assertIn("Reused CI PR #123", self.invoke())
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
        for target, changes, options in (
            (self.pull, {"head": {**self.head, "repo": {"full_name": "fork/repo"}}}, {}),
            (self.run, {"run_attempt": 2}, {}),
            (self.run, {"conclusion": "cancelled"}, {}),
            ({}, {}, {"expired": True}),
            ({}, {}, {"tampered": True}),
            ({}, {}, {"omitted": ("worker-0", "junit.xml")}),
            (non_lib, {"conclusion": "skipped"}, {}),
        ):
            with self.subTest(changes=changes, options=options), patch.dict(target, changes):
                self.assertIn("will run the full sweep", self.invoke(**options))
                self.assertFalse((self.dir / "nextest-reused").exists())
                self.assertFalse((self.dir / "outputs").exists())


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
