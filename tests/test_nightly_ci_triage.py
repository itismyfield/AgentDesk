"""Execute the privileged triage entrypoint against a persistent, offline GitHub fake."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[1]
REPO = "itismyfield/AgentDesk"
TITLE = "[ci-red] CI Nightly 실패(main)"
NS = "<!-- agentdesk:ci-nightly:main -->"
MOCK = r'''
import json, os, pathlib, re, sys
p = pathlib.Path(os.environ["FAKE_STATE"])
s = json.loads(p.read_text())
a = sys.argv[1:]
s["calls"].append([pathlib.Path(sys.argv[0]).name, *a])
def finish(value=None, code=0):
    p.write_text(json.dumps(s))
    if value is not None: print(value)
    sys.exit(code)
def write(kind):
    s["writes"].append(kind)
    finish(code=1 if s.get("fail_after") == kind else 0)
def number_of(issue):
    # "@@raw:<literal>" seeds a JSON number spelling Python cannot emit, such as 7e0.
    try: return float(str(issue.get("number")).removeprefix("@@raw:"))
    except ValueError: return None
repo = "itismyfield/AgentDesk"
if pathlib.Path(sys.argv[0]).name == "curl":
    assert a == ["--silent", "--show-error", "--output", "/dev/null", "--write-out", "%{http_code}",
        "--request", "POST", "--connect-timeout", "5", "--max-time", "15",
        "https://agentdesk.example/api/github/repos/itismyfield/AgentDesk/sync"], a
    s["writes"].append("sync")
    finish(s.get("sync_status", "200"), s.get("sync_rc", 0))
if "main_runs" in s:
    if a == ["api", f"/repos/{repo}/actions/workflows/1/runs?branch=main&status=completed&per_page=5"]:
        finish(json.dumps({"workflow_runs": s["main_runs"]}))
    if a == ["issue", "list", "--repo", repo, "--label", "ci-red", "--state", "open",
             "--limit", "200", "--json", "number,title,body"]:
        finish(json.dumps([{"number": i["number"], "title": i["title"], "body": i["body"]} for i in s["issues"] if i["state"] == "open"]))
    for run in s["main_runs"]:
        run_id = run["id"]
        job_id = run_id + 400
        if a == ["api", f"/repos/{repo}/actions/runs/{run_id}/jobs?per_page=100"]:
            finish(json.dumps({"jobs": [{"id": job_id, "name": "Tests", "conclusion": "success"}]}))
        if a == ["run", "view", str(run_id), "--repo", repo, "--job", str(job_id), "--log-failed"]:
            finish("test ci::smoke ... ok")
if a[:2] == ["api", f"/repos/{repo}/actions/workflows/1/runs?branch=main&status=completed&per_page=100"]:
    assert len(a) == 2, a  # One page of run history, newest first.
    if s.get("fail_read") == "runs": finish(code=1)
    finish(json.dumps({"total_count": len(s.get("runs", [])), "workflow_runs": s.get("runs", [])}))
if a[0] == "api":
    assert a[-1] == "--paginate", a
    endpoint = a[1]
    if endpoint == f"/repos/{repo}/issues?state=all&per_page=100":
        kind, values = "issues", s["issues"]
    elif re_match := re.fullmatch(f"/repos/{repo}/issues/([0-9][-+.0-9eE]*)/comments\\?per_page=100", endpoint):
        kind = "comments"  # Unlike the CLI, REST resolves a decimal spelling of the number.
        values = next(i for i in s["issues"]
            if isinstance(i, dict) and number_of(i) == float(re_match[1]))["comments"]
    elif re.fullmatch(f"/repos/{repo}/actions/runs/200/attempts/[0-9]+/jobs\\?per_page=100", endpoint):
        if s.get("fail_read") == "jobs": finish(code=1)
        # Paginated object pages, as the jobs API returns them.
        jobs = s.get("jobs", [])
        finish("\n".join(json.dumps({"total_count": len(jobs), "jobs": jobs[i:i+2]})
            for i in range(0, len(jobs), 2)) or '{"total_count":0,"jobs":[]}')
    else: raise AssertionError(a)
    if s.get("fail_read") == kind: finish("[]", 1)
    if s.get("bad_json") == kind: finish("not-json")
    if s.get("bad_shape") == kind: finish('{}')
    # Deliberately emit multiple JSON pages; a marker may only exist on the last.
    finish("\n".join(re.sub('"@@raw:(.*?)"', r"\1", json.dumps(values[i:i+2]))
        for i in range(0, len(values), 2)) or "[]")
if a[:2] == ["label", "create"]:
    expected = {"ci-red": ["B60205", "Main branch CI red triage issue"],
        "agent:fixture-ci-agent": ["1D76DB", "Assigned to fixture-ci-agent"]}
    color, desc = expected[a[2]]
    assert a == ["label", "create", a[2], "--repo", repo, "--color", color, "--description", desc, "--force"], a
    if s.get("fail_before") == "label": finish(code=1)
    write("label")
assert a[0] == "issue", a
kind = a[1]
if s.get("fail_before") == kind: finish(code=1)
if kind == "create":
    assert a[:6] == ["issue", "create", "--repo", repo, "--title", "야간 검사에서 발견한 실패를 해결한다"], a
    label = os.getenv("AGENTDESK_CI_TRIAGE_AGENT_ID")
    assert a[6] == "--body-file" and a[8:] == ["--label", "ci-red"] + (["--label", "agent:" + label] if label else []), a
    s["issues"].append(dict(number=7, state="open", title=a[5], body=pathlib.Path(a[7]).read_text(), comments=[]))
else:
    assert a[3:5] == ["--repo", repo], a
    if not re.fullmatch(r"#?\d+", a[2]):  # gh 2.97.0 ParseIssueFromArg rejects "7.0".
        print(f'invalid issue format: "{a[2]}"', file=sys.stderr); finish(code=1)
    issue = next(i for i in s["issues"]
        if isinstance(i, dict) and number_of(i) == float(a[2].lstrip("#")))
    if kind in ("reopen", "close"):
        assert len(a) == 5, a
        issue["state"] = "open" if kind == "reopen" else "closed"
    elif kind == "comment" and "main_runs" in s:
        assert a[5] == "--body" and len(a) == 7, a
        issue["comments"].append({"body": a[6]})
    elif kind == "comment":
        assert a[5] == "--body-file" and len(a) == 7, a
        issue["comments"].append({"body": pathlib.Path(a[6]).read_text()})
    elif kind == "edit":
        assert a[5] == "--body-file" and len(a) == 7, a
        issue["body"] = pathlib.Path(a[6]).read_text()
    else: raise AssertionError(a)
write(kind)
'''


def event():
    return {"action": "completed", "repository": {"full_name": REPO}, "workflow_run": {
        "name": "CI Nightly", "workflow_id": 1, "id": 200, "run_attempt": 1,
        "head_repository": {"full_name": REPO}, "head_branch": "main", "status": "completed",
        "event": "schedule", "conclusion": "failure", "head_sha": "a" * 40}}


def marker(run=200, attempt=1):
    return f"<!-- agentdesk:ci-nightly:main:{REPO}:{run}:{attempt} -->"


def green(run=200, attempt=1):
    return f"<!-- agentdesk:ci-nightly:main:green:{REPO}:{run}:{attempt} -->"


class NightlyTriage(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name)
        self.state = self.path / "state.json"
        self.save({"issues": [], "calls": [], "writes": []})
        for tool in ("gh", "curl"):
            executable = self.path / tool
            executable.write_text(f"#!{sys.executable}\n" + MOCK)
            executable.chmod(0o755)
        self.payload = event()

    def save(self, state):
        self.state.write_text(json.dumps(state))

    def load(self):
        return json.loads(self.state.read_text())

    def run_entry(self, *, success=True, sync=False, agent_id="fixture-ci-agent"):
        before = len(self.load()["writes"])
        payload_path = self.path / "event.json"
        payload_path.write_text(json.dumps(self.payload))
        env = {"PATH": f"{self.path}:{os.environ['PATH']}", "HOME": str(self.path),
            "GITHUB_REPOSITORY": REPO, "GITHUB_EVENT_PATH": str(payload_path),
            "GITHUB_RUN_ATTEMPT": "99", "GITHUB_TOKEN": "offline-fake", "FAKE_STATE": str(self.state)}
        if sync:
            env["AGENTDESK_API_URL"] = "https://agentdesk.example"
        env["AGENTDESK_CI_TRIAGE_AGENT_ID"] = agent_id
        result = subprocess.run(["bash", str(ROOT / "scripts/main-ci-triage.sh")],
            env=env, text=True, capture_output=True, timeout=20)
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return self.load()["writes"][before:]

    def seed(self, *, state="open", body=None, comments=None):
        data = self.load()
        data["issues"] = [{"number": 7, "title": TITLE, "state": state,
            "body": body if body is not None else NS, "comments": comments or []}]
        self.save(data)

    def test_first_failure_schedule_and_dispatch_without_history_or_logs(self):
        for upstream in ("schedule", "workflow_dispatch"):
            with self.subTest(upstream=upstream):
                self.save({"issues": [], "calls": [], "writes": []})
                self.payload["workflow_run"]["event"] = upstream
                self.assertEqual(self.run_entry(sync=True), ["label", "label", "create", "sync"])
                visible, details = self.load()["issues"][0]["body"].split("<details>")
                self.assertIn("## 완료 기준", visible)
                self.assertNotIn("<!--", visible)
                self.assertIn(marker(), details.splitlines())
                self.assertTrue(details.rstrip().endswith("</details>"))
                data = self.load()
                data["issues"][0]["body"] = data["issues"][0]["body"].replace("\n", "\r\n")
                self.save(data)
                self.assertEqual(self.run_entry(sync=True), [])

    def test_optional_routing_does_not_disable_nightly_recording(self):
        self.assertEqual(self.run_entry(agent_id=""), ["label", "create"])

    def test_record_names_failed_jobs_and_a_jobs_read_failure_still_records(self):
        ok = {"name": "CLI smoke", "conclusion": "success", "steps": []}
        failed = [{"name": "Multinode regression lane", "conclusion": "failure", "steps": [
                {"name": "Set up job", "conclusion": "success"},
                {"name": "Rust multinode invariants", "conclusion": "failure"}]},
            {"name": "High-risk recovery full", "conclusion": "cancelled", "steps": []}]
        self.save({"issues": [], "calls": [], "writes": [], "jobs": [ok, *failed, ok]})
        self.assertEqual(self.run_entry(), ["label", "label", "create"])
        lines = self.load()["issues"][0]["body"].splitlines()
        self.assertEqual(lines[lines.index("- Failed jobs:") + 1:][:2], [
            "  - Multinode regression lane: failure (step: Rust multinode invariants)",
            "  - High-risk recovery full: cancelled"])
        self.assertNotIn("CLI smoke", "\n".join(lines))
        state = self.load(); state["fail_read"] = "jobs"; self.save(state)
        self.payload["workflow_run"]["run_attempt"] = 2
        self.assertEqual(self.run_entry(), ["comment"])
        comment = self.load()["issues"][0]["comments"][-1]["body"]
        self.assertIn(marker(200, 2), comment)
        self.assertIn("- Failed jobs: unavailable (see the run)", comment.splitlines())

    def test_new_run_and_upstream_attempt_are_distinct_from_triage_attempt(self):
        self.run_entry()
        self.payload["workflow_run"]["id"] = 201
        self.assertEqual(self.run_entry(), ["comment"])
        self.payload["workflow_run"]["run_attempt"] = 2
        self.assertEqual(self.run_entry(), ["comment"])
        self.assertIn(marker(201, 2), self.load()["issues"][0]["comments"][-1]["body"])
        self.assertEqual(self.run_entry(sync=True), [])

    def test_exact_marker_on_last_page_and_closed_replay(self):
        self.seed(state="closed", comments=[{"body": "noise"}] * 4 + [{"body": marker()}])
        self.assertEqual(self.run_entry(sync=True), [])
        self.seed(body=NS + "\n" + marker() + "extra")
        self.assertEqual(self.run_entry(), ["comment"])

    def test_closed_new_failure_reopens_before_comment(self):
        self.seed(state="closed")
        self.assertEqual(self.run_entry(), ["reopen", "comment"])
        self.assertEqual(self.load()["issues"][0]["state"], "open")

    def test_applied_write_then_error_is_not_repeated(self):
        for kind in ("create", "comment", "reopen"):
            with self.subTest(kind=kind):
                self.save({"issues": [], "calls": [], "writes": [], "fail_after": kind})
                if kind != "create":
                    self.seed(state="closed" if kind == "reopen" else "open")
                writes = self.run_entry(success=False)
                self.assertEqual(writes[-1], kind)
                state = self.load(); state.pop("fail_after"); self.save(state)
                self.assertEqual(self.run_entry(), ["comment"] if kind == "reopen" else [])

    def test_read_errors_and_ambiguity_never_write(self):
        for key in ("fail_read", "bad_json", "bad_shape"):
            for endpoint in ("issues", "comments"):
                with self.subTest(key=key, endpoint=endpoint):
                    self.save({"issues": [], "calls": [], "writes": [], key: endpoint})
                    self.seed()
                    self.assertEqual(self.run_entry(success=False), [])
        self.save({"issues": [], "calls": [], "writes": []}); self.seed()
        state = self.load(); state["issues"] *= 2; self.save(state)
        self.assertEqual(self.run_entry(success=False), [])

    def test_partial_canonical_identity_never_adopts_or_creates(self):
        for state in ("open", "closed"):
            for partial in ("title_only", "namespace_only"):
                with self.subTest(state=state, partial=partial):
                    self.seed(state=state, body="unrelated" if partial == "title_only" else NS)
                    data = self.load()
                    if partial == "namespace_only":
                        data["issues"][0]["title"] = "Unrelated issue"
                    self.save(data)
                    self.assertEqual(self.run_entry(success=False, sync=True), [])

    def test_canonical_plus_partial_conflict_and_true_ambiguity_never_write(self):
        for collision in ("title_only", "namespace_only", "canonical"):
            with self.subTest(collision=collision):
                self.seed()
                data = self.load()
                data["issues"].insert(0, {"number": 8, "state": "closed",
                    "title": "Unrelated issue" if collision == "namespace_only" else TITLE,
                    "body": "unrelated" if collision == "title_only" else NS, "comments": []})
                data["issues"].insert(1, {"number": 9, "state": "open",
                    "title": "Ordinary issue", "body": None, "comments": []})
                self.save(data)  # Canonical record is on the next fake API page.
                self.assertEqual(self.run_entry(success=False, sync=True), [])

    def test_malformed_issue_records_on_any_page_fail_before_filtering(self):
        ordinary = {"number": 8, "state": "open", "title": "Ordinary issue", "body": None}
        malformed = [None, {}]
        for field in ("title", "body", "number", "state"):
            malformed.append({key: value for key, value in ordinary.items() if key != field})
        for field, value in [("title", None), ("body", 9), ("number", 0), ("number", -1),
                ("number", 1.5), ("number", "8"), ("number", True), ("state", "unknown"),
                ("pull_request", True)]:
            malformed.append({**ordinary, field: value})
        for bad in malformed:
            for position in ("only", "early", "late"):
                with self.subTest(record=bad, position=position):
                    self.seed()
                    data = self.load()
                    if position == "only":
                        data["issues"] = [bad]
                    elif position == "early":
                        data["issues"] = [bad, ordinary, *data["issues"]]
                    else:
                        data["issues"] = [*data["issues"], ordinary, bad]
                    self.save(data)
                    self.assertEqual(self.run_entry(success=False, sync=True), [])

    def test_valid_nullable_unrelated_and_later_canonical_pages(self):
        ordinary = {"number": 8, "state": "open", "title": "Ordinary issue", "body": None}
        data = self.load(); data["issues"] = [ordinary]; self.save(data)
        self.assertEqual(self.run_entry(), ["label", "label", "create"])
        self.seed()
        data = self.load()
        data["issues"] = [ordinary, {**ordinary, "number": 9}, *data["issues"]]
        data["issues"].insert(0, {**ordinary, "number": 10, "title": TITLE,
            "body": NS, "pull_request": {"url": "https://github.example/pull/10"}})
        self.save(data)
        self.assertEqual(self.run_entry(), ["comment"])

    def numeric_arguments(self):
        """Issue numbers exactly as spelled in the recorded argv, independent of fake state."""
        selected = []
        for call in self.load()["calls"]:
            if call[:2] == ["gh", "api"] and "/comments?" in call[2]:
                selected.append(call[2].split("/issues/")[1].split("/")[0])
            elif call[:2] == ["gh", "issue"] and call[2] not in ("create", "list"):
                selected.append(call[3])
        return selected

    def test_validated_integral_decimal_number_reaches_the_cli_as_an_integer(self):
        unrelated = {"number": 8, "state": "open", "title": "Ordinary issue", "body": None,
            "comments": []}
        for spelling in (7.0, "@@raw:7e0"):
            for state, writes in (("open", ["comment"]), ("closed", ["reopen", "comment"])):
                with self.subTest(number=spelling, state=state):
                    self.save({"issues": [], "calls": [], "writes": []})
                    self.seed(state=state)
                    data = self.load()
                    data["issues"][0]["number"] = spelling
                    data["issues"].insert(0, dict(unrelated))
                    self.save(data)
                    self.assertEqual(self.run_entry(sync=True), writes + ["sync"])
                    self.assertEqual(self.numeric_arguments(), ["7"] * (len(writes) + 1))
                    self.assertEqual(self.load()["issues"][1]["state"], "open")
        # An old exact marker still replays entirely write-free at the same spelling.
        self.save({"issues": [], "calls": [], "writes": []})
        self.seed(state="closed", comments=[{"body": marker()}])
        data = self.load(); data["issues"][0]["number"] = 7.0; self.save(data)
        self.assertEqual(self.run_entry(sync=True), [])
        self.assertEqual(self.numeric_arguments(), ["7"])

    def passing(self, run=200, attempt=1):
        self.payload = event()
        self.payload["workflow_run"].update(id=run, run_attempt=attempt, conclusion="success")

    def test_a_pass_closes_the_open_issue_and_the_next_failure_reopens_it(self):
        self.seed(comments=[{"body": marker(199)}])
        self.passing()
        self.assertEqual(self.run_entry(sync=True), ["comment", "close", "sync"])
        issue = self.load()["issues"][0]
        self.assertEqual(issue["state"], "closed")
        self.assertIn(green(), issue["comments"][-1]["body"].splitlines())
        self.assertEqual(self.run_entry(sync=True), [])
        self.payload = event(); self.payload["workflow_run"]["id"] = 201
        self.assertEqual(self.run_entry(), ["reopen", "comment"])

    def test_a_pass_without_a_canonical_issue_creates_nothing(self):
        self.passing()
        self.assertEqual(self.run_entry(sync=True), [])
        self.assertEqual(self.load()["issues"], [])

    def test_a_new_pass_on_a_closed_issue_keeps_one_body_marker_without_a_comment(self):
        self.seed(state="closed", body=NS + "\n" + marker(198) + "\n" + green(198),
            comments=[{"body": marker(199)}, {"body": green(199)}])
        self.passing()
        self.assertEqual(self.run_entry(sync=True), ["edit"])
        self.passing(201)
        self.assertEqual(self.run_entry(sync=True), ["edit"])
        issue = self.load()["issues"][0]
        self.assertEqual(issue["body"].splitlines(), ["<details>", "<summary>자세한 내용</summary>", "", NS, green(201), marker(198), "", "</details>"])
        self.assertEqual((issue["state"], len(issue["comments"])), ("closed", 2))
        for older in ((201, 1), (200, 1), (199, 2)):  # A replay or an older pass never rewinds it.
            self.passing(*older)
            self.assertEqual(self.run_entry(sync=True), [])
        self.seed(state="closed", comments=[{"body": marker(202)}])
        self.passing(201)
        self.assertEqual(self.run_entry(), [])  # Nor does a pass older than a recorded failure.

    def test_handled_passes_on_a_closed_issue_stop_an_older_failure_reopening_it(self):
        sequences = [[(200, 1, "success"), (201, 1, "success"), (200, 2, "failure")],
            [(201, 1, "success"), (200, 1, "failure")],
            [(200, 2, "success"), (200, 1, "failure")]]
        for events in sequences:
            with self.subTest(events=events):
                self.save({"issues": [], "calls": [], "writes": []})
                self.seed(state="closed", comments=[{"body": green(199)}])
                writes = []
                for run, attempt, conclusion in events:
                    self.payload = event()
                    self.payload["workflow_run"].update(id=run, run_attempt=attempt,
                        conclusion=conclusion)
                    writes += self.run_entry()
                self.assertNotIn("reopen", writes)
                self.assertEqual(writes[-1], "comment")
                issue = self.load()["issues"][0]
                self.assertEqual(issue["state"], "closed")
                self.assertIn(marker(*events[-1][:2]), issue["comments"][-1]["body"].splitlines())

    def test_closed_pass_edit_errors_reprocess_without_duplicates_or_late_reopen(self):
        original_body = "\n".join([NS, marker(198), green(199)])
        original_comments = [{"body": "Earlier failure\n" + marker(199)}]
        for fault in ("fail_before", "fail_after"):
            for passed, late in (((201, 1), (200, 2)), ((200, 2), (200, 1))):
                with self.subTest(fault=fault, passed=passed, late=late):
                    self.save({"issues": [], "calls": [], "writes": [], fault: "edit"})
                    self.seed(state="closed", body=original_body, comments=original_comments)
                    self.passing(*passed)
                    expected_body = "\n".join(["<details>", "<summary>자세한 내용</summary>", "", NS, green(*passed), marker(198), "", "</details>"])
                    self.assertEqual(self.run_entry(success=False, sync=True),
                        [] if fault == "fail_before" else ["edit"])
                    data = self.load()
                    self.assertEqual(data["calls"][-1][1:4], ["issue", "edit", "7"])
                    issue = data["issues"][0]
                    self.assertEqual(issue["body"].splitlines(),
                        (original_body if fault == "fail_before" else expected_body).splitlines())
                    self.assertEqual((issue["state"], issue["comments"]),
                        ("closed", original_comments))

                    data = self.load(); data.pop(fault); self.save(data)
                    self.assertEqual(self.run_entry(sync=True),
                        ["edit"] if fault == "fail_before" else [])
                    self.assertEqual(self.run_entry(sync=True), [])
                    data = self.load()
                    issue = data["issues"][0]
                    self.assertEqual(issue["body"].splitlines(), expected_body.splitlines())
                    self.assertEqual((issue["state"], issue["comments"]),
                        ("closed", original_comments))
                    self.assertEqual(data["writes"], ["edit"])

                    self.payload = event()
                    self.payload["workflow_run"].update(id=late[0], run_attempt=late[1])
                    self.assertEqual(self.run_entry(), ["comment"])
                    self.assertEqual(self.run_entry(sync=True), [])
                    data = self.load()
                    issue = data["issues"][0]
                    self.assertEqual(issue["state"], "closed")
                    self.assertEqual(issue["comments"][:-1], original_comments)
                    self.assertEqual(len(issue["comments"]), len(original_comments) + 1)
                    lines = issue["body"].splitlines() + [line
                        for comment in issue["comments"] for line in comment["body"].splitlines()]
                    self.assertEqual(lines.count(green(*passed)), 1)
                    self.assertEqual(lines.count(green(199)), 0)
                    for failure in ((198, 1), (199, 1), late):
                        self.assertEqual(lines.count(marker(*failure)), 1)
                    self.assertEqual(data["writes"], ["edit", "comment"])
                    self.assertFalse(any(call[1:3] == ["issue", "reopen"]
                        for call in data["calls"]))

    def test_out_of_order_outcomes_keep_the_newest_one(self):
        # A pass handled after a newer recorded failure leaves the issue open.
        self.seed(comments=[{"body": marker(201)}])
        self.passing()
        self.assertEqual(self.run_entry(), [])
        # A rerun attempt that passes is newer than the attempt that failed.
        self.seed(comments=[{"body": marker(200, 1)}])
        self.passing(attempt=2)
        self.assertEqual(self.run_entry(), ["comment", "close"])
        # A failure older than a recorded pass is kept on the record without reopening.
        self.seed(state="closed", comments=[{"body": marker(199)}, {"body": green(201)}])
        self.payload = event()
        self.assertEqual(self.run_entry(), ["comment"])
        issue = self.load()["issues"][0]
        self.assertEqual(issue["state"], "closed")
        self.assertIn(marker(), issue["comments"][-1]["body"].splitlines())

    def test_a_close_that_failed_after_its_comment_replays_only_the_close(self):
        self.save({"issues": [], "calls": [], "writes": [], "fail_after": "comment"})
        self.seed()
        self.passing()
        self.assertEqual(self.run_entry(success=False), ["comment"])
        state = self.load(); state.pop("fail_after"); state["fail_before"] = "close"; self.save(state)
        self.assertEqual(self.run_entry(success=False), [])
        state = self.load(); state.pop("fail_before"); self.save(state)
        self.assertEqual(self.run_entry(), ["close"])
        self.assertEqual(len(self.load()["issues"][0]["comments"]), 1)

    def test_a_failure_counts_the_failed_runs_back_to_the_last_pass(self):
        def streak_line():
            self.save({"issues": [], "calls": [], "writes": [], **extras})
            self.run_entry()
            body = self.load()["issues"][0]["body"].splitlines()
            return [line for line in body if line.startswith("- Consecutive failed")]
        history = [{"id": 201, "event": "schedule", "conclusion": "success"},
            {"id": 199, "event": "schedule", "conclusion": "failure"},
            {"id": 198, "event": "schedule", "conclusion": "cancelled"},
            {"id": 197, "event": "workflow_dispatch", "conclusion": "failure"},
            {"id": 196, "event": "pull_request", "conclusion": "success"},
            {"id": 195, "event": "schedule", "conclusion": "success"},
            {"id": 194, "event": "schedule", "conclusion": "failure"}]
        for extras, expected in [
                ({"runs": history}, "3"),
                ({"runs": history[:5]}, "at least 3 (no earlier success in the last 100 runs)"),
                ({"runs": history, "fail_read": "runs"}, "unavailable"),
                ({"runs": [{"id": 199, "event": "schedule"}]}, "unavailable"),
                ({"runs": [{"id": 199, "event": "schedule", "conclusion": "bogus"}, *history[:1]]},
                    "unavailable"),
                ({"runs": [{"id": 199, "event": "schedule", "conclusion": ""}, *history[:1]]},
                    "unavailable"),
                ({"runs": [{"id": 199, "event": "schedule", "conclusion": "timed_out"},
                    {"id": 198, "event": "schedule", "conclusion": "startup_failure"},
                    {"id": 197, "event": "schedule", "conclusion": "success"},
                    {"id": 196, "event": "schedule", "conclusion": "bogus"}]}, "3")]:
            with self.subTest(expected=expected):
                self.assertEqual(streak_line(),
                    [f"- Consecutive failed nightly runs on main: {expected}"])

    def test_mandatory_write_errors_propagate(self):
        for kind in ("label", "create", "comment", "reopen"):
            with self.subTest(kind=kind):
                self.save({"issues": [], "calls": [], "writes": [], "fail_before": kind})
                if kind in ("comment", "reopen"):
                    self.seed(state="closed" if kind == "reopen" else "open")
                self.run_entry(success=False)

    def test_sync_failure_is_best_effort_and_replay_does_not_retry_sync(self):
        for extras in ({"sync_status": "503"}, {"sync_rc": 1}):
            self.save({"issues": [], "calls": [], "writes": [], **extras})
            self.assertEqual(self.run_entry(sync=True)[-1], "sync")
            self.assertEqual(self.run_entry(sync=True), [])

    def test_helper_rejects_wrong_provenance_and_event_combinations(self):
        changes = [("head_branch", "other"), ("name", "CI Other"), ("event", "push"),
            ("event", "pull_request"), ("status", "in_progress"),
            ("head_repository", {"full_name": "fork/AgentDesk"}), ("conclusion", "cancelled")]
        for key, value in changes:
            with self.subTest(key=key, value=value):
                self.payload = event(); self.payload["workflow_run"][key] = value
                self.assertEqual(self.run_entry(), [])
        self.payload = event(); self.payload["repository"]["full_name"] = "other/repo"
        self.assertEqual(self.run_entry(), [])
        self.payload = event(); self.payload["action"] = "requested"
        self.assertEqual(self.run_entry(), [])
        self.payload = event(); self.payload["workflow_run"]["name"] = "CI Main"
        self.assertEqual(self.run_entry(), [])  # CI Main + schedule

    def test_missing_or_malformed_identity_is_error_without_writes(self):
        for field in ("run_attempt", "id", "head_repository", "head_sha"):
            self.payload = event(); del self.payload["workflow_run"][field]
            self.assertEqual(self.run_entry(success=False), [])
        for value in (0, -1, 1.5, "1"):
            self.payload = event(); self.payload["workflow_run"]["run_attempt"] = value
            self.assertEqual(self.run_entry(success=False), [])

    def test_main_recovery_ignores_canonical_nightly_issue(self):
        self.passing()
        self.payload["workflow_run"].update(name="CI Main", event="workflow_dispatch",
            html_url=f"https://github.com/{REPO}/actions/runs/200")
        self.seed()
        data = self.load()
        data["main_runs"] = [{"id": run, "conclusion": "success"} for run in (200, 199)]
        data["issues"].append({"number": 8, "title": "[ci-red] ci::smoke 실패 (main)",
            "state": "open", "body": "", "comments": []})
        self.save(data)

        self.assertEqual(self.run_entry(), ["comment", "close"])
        self.assertEqual(self.numeric_arguments(), ["8", "8"])
        nightly, main = self.load()["issues"]
        self.assertEqual(nightly, data["issues"][0])
        self.assertEqual(main["state"], "closed")


class NightlyWorkflow(unittest.TestCase):
    def test_workflow_structure_and_guard_truth_table(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/main-ci-triage.yml").read_text())
        self.assertEqual(workflow[True]["workflow_run"], {"workflows": ["CI Main", "CI Nightly"], "types": ["completed"]})
        self.assertEqual(workflow["permissions"], {"contents": "read"})
        self.assertNotIn("concurrency", workflow)
        nightly = workflow["jobs"]["nightly"]
        self.assertEqual(nightly["concurrency"], {"group": "agentdesk-nightly-failure-triage", "cancel-in-progress": False, "queue": "max"})
        self.assertEqual(workflow["jobs"]["triage"]["concurrency"],
            {"group": "main-ci-triage-${{ github.event.workflow_run.id }}", "cancel-in-progress": False})
        for job in workflow["jobs"].values():
            self.assertEqual(job["permissions"], {"actions": "read", "contents": "read", "issues": "write"})
            self.assertEqual(job["steps"][0]["with"], {"repository": REPO, "ref": "${{ github.sha }}", "persist-credentials": False})
            self.assertEqual(job["steps"][-1]["run"], "./scripts/main-ci-triage.sh")
        passed = event(); passed["workflow_run"]["conclusion"] = "success"
        cases = [(event(), False, True), (passed, False, True)]
        for name, upstream, main, night in [("CI Nightly", "workflow_dispatch", False, True),
                ("CI Main", "push", True, False), ("CI Main", "workflow_dispatch", True, False),
                ("CI Main Build", "push", False, False), ("CI Main", "schedule", False, False),
                ("CI Nightly", "push", False, False), ("CI Nightly", "pull_request", False, False)]:
            payload = event(); payload["workflow_run"].update(name=name, event=upstream)
            cases.append((payload, main, night))
        for key, value in [("name", "other"), ("head_branch", "other"), ("status", "in_progress"),
                ("conclusion", "cancelled"), ("id", 0), ("run_attempt", 0),
                ("head_repository", {"full_name": "fork/AgentDesk"})]:
            payload = event(); payload["workflow_run"][key] = value; cases.append((payload, False, False))
        for key, value in [("action", "requested"), ("repository", {"full_name": "other/repo"})]:
            payload = event(); payload[key] = value; cases.append((payload, False, False))
        for payload, main, night in cases:
            for job, expected in [("triage", main), ("nightly", night)]:
                def value(match):
                    path = match[0].split('.')[1:]
                    obj = {"repository": REPO, "event": payload}
                    for part in path: obj = obj.get(part) if isinstance(obj, dict) else None
                    return repr(obj)
                expression = re.sub(r'github(?:\.[a-z_]+)+', value, workflow["jobs"][job]["if"])
                expression = expression.replace('&&', ' and ').replace('||', ' or ')
                self.assertEqual(eval(expression, {"__builtins__": {}}, {}), expected, (job, payload))


if __name__ == "__main__":
    unittest.main()
