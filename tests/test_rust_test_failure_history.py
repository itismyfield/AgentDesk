"""Exercise scripts/ci/rust_test_failure_history.py through a fake gh executable."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tracemalloc
import unittest
from unittest import mock
import zipfile


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/ci/rust_test_failure_history.py"
sys.path.insert(0, str(SCRIPT.parent))
import rust_test_failure_history as history  # noqa: E402
REPO = "repos/itismyfield/AgentDesk/actions/"
END = "2026-11-22T02:11:00Z"
WINDOW = f"2026-10-23T02:11:00Z..{END}"
PAGE = "per_page=100&page=1"
SHA = "a" * 40
FAKE_GH = f"""#!{sys.executable}
import json, pathlib, sys
root = pathlib.Path(__file__).parent
with (root / 'calls').open('a') as stream:
    print(sys.argv[-1], file=stream)
route = json.loads((root / 'routes').read_text()).get(sys.argv[-1])
if route is None:
    sys.exit('HTTP 404')
sys.stdout.buffer.write((root / route).read_bytes())
"""


def run(id_, branch, attempts=1, conclusion="failure", created="2026-11-21T00:00:00Z"):
    return dict(id=id_, head_sha="b" * 40, head_branch=branch, created_at=created, conclusion=conclusion,
                run_attempt=attempts, status="completed", event="push" if branch == "main" else "pull_request")


def worker(id_, conclusion, index=0):
    return dict(id=id_, name=f"Rust tests (worker {index})", head_sha="b" * 40, conclusion=conclusion,
                started_at=END, completed_at=END, steps=[{"name": "Run planned tests"}])


def page(key, *rows):
    return {"total_count": len(rows), key: rows}


def install(tmp_path, payloads):
    fake = tmp_path / "gh"
    fake.write_text(FAKE_GH)
    fake.chmod(0o700)
    routes = {}
    for index, (endpoint, payload) in enumerate(payloads.items()):
        response = tmp_path / str(index)
        if isinstance(payload, bytes):
            response.write_bytes(payload)
        else:
            response.write_text(json.dumps(payload))
        routes[REPO + endpoint] = response.name
    (tmp_path / "routes").write_text(json.dumps(routes))


def invoke(tmp_path, *args):
    out = tmp_path / "out.json"
    proc = subprocess.run([sys.executable, str(SCRIPT), "--until", END, "--cache", str(tmp_path / "cache"),
                           "--output", str(out), "--timing-runs", "0", *args], text=True, capture_output=True)
    return proc, json.loads(out.read_text()) if out.exists() else None


class RustTestFailureHistoryTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        # The fake gh must shadow the real one for the script's subprocess.
        env = mock.patch.dict(os.environ, {"PATH": tmp.name})
        env.start()
        self.addCleanup(env.stop)

    def rerun_artifact(self, compression=zipfile.ZIP_STORED, padding=0):
        rerun = self.tmp / "rerun.zip"
        with zipfile.ZipFile(rerun, "w", compression=compression) as artifact:
            artifact.writestr("worker.json", json.dumps(dict(run_id="1", run_attempt="2", worker=1, sha=SHA)))
            artifact.writestr("junit.xml", '<testsuites><testsuite name="agentdesk">'
                              '<testcase name="m::recovers" time="2"/><testcase name="m::retried" time="3">'
                              '<flakyFailure time="4"/></testcase></testsuite></testsuites>' + " " * padding)
        return rerun.read_bytes()

    def test_junit_streams_xml_and_checks_crc(self):
        job = {"run_id": 1, "attempt": 2}
        raw = self.rerun_artifact(zipfile.ZIP_DEFLATED)
        read = zipfile.ZipFile.read

        def read_metadata(bundle, name, *args, **kwargs):
            self.assertNotEqual(getattr(name, "filename", name), "junit.xml")
            return read(bundle, name, *args, **kwargs)

        with mock.patch.object(zipfile.ZipFile, "read", read_metadata):
            cases, sha = history.read_junit(raw, job, 1)
        self.assertEqual(sha, SHA)
        self.assertEqual(cases, {
            ("agentdesk", "m::recovers"): ("passed", 2.0),
            ("agentdesk", "m::retried"): ("retry-pass", 7.0),
        })
        corrupt = self.rerun_artifact(padding=1 << 17).replace(b"<testsuites>", b"!testsuites>", 1)
        with self.assertRaisesRegex(history.FetchError, "BadZipFile"):
            history.read_junit(corrupt, job, 1)

    def test_history_uses_matching_attempt_and_explicit_pass(self):
        tmp_path = self.tmp
        checkout = f"{END} [command]/usr/bin/git log -1 --format=%H\n{END} {SHA}\n"
        terminal = "TRY 2 FAIL [ 1.25s] (2/2) agentdesk m::recovers\n"
        jobs = checkout + f"{END} TRY 1 FAIL [ 1.50s] (─────────) agentdesk m::recovers\n" + terminal * 2
        jobs += "FAIL [ 5.0s] (1/2) agentdesk m::not_run_again\nSummary [8s] 2 tests run: 0 passed, 2 failed\n"
        legacy = f"{END} \x1b[0mtest m::recovers ... FAILED\n{END} test result: FAILED. 0 passed; 1 failed;\n"
        audit = (f"{END} SHA `{SHA}` · plan `abc` · executed 3/3 · failed 0 · retry-pass 2 · retry mode all-once\n"
                 "| `agentdesk m::retried` | 2 | 3 | 7 | - | - |\n"
                 "| `agentdesk m::audit_retry` | 2 | 1 | 4 | - | - |\n")
        install(tmp_path, {
            f"workflows/ci-pr.yml/runs?created={WINDOW}&{PAGE}": page("workflow_runs",
                run(1, "batch/land-test", 2, "success"), run(3, "exclude-end", created=END)),
            f"workflows/ci-main.yml/runs?created={WINDOW}&{PAGE}": page("workflow_runs", run(2, "main")),
            f"runs/1/attempts/1/jobs?{PAGE}": page("jobs", worker(11, "failure")),
            f"runs/1/attempts/2/jobs?{PAGE}": page("jobs", worker(12, "success", 1),
                dict(worker(13, "success"), name="Rust tests evidence")),
            f"runs/2/attempts/1/jobs?{PAGE}": page("jobs", dict(worker(21, "failure"), name="Library test sweep (main shard 0)")),
            f"runs/1/artifacts?{PAGE}": page("artifacts", {"name": "nextest-worker-1-attempt-2", "expired": False, "id": 100}),
            "artifacts/100/zip": self.rerun_artifact(), "jobs/11/logs": jobs.encode(), "jobs/21/logs": legacy.encode(),
            "jobs/13/logs": audit.encode(),
        })
        proc, result = invoke(tmp_path)
        assert proc.returncode == 0, proc.stderr
        assert len(result["runs"]) == 2 and next(r for r in result["runs"] if r["id"] == 1)["landing"]
        by_name = {row["test"]: row for row in result["tests"]}
        assert by_name["m::recovers"]["failures"] == 2
        assert by_name["m::recovers"]["main_failures"] == 1
        assert by_name["m::recovers"]["rerun_passes_same_tested_sha"] == 1
        assert by_name["m::recovers"]["max_seconds"] == 2.75
        assert by_name["m::not_run_again"]["rerun_passes"] == 0
        assert by_name["m::retried"]["in_job_retry_passes"] == 1 and by_name["m::retried"]["max_seconds"] == 7
        assert by_name["m::audit_retry"]["in_job_retry_passes"] == 1
        assert not result["collection"]["partial"]
        before = (tmp_path / "calls").read_text()
        proc, cached = invoke(tmp_path, "--max-requests", "0")
        assert proc.returncode == 0 and cached["tests"] == result["tests"]
        assert (tmp_path / "calls").read_text() == before

    def test_large_response_replays_from_gzip_cache(self):
        endpoint = "jobs/11/logs"
        raw = (b"compile output " * 40 + b"\n") * 4_000
        raw += b"FAIL [ 2.0s] agentdesk m::broken\nSummary [2s] 1 test run: 0 passed, 1 failed\n"
        install(self.tmp, {endpoint: raw})
        cache = self.tmp / "cache"
        online = history.GitHub("itismyfield/AgentDesk", cache, 1)
        offline = history.GitHub("itismyfield/AgentDesk", cache, 0)
        with mock.patch.object(history.gzip, "compress", side_effect=AssertionError("full-response gzip compression")):
            fetched = online.get(endpoint)

        read_bytes = Path.read_bytes

        def read_non_gzip(path):
            self.assertNotEqual(path.suffix, ".gz", "full gzip cache read")
            return read_bytes(path)

        with (
            mock.patch.object(Path, "read_bytes", read_non_gzip),
            mock.patch.object(history.gzip, "decompress", side_effect=AssertionError("one-shot gzip decompression")),
        ):
            replayed = offline.get(endpoint)
        self.assertEqual(fetched, raw)
        self.assertEqual(replayed, raw)
        self.assertEqual(history.rust_log(replayed), ({("agentdesk", "m::broken"): ("failed", 2.0)}, None, True))
        self.assertEqual((online.calls, offline.calls, offline.hits), (1, 0, 1))
        self.assertEqual((self.tmp / "calls").read_text().splitlines(), [REPO + endpoint])

    def test_missing_log_and_exhausted_budget_cannot_report_complete(self):
        tmp_path = self.tmp
        install(tmp_path, {
            f"workflows/ci-pr.yml/runs?created={WINDOW}&{PAGE}": page("workflow_runs", run(1, "pr")),
            f"workflows/ci-main.yml/runs?created={WINDOW}&{PAGE}": page("workflow_runs"),
            f"runs/1/attempts/1/jobs?{PAGE}": page("jobs", worker(11, "failure")),
            f"runs/1/artifacts?{PAGE}": page("artifacts"),
        })
        proc, result = invoke(tmp_path, "--max-requests", "4")
        assert proc.returncode == 2
        assert result["collection"]["partial"] is True
        assert result["coverage"][0]["source"] == "missing"
        assert "budget exhausted" in result["issues"][0]

    def test_timing_sample_includes_legacy_and_expanded_runs(self):
        runs = [(1, "old-pr", 6), (2, "land/batch-new", 12), (3, "new-pr", 12),
                (4, "land/batch-partial", 11), (5, "main", 6), (6, "main", 12)]
        payloads = {
            f"workflows/{workflow}/runs?created={WINDOW}&{PAGE}": page(
                "workflow_runs", *(run(rid, branch, conclusion="success")
                                   for rid, branch, _ in runs if (branch == "main") == (workflow == "ci-main.yml")))
            for workflow in ("ci-pr.yml", "ci-main.yml")
        }
        for rid, _, count in runs:
            jobs = [worker(rid * 100 + i, "success", i) for i in range(count)]
            payloads[f"runs/{rid}/attempts/1/jobs?{PAGE}"] = page("jobs", *jobs)
            if rid == 4:
                continue
            payloads[f"runs/{rid}/artifacts?{PAGE}"] = page("artifacts")
            for job in jobs:
                payloads[f"jobs/{job['id']}/logs"] = b"test m::sample ... ok\ntest result: ok. 1 passed; 0 failed;\n"
        install(self.tmp, payloads)
        proc, result = invoke(self.tmp, "--timing-runs", "3")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(result["timing_run_ids"], [1, 2, 3, 5, 6])
        self.assertEqual(len(result["coverage"]), 48)
        self.assertFalse(result["collection"]["partial"])

    def test_long_log_streams_lines_without_full_line_list(self):
        def sample(repeat, endings):
            head = (f"{END} [command]/usr/bin/git log -1 --format=%H\r\n{END} \x1b[32m{SHA}\x1b[0m\r"
                    f"TRY 1 FAIL [ 1.50s] agentdesk m::recovers\x0bTRY 2 PASS [ 0.50s] agentdesk m::recovers\n"
                    "FAIL [ 2.0s] agentdesk m::broken\u2028bad ").encode() + b"\xff\xc3(\xe2\x82\n"
            filler = "".join((f"{END} \x1b[0mtest m::filler_{i} ... ok" if i % 2 else f"noise \u00e9 {i}")
                             + endings[i % len(endings)] for i in range(repeat))
            return head + filler.encode() + b"tail \xf0\x9f without newline"

        raw = sample(20_000, ("\v", "\r\n", "\u2028", "\n", "\f", "\r", "\x85", "\r\n"))
        expected = [history.LOG_TIME.sub("", history.ANSI.sub("", line)).strip()
                    for line in raw.decode(errors="replace").splitlines()]
        self.assertEqual(list(history.log_lines(raw)), expected)
        cases, sha, _ = history.rust_log(raw)
        self.assertEqual(sha, SHA)
        self.assertEqual(cases["agentdesk", "m::recovers"], ("retry-pass", 2.0))
        self.assertEqual(cases["agentdesk", "m::broken"], ("failed", 2.0))
        self.assertEqual(cases["agentdesk", "m::filler_19999"], ("passed", None))

        def streaming_peak(size):
            log = sample(size, ("\v", "\u2028", "\f", "\x1e"))
            tracemalloc.start()
            try:
                for _ in history.log_lines(log):
                    pass
                return tracemalloc.get_traced_memory()[1]
            finally:
                tracemalloc.stop()

        small, large = streaming_peak(2_000), streaming_peak(80_000)
        self.assertLess(large, small * 2 + 65_536, (small, large))


if __name__ == "__main__":
    unittest.main()
