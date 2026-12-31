from contextlib import chdir, redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts/ci"))
import rust_test_failure_history as history


class RedDispatch(unittest.TestCase):
    def test_changed_workflow(self):
        def git(*args):
            return subprocess.check_output(["git", "-c", "user.name=test", "-c", "user.email=test@local",
                                            *args], text=True).strip()

        def commit():
            git("add", ".")
            git("commit", "-qm", "change")
            return git("rev-parse", "HEAD")

        popen = subprocess.Popen

        def run(expected, status=0, reason="모두 통과", leaky=False):
            def runner(cmd, **kwargs):
                if cmd[0] != "cargo":
                    return popen(cmd, **kwargs)
                commands.append(cmd)
                failed = int(status == 100)
                lines = [f"{'FAIL' if failed and i == 0 else 'PASS'} [0.1s] sample {name}"
                         for i, name in enumerate(expected)]
                if failed:
                    lines += [f"thread '{expected[0]}' panicked at src/lib.rs:7:5:", "assertion failed: saved"]
                lines.append(f"Summary [0.2s] {len(expected)} tests run: {len(expected)-failed} passed, {failed} failed")
                if leaky:
                    lines = [f"LEAK [0.1s] sample {expected[0]}", "Summary [0.2s] 1 test run: 1 passed (1 leaky)"]
                if status == 101:
                    lines = ["error[E0425]: missing value"]
                proc = MagicMock()
                proc.__enter__.return_value = proc
                proc.stdout = io.BytesIO("\n".join(lines).encode())
                proc.returncode = status
                return proc

            commands = []
            head = git("rev-parse", "HEAD")
            report = Path(directory, "red-result.json")
            with patch.dict(os.environ, GITHUB_SHA=head, GITHUB_RUN_ID="13"), redirect_stdout(io.StringIO()), \
                    patch.object(history.subprocess, "Popen", runner), \
                    patch.object(history, "changed_checks", return_value=[], create=True):
                rc = history.run_red("--changed", report)
            self.assertEqual(rc, int(bool(status)))
            result = json.loads(report.read_text())
            self.assertIn(reason, result["log"])
            self.assertEqual(result, dict(rc=rc, ran=0 if status == 101 else len(expected), log=result["log"],
                                          selection="--changed", test_rc=101 if status == 101 else 0, sha=head, run="13"))
            self.assertEqual([cmd[cmd.index("-E") + 1] for cmd in commands],
                             [history.nextest_ci.default_filter([("sample", n) for n in expected])] if expected else [])
            if leaky:
                self.assertIn("--lib", commands[0])
                self.assertEqual(commands[0][commands[0].index("--profile") + 1], "ci")

        with tempfile.TemporaryDirectory() as directory, chdir(directory):
            repo = Path("repo")
            git("init", "-q", "-b", "main", str(repo))
            with chdir(repo):
                Path("Cargo.toml").write_text('[package]\nname = "sample"\nversion = "0.1.0"\n')
                Path("src").mkdir()
                source = Path("src/lib.rs")
                original = '''fn production() {}
#[cfg(test)]
mod suite {
    fn helper() -> bool { true }
    #[tokio::test]
    async fn edited() {
        let _ = r#"}"#;
        assert!(helper());
    }
    #[test] fn other() {}
}
'''
                source.write_text(original)
                base = commit()
                git("update-ref", "refs/remotes/origin/main", base)
                git("checkout", "-qb", "lane")
                source.write_text(original.replace("production", "renamed"))
                commit()
                run([], reason="고를 시험 없음")
                source.write_text(original.replace("true", "false"))
                commit()
                run(["suite::edited", "suite::other"])
                source.write_text(original.replace("        assert!(helper());\n", ""))
                commit()
                run(["suite::edited"])
                source.write_text(original.replace("assert!(helper());", "assert!(!helper());"))
                commit()
                run(["suite::edited"], 100, "suite::edited assertion failed: saved")
                run(["suite::edited"], 101, "빌드 실패")
                git("checkout", "-q", "main")
                original += "#[test] fn from_main() {}\n"
                source.write_text(original)
                git("update-ref", "refs/remotes/origin/main", commit())
                git("checkout", "-q", "lane")
                git("merge", "-q", "--no-edit", "main")
                run(["suite::edited"])
                with self.subTest(case="nextest reports a leaky pass"):
                    run(["suite::edited"], leaky=True)
                git("checkout", "-qb", "integration")
                source.write_text(original)
                Path("tests/e2e").mkdir(parents=True)
                Path("tests/e2e/main.rs").write_text("mod smoke_test;\n")
                Path("tests/e2e/smoke_test.rs").write_text("#[test] fn isolated_pg() {}\n")
                commit()
                with self.subTest(case="isolated integration tests belong to Fake E2E"):
                    run([], reason="고를 시험 없음")
                Path("src/main.rs").write_text("fn main() {}\n#[test] fn cli() {}\n")
                commit()
                with self.subTest(case="binary tests stay outside the library plan"):
                    run([], reason="고를 시험 없음")
                git("checkout", "-q", "lane")
                source.write_text(original + "mod added;\n")
                Path("src/added.rs").write_text("#[test]\nfn fresh() {}\n")
                commit()
                run(["added::fresh"])
                for branch in ("main", "lane"):
                    side = branch + "-side"
                    git("checkout", "-qb", side, base)
                    Path(side).write_text(side)
                    commit()
                    git("checkout", "-q", branch)
                    for _ in range(7):
                        git("commit", "-q", "--allow-empty", "-m", "advance")
                    git("merge", "-q", "--no-edit", side)
            git("clone", "-q", "--depth=1", "--branch=lane", repo.resolve().as_uri(), "shallow")
            with self.subTest(case="depth one"), chdir("shallow"):
                run(["added::fresh"])
            git("clone", "-q", "--depth=8", "--branch=lane", repo.resolve().as_uri(), "shortcut")
            with self.subTest(case="older merge base visible first"), chdir("shortcut"):
                git("fetch", "-q", "--depth=8", "origin", "+refs/heads/main:refs/remotes/origin/main")
                self.assertEqual(git("merge-base", "origin/main", "HEAD"), base)
                run(["added::fresh"])

    def test_changed_run_fails_on_the_lint_and_fast_checks_ci_applies(self):
        def git(*args):
            return subprocess.check_output(["git", "-c", "user.name=test", "-c", "user.email=test@local",
                                            *args], text=True).strip()

        def commit():
            git("add", ".")
            git("commit", "-qm", "change")
            return git("rev-parse", "HEAD")

        popen = subprocess.Popen

        def run(*, warned=(), formatted=True):
            def runner(cmd, **kwargs):
                if cmd[0] != "cargo":
                    return popen(cmd, **kwargs)
                events = [dict(reason="compiler-message", manifest_path=str(Path("Cargo.toml").resolve()),
                               target=dict(kind=["lib"], src_path=str(Path("src/lib.rs").resolve())),
                               message=dict(level="warning", code=dict(code="clippy::type_complexity"), spans=[
                                   dict(is_primary=True, file_name="src/lib.rs", line_start=line, line_end=line,
                                        column_start=1, column_end=5)])) for line in warned]
                events.append(dict(reason="build-finished", success=True))
                proc = MagicMock()
                proc.__enter__.return_value = proc
                proc.stdout = io.BytesIO("\n".join(map(json.dumps, events)).encode() if cmd[1] == "clippy" else b"")
                proc.returncode = proc.wait.return_value = int(cmd[1] == "fmt" and not formatted)
                return proc

            report = Path(directory, "red-result.json")
            with patch.dict(os.environ, GITHUB_SHA=git("rev-parse", "HEAD")), redirect_stdout(io.StringIO()), \
                    patch.object(history.subprocess, "Popen", runner):
                rc = history.run_red("--changed", report)
            result = json.loads(report.read_text())
            self.assertEqual(result["rc"], rc)
            return rc, result["log"]

        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory, "repo")
            (repo / "src").mkdir(parents=True)
            (repo / "scripts").mkdir()
            with chdir(repo):
                git("init", "-q", "-b", "main")
                Path("Cargo.toml").write_text('[package]\nname = "sample"\nversion = "0.1.0"\n')
                source = Path("src/lib.rs")
                source.write_text("fn old() {}\n")
                checks = Path("scripts/ci-script-checks.sh")
                checks.write_text('[ "$1" = --fast ]\n')
                base = commit()
                git("update-ref", "refs/remotes/origin/main", base)
                git("checkout", "-qb", "lane")
                Path("scripts/probe.py").write_text("# probe\n")
                commit()
                self.assertEqual(run(formatted=False)[0], 1)
                source.write_text("fn old() {}\nfn fresh() {}\n")
                commit()
                self.assertEqual(run()[0], 0)
                self.assertEqual(run(warned=[1])[0], 0)
                rc, log = run(warned=[2])
                self.assertEqual(rc, 1)
                self.assertIn("CLIPPY_DIFF_WARN src/lib.rs:2 [clippy::type_complexity]", log)
                self.assertEqual(run(formatted=False)[0], 1)
                checks.write_text(f'[ "$1 $TEST_LANE_BASELINE_REF" = "--fast {base}" ] || exit 2\n'
                                  'echo "FAILED_CHECKS: Portable deployable path lint"\nexit 1\n')
                commit()
                rc, log = run()
                self.assertEqual(rc, 1)
                self.assertIn("FAILED_CHECKS: Portable deployable path lint", log)

    def test_nextest_verdict_artifact(self):
        failure = """Nextest run ID x with nextest profile: default
FAIL [   0.020s] (1/1) agentdesk suite::broken
    running 1 test
    test suite::broken ... FAILED
    test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.02s
    thread 'suite::broken' panicked at src/lib.rs:17:5:
    assertion failed: delivered
Summary [   0.021s] 1 test run: 0 passed, 1 failed, 9 skipped"""
        success = """PASS [   0.020s] (1/1) agentdesk suite::ok
Summary [   0.021s] 1 test run: 1 passed, 9 skipped"""
        for names, rc, log, count, expected, evidence in [
            ("broken", 101, "error[E0425]: cannot find value\n  --> src/lib.rs:17:5", 0, 1, "빌드 실패"),
            ("broken", 100, failure, 1, 0, "suite::broken assertion failed: delivered"),
            ("broken", 100, failure.replace("agentdesk", "adk-chat"), 1, 0, "STEP_RC_RED=100"),
            ("absent", 0, "Summary [0s] 0 tests run: 0 passed", 0, 4, "이름 불일치 absent"),
            ("suite::ok", 0, success, 1, 1, "수정 전인데 통과 suite::ok"),
            ("broken,other", 100, failure, 1, 1, "이름 불일치 other"),
        ]:
            with self.subTest(names=names, log=log), tempfile.TemporaryDirectory() as directory:
                report = Path(directory) / "red-result.json"
                with patch.object(history.subprocess, "Popen") as spawn, redirect_stdout(io.StringIO()) as job:
                    run = spawn.return_value.__enter__.return_value
                    run.returncode = rc
                    run.stdout = io.BytesIO(log.encode())
                    self.assertEqual(history.run_red(names, report), expected)
                self.assertIn(log, job.getvalue())
                result = json.loads(report.read_text())
                self.assertNotIn("--> src/lib.rs", result["log"])
                self.assertEqual(result["ran"], count)
                self.assertEqual(result["rc"], expected)
                self.assertIn(evidence, result["log"])

    def test_libtest_after_nextest_retry(self):
        cases, _, complete = history.rust_log(b"""Nextest run ID x with nextest profile: default
TRY 1 FAIL [0.010s] (1/1) adk-chat suite::retry
    test suite::retry ... FAILED
    test result: FAILED. 0 passed; 1 failed;
FLAKY 2/2 [0.020s] (1/1) adk-chat suite::retry
Summary [0.030s] 1 test run: 1 passed (1 flaky)
test suite::standalone ... FAILED
test result: FAILED. 0 passed; 1 failed;""")
        self.assertTrue(complete)
        self.assertEqual({key: result[0] for key, result in cases.items()},
                         {("adk-chat", "suite::retry"): "retry-pass", ("agentdesk", "suite::standalone"): "failed"})
