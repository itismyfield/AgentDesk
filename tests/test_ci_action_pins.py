from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import yaml

from scripts.ci import nextest_ci
from scripts.ci.check_action_pins import action_pin, audit_pins, failures


COMMIT = "1234567890abcdef" * 2 + "12345678"


class CiWorkflowTests(unittest.TestCase):
    def test_required_gate_accepts_windows_skip_only_without_rust_inputs(self):
        workflow = yaml.safe_load(Path(".github/workflows/ci-pr.yml").read_text())
        needs = {job: {"result": "success"} for job in workflow["jobs"]["required_contexts"]["needs"]}
        outputs = dict.fromkeys(("rust_tests", "rust_build", "rust_or_policy", "relay_contract", "dashboard",
                                 "relay_authority_mutations", "cross_os_rust", "high_risk_recovery"), "false")
        needs["changes"]["outputs"] = outputs
        needs["scripts_windows"]["result"] = "skipped"
        with patch.dict(os.environ, {"PINS_OUTCOME": "success"}, clear=True), redirect_stdout(io.StringIO()):
            for condition, expected in [(None, 1), ("true", 1), ("false", 0)]:
                with self.subTest(rust_compile=condition):
                    if condition:
                        outputs["rust_compile"] = condition
                    self.assertEqual(nextest_ci.main(["required-gate", "--needs-json", json.dumps(needs)]), expected)


class MainBuildReuseTests(unittest.TestCase):
    repo = "org/repo"

    def build(self, rid, status, conclusion=None):
        return {"id": rid, "event": "push", "head_branch": "main", "head_sha": COMMIT,
                "path": ".github/workflows/ci-main-build.yml", "status": status, "conclusion": conclusion,
                "repository": {"full_name": self.repo}, "head_repository": {"full_name": self.repo}}

    def archive(self, runs, attempt="1"):
        env = {"GITHUB_REPOSITORY": self.repo, "GITHUB_EVENT_NAME": "workflow_dispatch",
               "GITHUB_WORKFLOW_REF": f"{self.repo}/.github/workflows/ci-main.yml@refs/heads/main",
               "GITHUB_REF": "refs/heads/main", "GITHUB_JOB": "rust_build", "GITHUB_SHA": COMMIT,
               "GITHUB_RUN_ATTEMPT": attempt, "CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_PROFILE_TEST_DEBUG": "0"}
        self.elapsed = 0

        def advance(seconds):
            self.elapsed += seconds
            self.assertLessEqual(self.elapsed, 600)

        def command(args, **kwargs):
            if args[0] == "git":
                stdout = COMMIT
            elif args[:2] == ["gh", "api"]:
                stdout = json.dumps({"workflow_runs": runs(self.elapsed)})
            elif args[:3] == ["gh", "run", "download"]:
                if args[3] != "42":
                    return subprocess.CompletedProcess(args, 1)
                shutil.copytree(source, args[args.index("--dir") + 1])
                stdout = ""
            elif args[0] in ("rustc", "cargo-nextest"):
                stdout = f"{args[0]} 1.0"
            elif args[:3] == ["cargo", "nextest", "archive"]:
                Path(args[args.index("--archive-file") + 1]).write_text("local")
                stdout = ""
            elif args[:3] == ["cargo", "nextest", "list"]:
                binary = Path(args[args.index("--archive-file") + 1]).name
                suite = {"binary-id": binary, "testcases": {"example": {"ignored": False}}}
                stdout = json.dumps({"rust-suites": {binary: suite}})
            else:
                self.fail(args)
            return subprocess.CompletedProcess(args, 0, stdout)

        with (
            TemporaryDirectory() as directory,
            patch.dict(os.environ, env, clear=True),
            redirect_stdout(io.StringIO()),
            patch("subprocess.run", command),
            patch("time.monotonic", lambda: self.elapsed),
            patch("time.sleep", advance),
        ):
            source, out = Path(directory) / "push", Path(directory) / "main"
            with patch.dict(os.environ, GITHUB_EVENT_NAME="push"):
                self.assertEqual(nextest_ci.main(["archive", "--output", str(source), "--workspace-remap", "."]), 0)
                self.assertEqual(nextest_ci.main([
                    "plan", "--universe", str(source / "universe.json"), "--workers", "1", "--sha", COMMIT,
                    "--run-id", "42", "--rust-version", "1.0", "--nextest-version", "1.0", "--scope", "linux-lib",
                    "--target", "x86_64-unknown-linux-gnu", "--build-option", "CARGO_PROFILE_DEV_DEBUG=0",
                    "--build-option", "CARGO_PROFILE_TEST_DEBUG=0", "--output", str(source / "plan"),
                    *(source / "archive-args").read_text().splitlines()]), 0)
            self.assertEqual(nextest_ci.main(["archive", "--output", str(out), "--workspace-remap", "."]), 0)
            return {row.get("reused_run_id") for row in json.loads((out / "archives.json").read_text())}

    def test_running_push_supplies_main_archives_after_completion(self):
        def runs(seconds):
            if seconds < 15:
                return [self.build(42, "in_progress"), self.build(41, "completed", "success")]
            return [self.build(42, "completed", "success")]

        self.assertEqual(self.archive(runs), {42})

    def test_push_with_395_seconds_left_still_supplies_main_archives(self):
        def runs(seconds):
            return [self.build(42, "in_progress") if seconds < 395 else self.build(42, "completed", "success")]

        self.assertEqual(self.archive(runs), {42})

    def test_main_build_budget_and_terminal_fallback(self):
        for conclusion in ("failure", "cancelled"):
            with self.subTest(conclusion=conclusion):
                def runs(seconds):
                    return [self.build(42, "completed", conclusion) if seconds else self.build(42, "in_progress")]

                self.assertEqual(self.archive(runs), {None})
                self.assertTrue(0 < self.elapsed < 600)
        self.assertEqual(self.archive(lambda _: [self.build(42, "queued")]), {None})
        self.assertEqual(self.elapsed, 600)

    def test_completed_build_must_still_belong_to_the_repository(self):
        def runs(seconds):
            if not seconds:
                return [self.build(42, "in_progress")]
            return [self.build(42, "completed", "success") | {"head_repository": {"full_name": "fork/repo"}}]

        self.assertEqual(self.archive(runs), {None})

    def test_completed_push_wins_without_waiting_and_main_reruns_build_locally(self):
        def runs(_):
            return [self.build(43, "in_progress"), self.build(42, "completed", "success")]

        self.assertEqual(self.archive(runs), {42})
        self.assertEqual(self.elapsed, 0)
        self.assertEqual(self.archive(runs, attempt="2"), {None})


class CiActionPinsTests(unittest.TestCase):
    def check(self, files):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            for relative, text in files.items():
                path = root / ".github" / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text, encoding="utf-8")
            return failures(root)

    def test_pins_local_actions_and_containers_remain_valid(self):
        self.assertEqual(self.check({
            "workflows/pins.yml": f"""jobs:
  reuse:
    uses: org/repo/.github/workflows/build.yml@{COMMIT} # v4
  build:
    steps:
      - {{'uses': "org/repo/subpath@{COMMIT}"}}
      - uses: ./.github/actions/local
      - uses: docker://alpine:3
      - run: |
          echo 'uses: org/unrelated@main'
""",
            "actions/local/child/action.yaml": f"""runs:
  using: composite
  steps:
    - uses: hello/world@{COMMIT}
      with:
        uses: an-input-not-an-action
""",
        }), [])

    def test_rejects_tags_branches_short_and_noncommit_refs(self):
        for ref in ("v4", "main", COMMIT[:-1], "z" * 40, "v4" + "a" * 40, ""):
            with self.subTest(ref=ref):
                self.assertEqual(self.check({
                    "workflows/bad.yaml": f"jobs:\n  build:\n    steps:\n      - 'uses': 'org/repo@{ref}'\n",
                }), [
                    ".github/workflows/bad.yaml:4: external uses must name a full 40-character commit SHA"
                ])

    def test_rejects_mutable_reusable_and_nested_composite_refs(self):
        errors = self.check({
            "workflows/reuse.yml": "jobs:\n  check:\n    uses: org/repo/.github/workflows/check.yml@main\n",
            "actions/nested/build/action.yml": "runs:\n  using: composite\n  steps:\n    - uses: org/repo@v3\n",
        })
        self.assertEqual(len(errors), 2)
        self.assertIn(".github/actions/nested/build/action.yml:4:", errors[0])
        self.assertIn(".github/workflows/reuse.yml:3:", errors[1])

    def test_aliases_and_all_explicit_duplicate_keys_are_checked(self):
        errors = self.check({
            "workflows/aliases.yml": f"""jobs:
  check:
    steps:
      - &borrowed {{uses: org/repo@main}}
      - *borrowed
      - uses: org/repo@{COMMIT}
        uses: org/repo@another
""",
        })
        self.assertEqual(len(errors), 3)
        self.assertIn(".github/workflows/aliases.yml:7:", errors[-1])

    def test_invalid_document_fails_closed(self):
        errors = self.check({"workflows/broken.yml": "jobs: ["})
        self.assertEqual(len(errors), 1)
        self.assertIn("cannot read action references", errors[0])

    def test_shared_dependency_updates_change_every_use_to_one_commit(self):
        def workflow(action, revision):
            return f"jobs: {{check: {{steps: [{{uses: {action}@{revision}}}]}}}}\n"

        def composite(action, revision):
            return f"runs: {{using: composite, steps: [{{uses: {action}@{revision}}}]}}\n"

        pins, errors = audit_pins(Path(__file__).resolve().parents[1])
        self.assertEqual(errors, [])
        self.assertTrue(pins)
        for action, current in sorted(pins.items()):
            rotated = "b" * 40 if current != "b" * 40 else "c" * 40
            files = {
                "actions/local/action.yml": composite(action, current),
                "workflows/check.yml": workflow(action, rotated),
            }
            with self.subTest(action=action):
                self.assertEqual(self.check(files), [
                    f".github/workflows/check.yml:1: {action} commit SHA differs from .github/actions/local/action.yml",
                ])
                files["actions/local/action.yml"] = composite(action, rotated)
                self.assertEqual(self.check(files), [])

    def test_pins_are_per_action_name_so_subpaths_update_independently(self):
        action = "Future-Org/future-action"  # dependabot bumps actions/cache and actions/cache/restore in separate PRs
        files = {
            "actions/local/action.yml": f"runs: {{using: composite, steps: [{{uses: {action}/restore@{COMMIT}}}]}}\n",
            "workflows/check.yml": f"jobs: {{check: {{steps: [{{uses: {action}@{'b' * 40}}}]}}}}\n",
        }
        self.assertEqual(self.check(files), [])
        files["workflows/check.yml"] = f"jobs: {{check: {{steps: [{{uses: {action.lower()}/restore@{'b' * 40}}}]}}}}\n"
        self.assertEqual(len(self.check(files)), 1)

    def test_action_lookup_rejects_missing_mutable_or_conflicting_refs(self):
        action = "actions/cache"
        pinned = {"uses": f"{action}@{COMMIT}"}
        self.assertEqual(action_pin([pinned, pinned], action), pinned["uses"])
        for steps in ([], [{"uses": f"{action}@v4"}], [pinned, {"uses": f"{action}@{'b' * 40}"}]):
            with self.subTest(steps=steps), self.assertRaises(ValueError):
                action_pin(steps, action)

    def test_jobs_in_a_merged_mapping_are_checked(self):
        errors = self.check({
            "workflows/merged.yml": """shared: &shared
  check:
    uses: org/repo/.github/workflows/check.yml@main
jobs:
  <<: *shared
""",
        })
        self.assertEqual(len(errors), 1)
        self.assertIn(".github/workflows/merged.yml:3:", errors[0])

    def test_action_symlinks_are_not_read(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            path = root / ".github/actions/nested/action.yml"
            path.parent.mkdir(parents=True)
            path.symlink_to(root / "absent")
            self.assertEqual(failures(root), [
                ".github/actions/nested/action.yml: action descriptors cannot be symlinks"
            ])

    def test_repository_starts_read_only_and_limits_write_permissions(self):
        workflow_dir = Path(__file__).resolve().parents[1] / ".github/workflows"
        writing_jobs = {}
        for path in sorted((*workflow_dir.glob("*.yml"), *workflow_dir.glob("*.yaml"))):
            workflow = yaml.safe_load(path.read_text(encoding="utf-8"))
            self.assertEqual(workflow["permissions"], {"contents": "read"}, path.name)
            for name, job in workflow["jobs"].items():
                writes = {key for key, value in job.get("permissions", {}).items() if value == "write"}
                if writes:
                    writing_jobs[path.name, name] = writes
                for step in job.get("steps", []):
                    if step.get("uses", "").startswith("actions/checkout@"):
                        self.assertIs(step.get("with", {}).get("persist-credentials"), False, (path.name, name))
        self.assertEqual(writing_jobs, {
            ("ci-pr-infra-retry.yml", "retry"): {"actions"},
            ("main-ci-triage.yml", "triage"): {"issues"},
            ("main-ci-triage.yml", "nightly"): {"issues"},
            ("release.yml", "publish"): {"contents"},
        })
