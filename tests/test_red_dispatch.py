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
        failure = """FAIL [   0.020s] (1/1) agentdesk suite::broken
    thread 'suite::broken' panicked at src/lib.rs:17:5:
    assertion failed: delivered
Summary [   0.021s] 1 test run: 0 passed, 1 failed, 9 skipped"""
        success = """PASS [   0.020s] (1/1) agentdesk suite::ok
Summary [   0.021s] 1 test run: 1 passed, 9 skipped"""
        for names, rc, log, count, expected, evidence in [
            ("broken", 101, "error[E0425]: cannot find value", 0, 1, "빌드 실패"),
            ("broken", 100, failure, 1, 0, "suite::broken assertion failed: delivered"),
            ("absent", 0, "Summary [0s] 0 tests run: 0 passed", 0, 4, "이름 불일치 absent"),
            ("suite::ok", 0, success, 1, 1, "수정 전인데 통과 suite::ok"),
            ("broken,other", 100, failure, 1, 1, "이름 불일치 other"),
        ]:
            with self.subTest(names=names), tempfile.TemporaryDirectory() as directory:
                report = Path(directory) / "red-result.json"
                with patch.object(history.subprocess, "run") as run:
                    run.return_value.returncode = rc
                    run.return_value.stdout = log.encode()
                    self.assertEqual(history.run_red(names, report), expected)
                result = json.loads(report.read_text())
                self.assertEqual(result["ran"], count)
                self.assertEqual(result["rc"], expected)
                self.assertIn(evidence, result["log"])
