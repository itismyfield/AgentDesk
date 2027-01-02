from contextlib import chdir, redirect_stdout
from fnmatch import fnmatch
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import tomllib
import unittest
from unittest.mock import patch

import yaml

from scripts.ci import nextest_ci, pg_test_classifier, rust_test_sources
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

    def wiring_tool(self, root, workflow, document, shards=None):
        """Run the real command line in a tree of its own and return it with the document it writes."""
        checks = root / "scripts/ci/checks.d"
        if shards is None:
            shutil.copytree("scripts/ci/checks.d", checks)
        else:
            checks.mkdir(parents=True)
            for shard in shards:
                (checks / f"{shard}.sh").write_text(f'if run_check {shard} "{shard}"; then\n:\nfi\n')
        for name in ("sync-required-gate-wiring.py", "nextest_required.py"):
            shutil.copy(Path("scripts/ci") / name, root / "scripts/ci")
        target = root / "docs/agent-maintenance/change-surfaces.md"
        for path, text in [(root / ".github/workflows/ci-pr.yml", workflow), (target, document)]:
            path.parent.mkdir(parents=True)
            path.write_text(text)

        def run(*args):
            return subprocess.run([sys.executable, str(root / "scripts/ci/sync-required-gate-wiring.py"), *args],
                                  capture_output=True, text=True)
        return run, target

    def test_required_gate_wiring_reads_the_current_workflow_and_reports_a_stale_table(self):
        workflow = Path(".github/workflows/ci-pr.yml").read_text()
        document = Path("docs/agent-maintenance/change-surfaces.md").read_text()
        with TemporaryDirectory() as temporary:
            run, target = self.wiring_tool(Path(temporary), workflow, document)
            written = run()
            self.assertEqual(written.returncode, 0, written.stderr)
            self.assertEqual(run("--check").returncode, 0)
            stale = target.read_text().replace("| `required_contexts` | ", "| `required_contexts` | `gone`, ")
            self.assertNotEqual(stale, target.read_text())
            target.write_text(stale)
            checked = run("--check")
            self.assertEqual((checked.returncode, checked.stderr), (1, ""))
            self.assertEqual(target.read_text(), stale)

    def test_required_gate_wiring_merges_only_script_shards_wired_like_scripts(self):
        shards = {
            "scripts": {"needs": "changes", "if": "ready"},
            "scripts_guards": {"needs": ["changes"], "if": "ready"},
            "scripts_windows": {"needs": "changes", "if": "ready && rust"},
            "scripts_build": {"needs": ["changes", "build"], "if": "ready"},
            "scripts_always": {"needs": "changes"},
            "scripts_contracts": {"needs": "changes", "if": "ready"},
        }
        workflow = yaml.safe_dump({"jobs": {
            "changes": {}, "build": {"needs": "changes"}, **shards,
            "required_contexts": {"needs": list(shards), "if": "always()"},
        }})
        document = "  <!-- required-gate-wiring -->\n  <!-- /required-gate-wiring -->\n"
        with TemporaryDirectory() as temporary:
            run, target = self.wiring_tool(Path(temporary), workflow, document,
                                           ["cargo", "guards", "windows", "build", "always", "contracts"])
            written = run()
            self.assertEqual(written.returncode, 0, written.stderr)
            self.assertEqual(target.read_text().splitlines()[3:-1], [
                "  | `build` | `changes` | none |",
                "  | `changes` | none | none |",
                "  | `required_contexts` | `scripts`, `scripts_*`, `scripts_windows`, `scripts_build`,"
                " `scripts_always` | `always()` |",
                "  | `scripts` | `changes` | `ready` |",
                "  | `scripts_*` | `changes` | `ready` |",
                "  | `scripts_always` | `changes` | none |",
                "  | `scripts_build` | `changes`, `build` | `ready` |",
                "  | `scripts_windows` | `changes` | `ready && rust` |",
            ])
            self.assertEqual(run("--check").returncode, 0)

    def test_macos_library_leaves_out_exactly_the_classified_postgres_tests(self):
        needs_pg = "db::tests::restart_blocks_prior_pairs"
        without_pg = ["config::tests::pg_url_is_parsed", f"{needs_pg}_offline", "plain::tests::adds"]
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            inventory = {"pg_by_binary": {"adk-engine": {needs_pg: "src/db.rs"}, "adk-base": {}}}
            (root / "classified.json").write_text(json.dumps(inventory))
            for name, body in {
                "python3": '[[ "$2" == classify ]] || exec "$REAL_PYTHON" "$@"\ncp "$FIXTURE/classified.json" "${@: -1}"',
                "gtimeout": 'shift 2; exec "$@"',
                "time": 'shift; "$@"; echo "  4096  maximum resident set size"',
                "cargo": 'printf "%s\\n" "$@" > "$FIXTURE/args"',
            }.items():
                (root / name).write_text(f"#!/usr/bin/env bash\nset -e\n{body}\n")
                (root / name).chmod(0o755)
            script = Path("scripts/ci/macos-library.sh").read_text().replace("/usr/bin/time", str(root / "time"))
            env = {**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "FIXTURE": str(root),
                   "REAL_PYTHON": sys.executable, "RUNNER_TEMP": str(root), "GITHUB_STEP_SUMMARY": str(root / "summary")}
            for crate, expected in [("adk-engine", without_pg), ("adk-base", [needs_pg, *without_pg])]:
                with self.subTest(crate=crate):
                    subprocess.run(["bash", "-c", script, "macos-library.sh", crate], env=env, check=True,
                                   capture_output=True)
                    args = (root / "args").read_text().splitlines()
                    self.assertEqual(args[:2], ["nextest", "run"])
                    self.assertIn("-E", args)
                    left_out = re.fullmatch(r"not \((.+)\)", args[args.index("-E") + 1])[1]
                    self.assertEqual([name for name in [needs_pg, *without_pg]
                                      if name not in re.findall(r"test\(=([^)]+)\)", left_out)], expected)
            self.assertNotEqual(subprocess.run(["bash", "-c", script, "macos-library.sh", "absent"], env=env,
                                               capture_output=True).returncode, 0)
            (root / "src").mkdir()
            (root / "Cargo.toml").write_text('[package]\nname = "fixture"\nversion = "0.1.0"\n')
            (root / "src/lib.rs").write_text(
                "#[cfg(test)]\nmod tests {\n"
                "    mod helper {\n"
                "        pub fn open_db() { TestPostgresDb::create(); }\n"
                "    }\n"
                "    #[test]\n    fn opens() {\n"
                "        fn check() { connect(); }\n"
                "        fn connect() { TestPostgresDb::create(); }\n"
                "        check();\n    }\n"
                "    #[test]\n    fn wrapped() {\n"
                "        helper::\n            open_db();\n    }\n"
                "    #[test]\n    fn plain() {\n"
                "        fn unused() { TestPostgresDb::create(); }\n"
                "        assert!(true);\n    }\n}\n")
            inventory = rust_test_sources.lib_inventory(root)
            self.assertEqual(set(inventory.tests), {"tests::opens", "tests::wrapped", "tests::plain"})
            classified = pg_test_classifier.discover_pg_inventory(root, inventory=inventory)
            self.assertEqual(set(classified.tests), {"tests::opens", "tests::wrapped"})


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


class ChangedTestRetryTests(unittest.TestCase):
    def test_flaky_test_the_pr_adds_or_edits_cannot_pass_on_retry(self):
        def inline(code, body):
            return f"pub fn code() {{{code}}}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn works() {{{body}}}\n}}\n"

        def git(*args):
            return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false",
                                   "-c", "core.hooksPath=/dev/null", *args],
                                  check=True, capture_output=True, text=True).stdout.strip()

        def commit(files):
            for name, text in files.items():
                Path(name).parent.mkdir(parents=True, exist_ok=True)
                Path(name).write_text(text)
            git("add", "-A")
            git("commit", "-qm", "x")
            return git("rev-parse", "HEAD")

        source = "#[test]\nfn works() {}\n#[test]\nfn stays() {}\n"
        modules = ('#[cfg(test)]\nmod {};\n#[cfg(test)]\n#[path = "odd/place.rs"]\nmod linked;\n'
                   "mod code_only;\nmod inline;\n")
        own = ["added::works", "inline::tests::works", "linked::works"]
        rest = ["code_only::tests::works", "generated::case", "moved::works"]
        policy = Path(".config/nextest.toml").resolve()
        with TemporaryDirectory() as directory, chdir(directory), redirect_stdout(io.StringIO()) as output:
            git("init", "-qb", "main")
            commit({"Cargo.toml": '[package]\nname = "agentdesk"\n', "src/lib.rs": modules.format("before"),
                    "src/before.rs": source, "src/odd/place.rs": source,
                    "src/code_only.rs": inline("", ""), "src/inline.rs": inline("", "")})
            git("checkout", "-qb", "pr")
            git("mv", "src/before.rs", "src/moved.rs")
            head = commit({"src/lib.rs": modules.format("moved") + "#[cfg(test)]\nmod added;\n", "src/added.rs": source.replace("{}", "{ code() }"),
                           "src/odd/place.rs": source.replace("{}", "{ assert!(true); }", 1),
                           "src/code_only.rs": inline(" work() ", ""), "src/inline.rs": inline("", " code() ")})
            git("checkout", "-q", "main")
            git("merge", "-q", "--no-ff", "-m", "m", "pr")
            sha = git("rev-parse", "HEAD")
            Path("out").mkdir()
            Path("out/lib-tests.tar.zst").write_text("archive")
            Path("policy.toml").write_text("version = 1\n")
            Path("universe.json").write_text(json.dumps({"rust-suites": {"agentdesk": {
                "binary-id": "agentdesk", "testcases": {name: {"ignored": False} for name in own + rest}}}}))
            env = {"PR_HEAD_SHA": head, "GITHUB_HEAD_REF": "land/batch-x", "PATH": os.environ["PATH"]}
            with patch.dict(os.environ, env, clear=True):
                self.assertEqual(nextest_ci.main([
                    "plan", "--universe", "universe.json", "--archive", "out/lib-tests.tar.zst", "--workers", "1",
                    "--sha", sha, "--scope", "linux-lib", "--rust-version", "1", "--nextest-version", "1", "--target", "t",
                    "--base-config", str(policy), "--retry-policy", "policy.toml", "--retry-mode", "all-once",
                    "--pr-scope", "matrix", "--output", "out/plan"]), 0)
                self.assertEqual(nextest_ci.main([
                    "verify-archive", "--plan", "out/plan/plan.json", "--worker", "0", "--archive", "out/lib-tests.tar.zst",
                    "--config", "out/plan/worker-0.toml", "--sha", sha, "--record", "results/worker-0"]), 0)
            profile = tomllib.loads(Path("out/plan/worker-0.toml").read_text())["profile"]["ci"]
            once = [o["filter"] for o in profile["overrides"] if o.get("retries") == 0]
            self.assertEqual((profile["retries"], re.findall(r"test\(=([\w:]+)\)", " ".join(once))), (1, own))
            Path("results/worker-0/exit-code").write_text("100\n")
            Path("results/worker-0/junit.xml").write_text("<testsuites><testsuite name='agentdesk'>" + "".join(
                f"<testcase name='{name}' time='1'><{'failure' if name in own else 'flakyFailure time=%s1%s' % (chr(39), chr(39))}/></testcase>"
                for name in own + rest) + "</testsuite></testsuites>")
            self.assertEqual(nextest_ci.main(["audit", "--plan", "out/plan/plan.json", "--results", "results",
                                              "--json-out", "verdict.json", "--summary-out", "summary.md"]), 1)
            problems = json.loads(Path("verdict.json").read_text())["problems"]
            refused = [p["id"] for p in problems if "재시도 통과를 주지 않는다" in p["detail"]]
            self.assertEqual(refused, [f"agentdesk {name}" for name in own])
            self.assertEqual(len(problems), len(own) + 1)
            self.assertIn("1 tests have no known source file", output.getvalue())


class MainHistoryTests(unittest.TestCase):
    def test_failed_test_links_main_runs_that_ran_or_reused_the_sweep(self):
        def report(path, child):
            path.parent.mkdir(parents=True)
            path.write_text(f"<testsuites><testsuite name='agentdesk'><testcase name='a::works' time='1'>{child}"
                            "</testcase></testsuite></testsuites>")

        flaky, failure = "<flakyFailure time='1'/>", "<failure/>"
        artifacts = {1: {"nextest-worker-0-attempt-1/junit.xml": failure},
                     2: {"nextest-reused/nextest-worker-0-attempt-1/junit.xml": flaky},
                     3: {"nextest-reused/nextest-worker-0-attempt-1/junit.xml": ""}}

        def gh(args, **kwargs):
            if args[:2] == ["gh", "api"]:
                return subprocess.CompletedProcess(args, 0, json.dumps({"workflow_runs": [
                    {"id": rid, "created_at": f"day-{rid}", "html_url": f"https://runs/{rid}"} for rid in artifacts]}))
            options = list(zip(args[4::2], args[5::2]))
            wanted = [value for flag, value in options if flag in ("--name", "--pattern")]
            found = {name: child for name, child in artifacts[int(args[3])].items()
                     if any(fnmatch(name.split("/")[0], value) for value in wanted)}
            for name, child in found.items():
                inner = name if "--pattern" in args or len(wanted) > 1 else name.split("/", 1)[1]
                report(Path(dict(options)["--dir"]) / inner, child)
            return subprocess.CompletedProcess(args, 0 if found else 1)

        with TemporaryDirectory() as directory, redirect_stdout(io.StringIO()):
            summary = Path(directory) / "summary.md"
            report(Path(directory) / "record/junit.xml", failure)
            env = {"GITHUB_REPOSITORY": "org/repo", "RUNNER_TEMP": directory, "GITHUB_STEP_SUMMARY": str(summary)}
            with patch.dict(os.environ, env, clear=True), patch("subprocess.run", gh):
                self.assertEqual(nextest_ci.main(["main-history", "--record", str(Path(directory) / "record")]), 0)
            self.assertEqual(summary.read_text().splitlines(), [
                "- main 에서도 실패: `agentdesk a::works` · [day-1](https://runs/1)",
                "- main 에서도 재시도 통과: `agentdesk a::works` · [day-2](https://runs/2)"])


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
            ("main-ci-triage.yml", "record"): {"issues"},
            ("release.yml", "publish"): {"contents"},
        })
