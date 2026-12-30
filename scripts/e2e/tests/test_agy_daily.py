"""The daily E-66 of the release-host tick: due, evidence, driver verdicts and the scenario itself."""
import argparse
import contextlib
import fcntl
import io
import itertools
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import threading
import unittest
import urllib.error
from unittest import mock

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO))
from scripts.e2e.continuous import (__main__ as continuous_cli, agy_driver, budget, channel_lock, release_host, runner, smoke_driver, summary)
from scripts.e2e.continuous.store import read_json  # noqa: E402
from scripts.e2e.tests import test_continuous_release_host as fixture  # noqa: E402

CHANNEL, HEAD, CELL = "1000000000000099001", fixture.HEAD, "antigravity-acp"
SMOKE = smoke_driver._smoke()[0]  # noqa: SLF001
HARNESS = SMOKE.cell_driver
FAKE_DRIVER = """import json, os, signal, sys
from pathlib import Path
root = Path(sys.argv[1])
with open(root / "calls.jsonl", "a") as out:
    out.write(json.dumps({"argv": sys.argv[2:], "lease": os.environ.get("AGENTDESK_E2E_CHANNEL_LEASE")}) + "\\n")
reply = json.loads((root / "reply.json").read_text())
if reply.get("kill_parent"):
    os.close(json.loads(os.environ["AGENTDESK_E2E_CHANNEL_LEASE"])["fd"])
    os.kill(os.getppid(), signal.SIGKILL)
    sys.exit(0)
print(json.dumps(reply))
"""


class DailyRun(fixture.Fixture):
    def setUp(self):
        super().setUp()
        self.channel.return_value = CHANNEL
        self.state, self.agy = self.root / "state", self.root / "state/agy"
        (self.root / "agy.py").write_text(FAKE_DRIVER)
        derived = agy_driver.settings

        def settings(*args):
            return {**derived(*args), "driver": [sys.executable, str(self.root / "agy.py"), str(self.root)]}

        self.enterContext(mock.patch.object(agy_driver, "settings", settings))
        self.good = {"schema_version": 2, "status": "PASS", "transmissions": 5, "answers": 2, "evidence_paths": ["/e"],
                     **release_host.identity(self.config["release_host"], fixture.DETAIL),
                     "assertions": [{"key": key, "complete": True, "status": "PASS"} for key in agy_driver.ASSERTIONS]}
        self.reply(self.good)
        self.save(core_interval_s=None, rotation_interval_s=None)

    def reply(self, value):
        (self.root / "reply.json").write_text(json.dumps(value))

    def tick(self, now):
        with mock.patch("time.time", return_value=now):
            return release_host.tick(self.path, now)["agy"]

    def calls(self):
        path = self.root / "calls.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def row(self):
        return read_json(self.agy / "summary.json", {})["occurrences"][0]

    def shown(self, now, head=HEAD):
        out = io.StringIO()
        with mock.patch("time.time", return_value=now), contextlib.redirect_stdout(out):
            continuous_cli.main(["--config", str(self.path), "inspect", "--head", head])
        return next(line for line in out.getvalue().splitlines() if line.startswith("E2E_AGY"))

    def supervised(self):
        seen = release_host.identity(self.config["release_host"], fixture.DETAIL)
        used = {"native_turns": 1, "input_tokens": 1, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0}
        (self.root / "driver.py").write_text(f"import json\nprint(json.dumps({ {**seen, 'schema_version': 2, 'status': 'PASS', 'native_turns': 1, 'tokens': 1, 'budget_checked': 1, 'usage': used}!r}))\n")
        amount, names = {"turns": 3, "tokens": 300, "time_s": 100}, ("claude", "codex")
        self.save(core_interval_s=200_000, reservation={"P": dict.fromkeys(names, amount)},
                  capabilities=["E-51/hc", *(f"{kind}:{name}" for kind in ("usage", "turn_budget") for name in names)],
                  budget={name: {f"daily_{key}": value for key, value in amount.items()} for name in names})

    def test_the_release_tick_runs_e66_once_a_day_on_the_channel_the_server_names(self):
        self.assertEqual(self.tick(1000)["status"], "UNEVALUABLE")
        call = self.calls()[0]
        self.assertEqual(call["argv"][:4], ["--scenario", "E-66", "--cell", CELL])
        self.assertEqual(call["argv"][-2:], ["--deploy-sha", HEAD])
        self.assertEqual(json.loads(call["lease"])["key"], channel_lock.resource_key(
            {**fixture.RESOURCE, "parents": [CHANNEL], "scope": "single-parent"}))
        row = self.row()
        self.assertEqual((row["functional_status"], row["answers"], row["reason"]), ("PASS", 2, "USAGE_UNKNOWN"))
        self.assertEqual(self.tick(1000 + agy_driver.INTERVAL_S - 1)["status"], "NOT_DUE")
        self.assertEqual(len(self.calls()), 1)
        self.tick(1000 + agy_driver.INTERVAL_S)
        self.assertEqual(len(self.calls()), 2)
        self.assertLess(agy_driver.INTERVAL_S, budget.WINDOW_S)

    def test_a_server_without_the_agent_runs_nothing_and_an_unreadable_binding_is_shown(self):
        self.channel.return_value = None
        self.assertNotIn("agy", release_host.tick(self.path, 1000))
        self.channel.side_effect = urllib.error.URLError("refused")
        self.assertEqual(self.tick(1000)["status"], "HOST_UNAVAILABLE")
        self.assertEqual((self.calls(), self.agy.exists()), ([], False))

    def test_the_daily_count_is_delivered_answers_and_a_day_without_one_names_its_reason(self):
        self.supervised()
        self.reply({**self.good, "status": "FAIL", "answers": 0, "reason": "timeout waiting for AFTER_STOP"})
        self.tick(1000)
        line = self.shown(1100)
        self.assertIn("live_24h=0 answers_24h=0 reason=NO_ANSWER_E66_24H:timeout_waiting_for_AFTER_STOP functional=FAIL:1", line)
        self.reply(self.good)
        later = 1000 + agy_driver.INTERVAL_S
        self.tick(later)
        self.assertIn(f"head={HEAD} live_24h=1 answers_24h=2 reason=none", self.shown(later))
        self.assertIn("answers_24h=2 reason=none", self.shown(later, head="e" * 40))
        self.assertIn("answers_24h=0 reason=NO_ANSWER_E66_24H:NO_RUN", self.shown(later + 86401))
        self.assertIn("answers_24h=0", summary.format_lines(summary.consume(
            None, {"schema_version": 1, "agy": {"runs": [{"at": later, "transmissions": 5}]}}, head=HEAD, now=later))[-1])

    def test_nothing_sent_other_head_or_missing_evidence_never_passes(self):
        for index, bad in enumerate(({**self.good, "transmissions": 0}, {**self.good, "head": "e" * 40},
                                     {**self.good, "assertions": self.good["assertions"][1:]})):
            with self.subTest(index=index):
                self.reply(bad)
                self.tick(1000 + agy_driver.INTERVAL_S * index)
                self.assertEqual(self.row()["functional_status"], "UNEVALUABLE")
        for index, key in enumerate(agy_driver.ASSERTIONS, 3):
            self.reply({**self.good, "status": "FAIL", "assertions": [
                {**item, "status": "FAIL" if item["key"] == key else "PASS"} for item in self.good["assertions"]]})
            self.tick(1000 + agy_driver.INTERVAL_S * index)
            self.assertEqual(self.row()["functional_status"], "FAIL")

    def test_completion_at_the_time_limit_is_never_a_functional_pass(self):
        real, limit = runner.time.monotonic, agy_driver.RESERVED_S
        for index, (elapsed, functional) in enumerate(((limit - 0.001, "PASS"), (limit, "UNEVALUABLE"))):
            marks = [0.0, elapsed]
            with self.subTest(elapsed=elapsed), mock.patch.object(
                    runner.time, "monotonic", side_effect=lambda: marks.pop(0) if marks else real()):
                self.tick(1000 + 86400 * index)
                self.assertEqual((self.row()["functional_status"], self.row()["timeout"]), (functional, elapsed == limit))

    def test_a_busy_cell_or_a_deploy_keeps_the_same_due(self):
        self.reply({"schema_version": 2, "status": "DEFERRED_BUSY", "transmissions": 0})
        self.assertEqual(self.tick(1000)["status"], "DEFERRED_BUSY")
        with open(self.root / "deploy.lock", "w") as lock:
            real, held = release_host.deploying, iter([False, True])
            fcntl.flock(lock, fcntl.LOCK_EX)
            with mock.patch.object(release_host, "deploying", side_effect=lambda path: next(held) and real(path)):
                self.assertEqual(self.tick(1300)["status"], "DEFERRED_DEPLOY")
        self.assertEqual(len(self.calls()), 1)
        self.reply(self.good)
        self.tick(1600)
        self.assertEqual((len(self.calls()), self.row()["functional_status"]), (2, "PASS"))

    def test_a_long_run_keeps_the_main_status_alive_and_an_unmeasured_main_stays_stale(self):
        beats = []
        self.enterContext(mock.patch.object(release_host.publication, "keepalive", side_effect=lambda *args: (
            beats.append(args[0]), contextlib.nullcontext())[1]))
        self.tick(1000)
        self.assertEqual(beats, [self.agy])
        self.assertFalse((self.state / "status.json").exists())
        self.supervised()
        self.tick(1000 + agy_driver.INTERVAL_S)
        self.assertIn(self.state, beats)

    def test_a_long_main_run_stays_fresh_when_e66_is_not_due(self):
        self.tick(1000)
        self.supervised()
        clock = iter([2000.0])
        with mock.patch("time.time", side_effect=lambda: next(clock, 2150.0)):
            result = release_host.tick(self.path)
        self.assertEqual(result["agy"]["status"], "NOT_DUE", result)
        view = summary.consume(read_json(self.state / "summary.json", {}), read_json(self.state / "status.json", {}),
                               head=HEAD, now=2151.0)
        self.assertEqual(read_json(self.state / "summary.json", {})["completed_at"], 2150.0)
        self.assertNotEqual(view["check"]["reason"], "HEARTBEAT_STALE")
        self.assertEqual(view["monitor"]["heartbeat_age_s"], 1)

    def test_a_supervisor_killed_after_its_driver_sent_spends_that_due(self):
        self.reply({**self.good, "kill_parent": True})
        merged = {**self.config, **agy_driver.settings(self.path, self.config, CHANNEL), "head": HEAD}
        direct = self.root / "direct.json"
        direct.write_text(json.dumps(merged))
        crashed = subprocess.run([sys.executable, "-m", "scripts.e2e.continuous", "--config", str(direct), "tick"],
                                 cwd=REPO, capture_output=True, timeout=60)
        self.assertEqual(crashed.returncode, -signal.SIGKILL, crashed.stderr)
        running = [read_json(path, {}) for path in (self.agy / "runs").glob("*.json")]
        self.assertEqual([row["result"] for row in running], ["RUNNING"])
        self.reply(self.good)
        self.assertEqual(self.tick(running[0]["started_at"] + 60)["status"], "NOT_DUE")
        self.assertEqual(len(self.calls()), 1)
        self.assertEqual(read_json(self.agy / "runs" / f"{running[0]['run_id']}.json", {})["result"], "ABANDONED")

    def test_concurrent_rolling_ledger_writers_keep_every_row(self):
        write, main = budget.write_json, threading.current_thread()
        other = threading.Thread(target=budget.tally, args=(self.agy, "manual:x", "manual", {"agy": {"requests": 1}}, 100))

        def interleaved(path, value):
            if threading.current_thread() is main and not other.is_alive() and other.ident is None:
                other.start()
                other.join(timeout=0.5)
            write(path, value)

        limits = agy_driver.settings(self.path, self.config, CHANNEL)["budget"]
        with mock.patch.object(budget, "write_json", interleaved):
            self.assertIsNone(budget.reserve(self.agy, limits, {"agy": {"requests": 1, "time_s": 1}}, "run-a", 100))
            other.join()
        self.assertEqual(sorted(run for run, _ in budget.window(self.agy, 100)), ["manual:x", "run-a"])


class Binding(unittest.TestCase):
    def test_the_channel_comes_from_the_running_server_binding(self):
        def answer(value):
            return mock.patch.object(agy_driver.urllib.request, "urlopen", side_effect=value)

        with answer(lambda request, timeout: self.assertEqual(
                request.full_url, "http://127.0.0.1:9/api/agents/adk-agy-e2e/session-evidence")
                or io.BytesIO(json.dumps({"channel_id": CHANNEL, "provider": "antigravity"}).encode())):
            self.assertEqual(agy_driver.channel("http://127.0.0.1:9/"), CHANNEL)
        for code in (404, 500):
            error = urllib.error.HTTPError("u", code, "", {}, io.BytesIO(b"{}"))
            with self.subTest(code=code), answer(error):
                if code == 404:
                    self.assertIsNone(agy_driver.channel("http://127.0.0.1:9"))
                else:
                    self.assertRaises(OSError, agy_driver.channel, "http://127.0.0.1:9")
        for body in ({"channel_id": CHANNEL, "provider": "claude"}, {"channel_id": None, "provider": "antigravity"}, []):
            with self.subTest(body=body), answer(lambda *_a, body=body, **_k: io.BytesIO(json.dumps(body).encode())):
                self.assertRaises(ValueError, agy_driver.channel, "http://127.0.0.1:9")


class AgyChannel:
    base_url = "http://127.0.0.1:9"

    def __init__(self, fault=None):
        self.fault, self.ids, self.messages, self.active, self.sent = fault, itertools.count(1000), [], None, []

    def post(self, content, author="1480000000000000077"):
        row = {"id": str(next(self.ids)), "channel_id": CHANNEL, "content": content, "type": 0,
               "author": {"id": author, "bot": True}}
        self.messages.append(row)
        return row

    def send_control(self, _channel, content):
        return self.post(content, HARNESS.assertions.OUR_BOT_ID)

    def send(self, _channel, content):
        HARNESS.discord._gate(content)  # noqa: SLF001
        self.sent.append(content)
        row = self.post(content, HARNESS.assertions.OUR_BOT_ID)
        if content == "!stop":
            if self.fault != "stop_silent":
                for _ in range(2 if self.fault == "stop_ack_twice" else 1):
                    self.post("작업을 멈춰 달라고 요청했어요. 멈추면 알려 드릴게요.")
            if self.fault == "stop_ignored":
                self.post("1 1\n" + self.active[1])
            self.post("")["embeds"] = [{"title": "답변 중단", "color": 0x3498DB,
                                        "description": "답변을 멈췄어요. 실행 중이던 명령은 남아 있을 수 있어요.\n-# 작업 정보 · 3초 (12:33)"}]
            self.active = None
            return row
        marker = content[content.index("[E2E:"):content.index("]") + 1]
        if "2000까지" in content:
            self.active = None if self.fault == "short_answer" else (row["id"], marker)
            self.post("1 1\n2 4" if self.active else f"1 1\n{marker}")
        elif marker.endswith(":RESUMED]"):
            if self.fault == "steer_queued":
                self.post(self.active[1])
            self.post(f"101 10201\n{marker}")
            self.active = None
        elif self.fault != "after_stop_lost":
            for _ in range(2 if self.fault == "after_stop_twice" else 1):
                self.post(marker)
        return row

    def fetch_messages(self, _channel, *, after_id=None, limit=100):
        rows = [dict(row) for row in self.messages if int(row["id"]) > int(after_id or 0)][:limit]
        return HARNESS.discord.visible_messages(rows)

    wait_for_message = HARNESS.discord.DiscordClient.wait_for_message

    def health(self, *_args, **_kwargs):
        busy = self.active is not None
        return 200, {**fixture.DETAIL, "mailboxes": [{
            "provider": "antigravity", "channel_id": int(CHANNEL), "has_cancel_token": busy, "queue_depth": 0,
            "queue_holds_input": False, "agent_turn_status": "active" if busy else "idle",
            "active_user_message_id": int(self.active[0]) if busy else None}]}


class Driver(fixture.Fixture):
    def drive(self, fault=None, *, idle=0, head=HEAD, quota=None, lease=True, after=None):
        server, clock, spawned = AgyChannel(fault), [0.0], []
        self.detail.side_effect = itertools.chain([{**fixture.DETAIL}], itertools.repeat(after or fixture.DETAIL))

        def advance(seconds):
            clock[0] += float(seconds)

        def main():
            args = HARNESS.parse_args()
            scenario = next(row for row in HARNESS.load_scenarios(Path(args.scenarios), cell=args.cell)
                            if row["id"] == args.filter)
            args.reset_before_each, args.final_refetches, args.final_refetch_interval_s = False, 1, 0.0
            with (mock.patch.object(HARNESS.time, "sleep", advance),
                  mock.patch.object(HARNESS.time, "monotonic", lambda: clock[0]),
                  mock.patch.object(HARNESS, "_collect_wait_timeout_diagnostics", return_value={}),
                  mock.patch.object(HARNESS, "assert_cell_idle", return_value={"status": "idle"}),
                  mock.patch.object(HARNESS, "_read_api_json", side_effect=server.health)):
                row = HARNESS.run_scenario(scenario, args=args, run_id=args.run_id, client=server)
            report = {"run_id": args.run_id, "cell": args.cell, "channel_id": args.channel_id,
                      "coverage_class_violations": [], "scenarios": [{**row, "run_id": args.run_id}]}
            (Path(args.output) / f"report.{args.cell}.json").write_text(json.dumps(report))
            return 0 if row["status"] == "pass" else 1

        def spawn(argv, **_kwargs):
            spawned.append(argv)
            return subprocess.CompletedProcess(argv, idle, stdout='{"stage": "mailbox"}')

        args = argparse.Namespace(scenario="E-66", cell=CELL, run_id="run", channel_id=CHANNEL, deploy_sha=head)
        resource = {**fixture.RESOURCE, "parents": [CHANNEL], "scope": "single-parent"}
        with channel_lock.acquire(self.root / "state/agy", resource) as held:
            witness = {"fd": held.fd, "device": held.identity.st_dev, "inode": held.identity.st_ino}
            env = {channel_lock.LEASE_ENV: json.dumps(witness)} if lease else {channel_lock.LEASE_ENV: ""}
            with (mock.patch.dict(os.environ, env), mock.patch.object(HARNESS, "main", main),
                  mock.patch.object(agy_driver.provider_quota, "exhausted", return_value=quota,
                                    wraps=agy_driver.provider_quota.exhausted)):
                return agy_driver.run(args, self.config, spawn=spawn), server.sent, spawned

    def verdicts(self, report):
        return {item["key"].split("/")[1]: item["status"] for item in report["assertions"]}

    def test_stop_and_steer_pass_with_their_two_answers_counted(self):
        report, sent, spawned = self.drive()
        self.assertEqual((report["status"], report["transmissions"], report["answers"]), ("PASS", 5, 2), report)
        self.assertEqual(self.verdicts(report), dict.fromkeys(("stop_command", "input_while_busy", "scenario"), "PASS"))
        self.assertEqual(sent[1], "!stop")
        self.assertIn(CHANNEL, spawned[0])
        self.assertTrue(all(Path(path).is_file() for path in report["evidence_paths"]))

    def test_each_broken_behaviour_fails(self):
        for fault, answers in (("stop_ignored", 2), ("stop_silent", 2), ("stop_ack_twice", 2),
                               ("after_stop_twice", 2), ("after_stop_lost", 0),
                               ("steer_queued", 2), ("short_answer", 0)):
            with self.subTest(fault=fault):
                report, _sent, _spawned = self.drive(fault)
                self.assertEqual((report["status"], report["answers"]), ("FAIL", answers), report)
                self.assertEqual(self.verdicts(report)["scenario"], "FAIL")

    def test_a_cell_that_cannot_run_now_sends_nothing_and_is_retried(self):
        for options, status, reason in (
            ({"idle": 1}, "DEFERRED_BUSY", "CELL_NOT_IDLE"), ({"head": "e" * 40}, "DEFERRED_DEPLOY", "SERVER_CHANGED"),
            ({"quota": "antigravity 5h"}, "DEFERRED_BUSY", "PROVIDER_QUOTA_EXHAUSTED"),
        ):
            with self.subTest(options=options):
                report, sent, _spawned = self.drive(**options)
                self.assertEqual((report["status"], report["transmissions"], sent), (status, 0, []))
                self.assertIn(status, runner.AGY_DEFERRALS)
                self.assertIn(reason, report["reason"])
        with self.assertRaises((ValueError, channel_lock.LeaseError)):
            self.drive(lease=False)

    def test_e66_pauses_only_before_an_aware_deadline_without_contacting_the_provider(self):
        path = self.root / ".adk/e2e-continuous/provider-pause.json"
        path.parent.mkdir(parents=True)
        pause = json.dumps({"antigravity": {"until": "1970-01-01T09:01:00+09:00", "reason": "weekly quota reserved"}})
        for content, now, paused in ((pause, 59, True), (pause, 60, False), ("{", 59, False)):
            path.write_text(content)
            with (self.subTest(content=content, now=now), mock.patch("time.time", return_value=now),
                  mock.patch("urllib.request.urlopen", return_value=io.BytesIO(b"{}")) as query):
                report, sent, spawned = self.drive(quota=mock.DEFAULT)
                if paused:
                    self.assertEqual((report["status"], report["transmissions"], sent, spawned),
                                     ("DEFERRED_BUSY", 0, [], []))
                    self.assertEqual(report["reason"], "PROVIDER_QUOTA_EXHAUSTED: antigravity paused: "
                                     "weekly quota reserved reset=1970-01-01T09:01:00+09:00")
                    query.assert_not_called()
                else:
                    self.assertEqual((report["status"], len(sent), report["answers"]), ("PASS", 5, 2))
                    query.assert_called_once()
                    self.assertEqual(query.call_args.args[0].full_url,
                                     f"{self.config['release_host']['base_url']}/api/rate-limits?channel_id={CHANNEL}")

    def test_a_server_replaced_during_the_run_is_not_a_pass(self):
        report, _sent, _spawned = self.drive(after={**fixture.DETAIL, "boot_incarnation": "boot-2"})
        self.assertEqual((report["status"], report["reason"]), ("UNEVALUABLE", "SERVER_CHANGED_DURING_RUN"))


if __name__ == "__main__":
    unittest.main()
