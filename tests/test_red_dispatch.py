from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts/ci"))
import rust_test_failure_history as history


class RedDispatch(unittest.TestCase):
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
