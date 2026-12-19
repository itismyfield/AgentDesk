"""agy cell E-65 verdicts, input gating, deploy requests, the deploy hook branch and the E-66 rotation (synthetic only)."""
import base64
import contextlib
import fcntl
import hashlib
import io
import json
import os
import plistlib
import signal
import threading
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import urllib.error
import uuid
from unittest import mock

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO))
from scripts.dev_instance import discord_rest, manifest, lease as pool_lease  # noqa: E402
from scripts.dev_instance.driver_admission import Admission, IdentityRefused  # noqa: E402
from scripts.dev_instance.files import InstanceError  # noqa: E402
from scripts.e2e.agy_cell import __main__ as cell_cli, driver, instance, judge, scenario  # noqa: E402
from scripts.e2e.continuous import __main__ as continuous_cli, budget, channel_lock, publication, release_host, runner, summary  # noqa: E402
from scripts.e2e.continuous.store import read_json, write_json  # noqa: E402

BOT, ANNOUNCE, CHANNEL, HEAD = "1573471163663785994", "900006", "900004", "a" * 40
FOOTER = "-# ⏱️ 3s"
MANIFEST = {"instance_id": "inst", "head": HEAD, "root": "/nonexistent-agy-root",
            "api": {"self_url": "http://127.0.0.1:18791"},
            "profile": {"name": "agy-headless", "channels": [CHANNEL], "bots": {"antigravity": BOT, "driver": "900003"}}}
ADMITTED = Admission(MANIFEST, {"nonce": "n1", "binary_sha256": "b" * 64},
                     [{"name": "announce_bot_token", "application_id": ANNOUNCE}])


def long_parts(run):
    lines = judge.long_lines(run)
    return ["\n".join(lines[:20]), "\n".join(lines[20:40]), "\n".join(lines[40:]) + "\n" + FOOTER]


class Cell:
    """A synthetic instance: scripted provider rows and lease state per input, on a fake clock."""

    def __init__(self, replies, busy=4.0, session=lambda index: "s1", nonce_after="n1"):
        self.now, self.inputs, self.replies, self.busy = 0.0, [], replies, busy
        self.session, self.nonce_after = session, nonce_after

    def clock(self):
        return self.now

    def sleep(self, seconds):
        self.now += max(seconds, 0.5)

    def send_announce(self, channel, text):
        self.inputs.append((str(1000 * (len(self.inputs) + 1)), self.now, text))
        return self.inputs[-1][0]

    def channel_messages(self, channel, after):
        index = next(i for i, row in enumerate(self.inputs) if row[0] == after)
        sent, run = self.inputs[index][1], self.inputs[index][2].split("-")[1] if "AGY-" in self.inputs[index][2] else None
        rows = []
        for delay, offset, content in self.replies(index, self.inputs[index][2]):
            if self.now >= sent + delay:
                rows.append({"id": str(int(after) + offset), "channel_id": channel, "author": {"id": BOT}, "content": content})
        return rows

    def local(self, url, deadline):
        if url.endswith("/api/health"):
            return {"test_instance": {"nonce": self.nonce_after}}
        if not self.inputs:
            return None
        input_id, sent, _ = self.inputs[-1]
        return {"user_message_id": int(input_id), "turn_nonce": f"t{input_id}"} if self.now < sent + self.busy else None

    def run(self, **patches):
        with mock.patch.object(scenario, "inflight_session",
                               lambda root, channel, input_id: self.session(int(input_id) // 1000 - 1)):
            return scenario.run_e65(ADMITTED, self, scenario.load_spec(), local=self.local, clock=self.clock,
                                    sleep=self.sleep, run_id="r1", **patches)


def good(index, prompt):
    if index == 1:
        return [(1, 1, part) for part in long_parts("r1")[:1]] + [(2, 2, long_parts("r1")[1]), (3, 3, long_parts("r1")[2])]
    marker = prompt.rsplit(" ", 1)[-1]
    return [(1, 1, marker), (2, 2, FOOTER)]


class E65Verdict(unittest.TestCase):
    def test_recorded_short_long_short_sequence_passes_with_every_evidence(self):
        result = Cell(good).run()
        self.assertEqual((result["status"], result["transmissions"], result["reasons"]), ("PASS", 3, {}))
        self.assertEqual(result["tool_observation"], "unobserved")

    def test_false_pass_paths_are_reasons(self):
        lost = lambda i, p: [good(i, p)[0], good(i, p)[2]] if i == 1 else good(i, p)
        duplicated = lambda i, p: good(i, p) + [(4, 9, long_parts("r1")[0])] if i == 1 else good(i, p)
        two = lambda i, p: [(1, 1, "\n".join(long_parts("r1")[:2])), (3, 3, long_parts("r1")[2])] if i == 1 else good(i, p)
        late = lambda i, p: good(i, p) + [(5, 7, p.rsplit(" ", 1)[-1])] if i == 2 else good(i, p)
        unfixed = lambda i, p: good(i, p) + [(4, 1, long_parts("r1")[0] + " ")] if i == 1 else good(i, p)
        no_footer = lambda i, p: [(1, 1, p.rsplit(" ", 1)[-1])] if i == 0 else good(i, p)
        cases = [(Cell(lost), "L", "reassembly_mismatch"), (Cell(duplicated), "L", "duplicate_body"),
                 (Cell(two), "L", "not_split_into_three"), (Cell(late), "T2", "late_body"),
                 (Cell(unfixed, busy=6), "L", "early_fragments_not_fixed"), (Cell(no_footer), "T1", "timeout"),
                 (Cell(good, busy=99), "T1", "lease_not_released"),
                 (Cell(good, session=lambda i: f"s{i}"), "scenario", "conversation_not_continued"),
                 (Cell(good, session=lambda i: None), "scenario", "conversation_not_continued"),
                 (Cell(good, nonce_after="n2"), "scenario", "instance_restarted_or_unobserved")]
        for cell, part, reason in cases:
            with self.subTest(reason=reason):
                result = cell.run()
                self.assertEqual(result["status"], "FAIL")
                self.assertIn(reason, result["reasons"].get(part, []))
        # A turn that never terminates stops the sequence: no further input is sent.
        self.assertEqual(Cell(no_footer).run()["transmissions"], 1)

    def test_only_the_fresh_session_banner_on_the_first_body_is_ignored(self):
        def first(lead, extra=()):
            return lambda i, p: [(1, 1, lead + p.rsplit(" ", 1)[-1]), *extra, (2, 2, FOOTER)] if i == 0 else good(i, p)
        for lead in ("🆕 새 세션 시작\n\n", "🆕 새 세션 시작 (최근 대화 7개를 읽어들였습니다)\n\n"):
            self.assertEqual(Cell(first(lead)).run()["status"], "PASS")
        for cell in (Cell(first("안녕\n\n")), Cell(first("🆕 새 세션 시작\n\n", [(1, 5, "🆕 새 세션 시작\n\nAGY-r1-T1")]))):
            self.assertIn("short_body_mismatch", cell.run()["reasons"].get("T1", []))

    def test_last_turn_needs_its_late_duplicate_window(self):
        turn = judge.Turn("short", "AGY-r1-T2", "3000", "-# ⏱️", done_at=10.0, idle_at=11.0, session="s1",
                          lease_turn={"user_message_id": 3000, "turn_nonce": "x"}, observed_until=14.0)
        turn.observe({"id": "3001", "content": "AGY-r1-T2"}, 9.0)
        self.assertIn("late_window_unobserved", judge.judge_turn(turn, last=True))
        self.assertNotIn("late_window_unobserved", judge.judge_turn(turn, last=False))

    def test_busy_or_unreadable_lease_at_start_sends_nothing(self):
        cell = Cell(good)
        cell.inputs = [("1", 0.0, "foreign")]
        self.assertEqual((cell.run()["status"], len(cell.inputs)), ("UNEVALUABLE(precondition)", 1))
        broken = Cell(good)
        broken.local = mock.Mock(side_effect=InstanceError("down"))
        self.assertEqual((broken.run()["transmissions"], broken.inputs), (0, []))

    def test_unregistered_mailbox_lease_reads_idle_and_other_conflicts_stay_unreadable(self):
        url = MANIFEST["api"]["self_url"] + "/api/turn-lease/antigravity/" + CHANNEL
        for body, idle in ((b'{"error":"mailbox is not registered"}', True), (b'{"error":"mailbox actor did not answer"}', False)):
            errors = [urllib.error.HTTPError(url, 409, "Conflict", {}, io.BytesIO(body)) for _ in range(2)]
            opener = contextlib.nullcontext(mock.Mock(open=mock.Mock(side_effect=errors)))
            with self.subTest(idle=idle), mock.patch.object(scenario.identity, "_transport", return_value=opener):
                if idle:
                    self.assertIsNone(scenario.local_json(url, float("inf")))
                    with self.assertRaises(InstanceError):
                        scenario.local_json(url, float("inf"), registered=True)
                else:
                    self.assertRaises(InstanceError, scenario.local_json, url, float("inf"))

    def test_refused_driver_admission_never_builds_the_rest_client(self):
        factory = mock.Mock()
        with mock.patch.object(scenario, "admit", side_effect=IdentityRefused("x")):
            result = scenario.execute(Path("/b"), "inst", scenario.load_spec(), rest_factory=factory)
        self.assertEqual((result["status"], result["transmissions"]), ("UNEVALUABLE(identity)", 0))
        factory.assert_not_called()

    def test_announce_input_is_bound_to_the_allowlist_and_announce_author(self):
        calls = []
        def request(role, method, path, body=None):
            calls.append((role, method, path))
            return {"id": "77", "channel_id": CHANNEL, "author": {"id": ANNOUNCE if body["content"] == "ok" else BOT}}
        client = discord_rest.Client(ADMITTED, 0, request=request)
        self.assertEqual(client.send_announce(CHANNEL, "ok"), "77")
        for channel, text in [("900099", "ok"), (CHANNEL, "spoofed")]:
            with self.subTest(channel=channel, text=text), self.assertRaises(InstanceError):
                client.send_announce(channel, text)
        self.assertEqual([call[:2] for call in calls], [("announce", "POST")] * 2)


def fixture_credential_ref(field):
    return "op://" + "/".join(("fixture-vault", "fixture-item", field))


class CellFixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.config = self.root / "agy.json"
        (self.root / "profile").write_text('{"name": "agy-headless"}')
        self.save(True)

    def save(self, enabled):
        paths = {key: str(self.root / key) for key in ("state", "worktree", "profile", "admission", "resources")}
        self.config.write_text(json.dumps({
            "schema_version": 1, "enabled": enabled, "state_dir": paths["state"], "worktree": paths["worktree"],
            "profile": paths["profile"], "admission": paths["admission"], "resources": paths["resources"],
            "deploy_lock": str(self.root / "deploy.lock"),
            "credentials": {name: fixture_credential_ref(name) for name in
                            ("antigravity_bot_token", "announce_bot_token", "notify_bot_token", "gemini_api_key")}}))


    def kill_holder(self, state):
        """A real process that took the cell input lock and died by SIGKILL, leaving its owner mark."""
        child = subprocess.Popen([sys.executable, "-c", (
            "import sys, time; sys.path.insert(0, sys.argv[1]); from pathlib import Path;"
            "from scripts.e2e.agy_cell import instance\n"
            "with instance.input_authority(Path(sys.argv[2]), lambda: True):\n print('held', flush=True); time.sleep(60)"),
            str(REPO), str(state)], stdout=subprocess.PIPE, text=True)
        self.assertEqual(child.stdout.readline().strip(), "held")
        os.kill(child.pid, signal.SIGKILL)
        child.wait()
        child.stdout.close()


class DeployRequests(CellFixture):
    def test_switched_off_queues_and_runs_nothing(self):
        self.save(False)
        self.assertEqual(instance.enqueue(self.config, "deploy-1", HEAD), {"status": "DISABLED"})
        run = mock.Mock()
        self.assertEqual(instance.drain(instance.load_config(self.config), run), {"status": "DISABLED"})
        run.assert_not_called()
        self.assertFalse((self.root / "state").exists())

    def test_only_the_newest_request_runs_and_stale_ones_have_no_result(self):
        with mock.patch("time.time", side_effect=[100, 200]):
            for request in ("deploy-1", "deploy-2"):
                self.assertEqual(instance.enqueue(self.config, request, HEAD)["status"], "SUBMITTED")
        config, run = instance.load_config(self.config), mock.Mock(return_value={"status": "PASS"})
        self.assertEqual(instance.drain(config, run, now=300)["superseded"], ["deploy-1"])
        run.assert_called_once()
        self.assertEqual(read_json(self.root / "state/requests.json", {}),
                         {"deploy-1": "SUPERSEDED(deploy-2)", "deploy-2": "PASS"})
        with mock.patch("time.time", return_value=400):
            instance.enqueue(self.config, "deploy-3", HEAD)
        stale = mock.Mock()
        self.assertEqual(instance.drain(config, stale, now=400 + instance.NO_RESULT_S + 1)["status"], "FAIL(FAIL)")
        stale.assert_not_called()
        self.assertEqual(read_json(self.root / "state/results/deploy-3.json", {})["reasons"], {"request": ["NO_RESULT"]})

    def test_ensure_pipes_credentials_and_refuses_an_unclean_head_before_prepare(self):
        config, calls, pipes = instance.load_config(self.config), [], []
        replies = {"rev-parse": HEAD + "\n", "status": "", "prepare": '{"instance_id": "u1"}',
                   "validate": '{"status": "DECLARATION_VALID"}'}
        def execute(argv, timeout, env=None, cwd=None):
            calls.append([str(part) for part in argv])
            return next((value for key, value in replies.items() if key in map(str, argv)), "")
        self.assertEqual(instance.ensure(config, HEAD, execute=execute, pipe=lambda *a: pipes.append(a)), "u1")
        self.assertEqual([source for source, _, _ in pipes],
                         [["agent-op", "read", fixture_credential_ref(name)]
                          for name in ("announce_bot_token", "antigravity_bot_token", "gemini_api_key", "notify_bot_token")])
        self.assertTrue(all("op://" not in " ".join(call) for call in calls))
        self.assertEqual(pipes[0][2]["PATH"].split(":")[0], str(self.root / "worktree/target/debug"))
        # Same head reuses the instance only while its credential references are unchanged.
        prepares = lambda: sum("prepare" in call for call in calls)
        instance.ensure(config, HEAD, execute=execute, pipe=lambda *a: None)
        self.assertEqual(prepares(), 1)
        for refs in ({**config["credentials"], "gemini_api_key": fixture_credential_ref("replacement-field")},
                     {k: v for k, v in config["credentials"].items() if k != "gemini_api_key"}):
            instance.ensure({**config, "credentials": refs}, HEAD, execute=execute, pipe=lambda *a: None)
        self.assertEqual(prepares(), 3)
        replies["status"] = " M dirty\n"
        (self.root / "state/instance.json").unlink()
        calls.clear()
        with self.assertRaises(InstanceError):
            instance.ensure(config, HEAD, execute=execute, pipe=lambda *a: None)
        self.assertFalse(any("prepare" in call for call in calls))
        with self.assertRaises(InstanceError):
            instance.ensure(config, "HEAD", execute=execute)

    def test_instance_env_prioritizes_its_python_and_keeps_an_environment_allowlist(self):
        python_bin = Path("/usr/local/bin")
        homebrew_bins = (Path("/opt/homebrew/bin"), Path("/opt/homebrew/opt/postgresql@17/bin"))
        operator_bin = self.root / "bin"
        existing_dirs = (*homebrew_bins, python_bin, operator_bin)
        debug_bin = self.root / "worktree/target/debug"
        with (
            mock.patch.object(sys, "executable", str(python_bin / "python3")),
            mock.patch.object(Path, "is_dir", autospec=True, side_effect=existing_dirs.__contains__),
            mock.patch.dict(os.environ, {"HOME": str(self.root), "PATH": "/caller/bin",
                                         "GEMINI_API_KEY": "fixture-value", "UNRELATED": "fixture-value"}, clear=True),
        ):
            env = instance.instance_env({"worktree": self.root / "worktree"})
        expected_path = os.pathsep.join(map(str, (debug_bin, python_bin, *homebrew_bins, operator_bin, "/usr/bin", "/bin")))
        self.assertEqual(env, {"PATH": expected_path, "HOME": str(self.root), "LC_ALL": "C"})

    def test_pipe_finds_agent_op_in_home_bin_without_inheriting_credentials(self):
        agent_op = self.root / "bin/agent-op"
        agent_op.parent.mkdir()
        agent_op.write_text('#!/bin/sh\ntest -z "$GEMINI_API_KEY" && echo fixture\n')
        agent_op.chmod(0o700)
        with mock.patch.dict(os.environ, {"PATH": "/usr/bin:/bin", "HOME": str(self.root),
                                          "GEMINI_API_KEY": "fixture-value"}, clear=True):
            instance._pipe(["agent-op", "read", "fixture"], ["/bin/sh", "-c", 'read value && test "$value" = fixture'],
                           instance.instance_env({"worktree": self.root}))

    def hook(self, agy_config, *, launchctl_print_rc=0):
        tools = self.root / "tools"
        tools.mkdir(exist_ok=True)
        (tools / "python3").write_text(f"#!/bin/sh\nexec {sys.executable} \"$@\"\n")
        (tools / "python3").chmod(0o755)
        (tools / "launchctl").write_text(
            "#!/bin/sh\n"
            "printf '%s\\n' \"$*\" >> \"$HOME/launchctl.log\"\n"
            f'[ "$1" = print ] && exit {launchctl_print_rc}\n'
            "exit 0\n"
        )
        (tools / "launchctl").chmod(0o755)
        env = {"HOME": str(self.root), "PATH": f"{tools}:/usr/bin:/bin",
               "AGENTDESK_E2E_CONTINUOUS_CONFIG": str(self.root / "absent.json"),
               "AGENTDESK_E2E_AGY_CONFIG": str(agy_config)}
        return subprocess.run(["bash", str(REPO / "scripts/e2e/continuous/after_deploy.sh"), str(REPO), HEAD, "s1"],
                              env=env, capture_output=True, text=True, timeout=60)

    def test_deploy_hook_queues_without_the_continuous_config_and_obeys_the_switch(self):
        done = self.hook(self.config)
        self.assertEqual(done.returncode, 0)
        self.assertEqual(read_json(self.root / "state/inbox/deploy-s1.json", {})["deploy_sha"], HEAD)
        launchctl_log = self.root / "launchctl.log"
        service = f"gui/{os.geteuid()}/com.agentdesk.e2e-continuous-agy"
        calls = [f"bootout {service}", f"print {service}"]
        self.assertEqual(launchctl_log.read_text().splitlines(), calls)
        (self.root / "state/inbox/deploy-s1.json").unlink()
        self.save(False)
        done = self.hook(self.config)
        self.assertEqual((done.returncode, '"status": "DISABLED"' in done.stdout), (0, True))
        self.assertFalse((self.root / "state/inbox/deploy-s1.json").exists())
        done = self.hook(self.root / "missing.json")
        self.assertEqual((done.returncode, done.stdout), (0, ""))
        self.assertEqual(launchctl_log.read_text().splitlines(), calls)


E66_KEYS = [f"E-66/{name}" for name in ("T1", "L", "T2", "scenario")]
REPORT = {"schema_version": 2, "status": "PASS", "transmissions": 3, "instance_id": "i1", "boot_id": "n1", "head": HEAD,
          "binary_sha256": "b" * 64, "profile_hash": "c" * 64, "evidence_paths": ["/evidence/e66.json"],
          "assertions": [{"key": key, "complete": True, "status": "PASS"} for key in E66_KEYS]}
FAKE_DRIVER = """import json, os, signal, sys
from pathlib import Path
root = Path(sys.argv[1])
with open(root / "calls.jsonl", "a") as out:
    out.write(json.dumps({"argv": sys.argv[2:], "lease": os.environ.get("AGENTDESK_E2E_CHANNEL_LEASE")}) + "\\n")
reply = json.loads((root / "reply.json").read_text())
if reply.get("kill_parent"):
    # The driver finished sending and releases its copy before crashing the supervisor.
    os.close(json.loads(os.environ["AGENTDESK_E2E_CHANNEL_LEASE"])["fd"])
    os.kill(os.getppid(), signal.SIGKILL)
    sys.exit(0)
print(json.dumps(reply))
"""


def acp_delivery(root, run, name, *, stage="Complete", terminal=None, destination=int(CHANNEL)):
    message = imessage_message_id(CHANNEL, f"agy-e2e-{run}-{name}")
    path = Path(root) / "o_store" / CHANNEL / "agy-delivery" / f"{message}.json"
    if terminal is None:
        body = "\n".join(judge.long_lines(run)) if name == "L" else f"AGY-{run}-{name}"
        terminal = {"Done": {"conversation": "00000000-0000-4000-8000-000000000001", "body": body}}
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps({"version": 5, "key": {"destination": destination, "id": int(message),
                                                      "nonce": str(uuid.UUID(int=int(message)))},
                                "ended": stage, "recorded": {"terminal": terminal}}))


def imessage_message_id(channel, guid):
    """The input message id the server assigns an iMessage-origin deliver (`input_owner/origin.rs`)."""
    digest = hashlib.sha256(b"imessage-input:" + int(channel).to_bytes(8, "big") + guid.encode()).digest()
    return str(int.from_bytes(digest[:8], "big") | (1 << 63))


# `/api/health/detail` rows as `writer_readiness.rs` publishes them today: Claude and Codex writers only.
TODAY_DETAIL = {"tui_o_writer_readiness": [{"provider": "claude", "channel_id": "900001", "accepts": True}]}
READY_DETAIL = {"tui_o_writer_readiness": [{"provider": "antigravity", "channel_id": CHANNEL, "accepts": True}]}


class AcpServer(Cell):
    """The instance side of an agy-acp run: health detail, deliver replies and leases keyed by the server's ids."""

    def __init__(self, detail, replies=good):
        super().__init__(replies)
        self.detail, self.delivered = detail, []
        self.send_announce = mock.Mock(side_effect=AssertionError("no bot input on the ACP cell"))

    def deliver(self, base, agent, text, author, guid, deadline):
        self.delivered.append((agent, author, guid))
        message = imessage_message_id(CHANNEL, guid)
        self.inputs.append((message, self.now, text))
        return {"ok": True, "delivery": "started", "turn_id": f"discord:{CHANNEL}:{message}", "channel_id": CHANNEL}

    def channel_messages(self, channel, after):
        # Listing starts at the pre-send anchor; the replies belong to the latest input.
        index, (input_id, sent, prompt) = len(self.inputs) - 1, self.inputs[-1]
        return [{"id": str(int(after) + offset), "channel_id": channel, "author": {"id": BOT}, "content": content}
                for delay, offset, content in self.replies(index, prompt) if self.now >= sent + delay]

    def local(self, url, deadline):
        if url.endswith("/api/health/detail"):
            return self.detail
        row = super().local(url, deadline)
        if row is not None and "user_message_id" in row:
            row["turn_nonce"] = str(uuid.UUID(int=row["user_message_id"]))
        return row


class StopServer(AcpServer):
    def __init__(self, root, failure=None):
        super().__init__(READY_DETAIL)
        self.root, self.failure = Path(root), failure
        self.session = "00000000-0000-4000-8000-000000000001"
        self.execution, self.log_id = uuid.uuid4(), uuid.uuid4()
        self.send_announce = mock.Mock(side_effect=self.stop)
        self.stop_id = None

    def deliver(self, base, agent, text, author, guid, deadline):
        reply = super().deliver(base, agent, text, author, guid, deadline)
        name = guid.rsplit("-", 1)[1]
        if name == "stop_followup" and self.failure == "no_followup_start":
            raise InstanceError("fixture followup delivery refused")
        if name != "stop_command":
            body = "\n".join(judge.long_lines("r1")) if name == "L" else text.rsplit(" ", 1)[-1]
            if name != "stop_followup" or self.failure != "followup":
                acp_delivery(self.root, "r1", name, terminal={"Done": {"conversation": self.session, "body": body}})
            return reply
        message = int(self.inputs[-1][0])
        self.key = {"destination": int(CHANNEL), "id": message, "nonce": str(uuid.UUID(int=message))}
        self.row = {"version": 5, "key": self.key, "ended": None,
                    "live": {"execution_nonce": str(self.execution), "cards": []}, "footer": None}
        self.path = self.root / "o_store" / CHANNEL / "agy-delivery" / f"{message}.json"
        self.path.write_text(json.dumps(self.row))
        self.relay = self.root / "ar" / self.execution.hex / "relay"
        self.relay.mkdir(parents=True)
        self.stream = bytearray()
        self.frame(kind="header", header={"destination": int(CHANNEL), "execution_nonce": str(self.execution),
                   "log_id": str(self.log_id), "config_id": "fixture", "wire_version": 1, "log_version": 1,
                   "procedure_version": 1})
        key = "foreground-prompt:" + self.key["nonce"]
        self.action(key, {"kind": "foreground_prompt", **self.key}, "session/prompt", 3)
        if self.failure == "already_cancelled":
            self.cancel_frames()
        return reply

    def frame(self, **frame):
        offset, payload = len(self.stream), json.dumps(frame).encode()
        self.stream.extend(len(payload).to_bytes(8, "big") + payload + bytes(32))
        (self.relay / "relay.log").write_bytes(self.stream)
        (self.relay / "durable-end").write_text(json.dumps(
            {"log_id": str(self.log_id), "end": len(self.stream), "digest": [0] * 32}))
        return offset

    def action(self, key, intent, method, rpc_id):
        cause = self.frame(kind="intent", epoch=1, body=intent)
        request = {"jsonrpc": "2.0", "method": method, "params": {"sessionId": self.session}}
        if rpc_id:
            request.update(id=rpc_id)
            request["params"]["prompt"] = [{"type": "text", "text": "fixture"}]
        start = self.frame(kind="accepted", epoch=1, action={"key": key, "cause": cause, "members": [],
                           "direction": "Request" if rpc_id else "Notification", "rpc_id": rpc_id,
                           "raw_b64": base64.b64encode(json.dumps(request).encode()).decode()})
        self.frame(kind="write_result", accepted_start=start, complete=True)

    def cancel_frames(self):
        self.action("cancel:foreground-prompt:" + self.key["nonce"], {"kind": "recorded_cancel", "prompt": 3},
                    "session/cancel", None)
        if self.failure == "escalated":
            self.frame(kind="exit", code=None, signal=15)
            self.frame(kind="seal")
        else:
            response = {"jsonrpc": "2.0", "id": 3, "result": {
                "stopReason": "refusal" if self.failure == "refusal" else "cancelled"}}
            self.frame(kind="inbound", raw_b64=base64.b64encode(json.dumps(response).encode()).decode())

    def stop(self, channel, text):
        if (channel, text) != (CHANNEL, "!stop"):
            raise AssertionError("unexpected control input")
        if self.failure == "send_unconfirmed":
            raise InstanceError("fixture stop delivery unconfirmed")
        self.stop_id = str(int(scenario.snowflake_at(self.wall())) + 1)
        consumed = self.root / "runtime/last_message/antigravity" / f"{channel}.consumed.json"
        consumed.parent.mkdir(parents=True)
        consumed.write_text(json.dumps([] if self.failure == "not_consumed" else [int(self.stop_id)]))
        if self.failure == "timeout":
            return self.stop_id
        if self.failure != "unrelated":
            self.cancel_frames()
        self.footer_id = str(int(self.stop_id) + 1)
        self.row.update(ended="Footer" if self.failure == "unsettled" else "Complete",
                        recorded={"terminal": "Failed", "footer": "-# Antigravity 실행 실패"},
                        footer={"message": int(self.footer_id), "bot": int(BOT)})
        if self.failure == "normal_done":
            self.row["recorded"]["terminal"] = {"Done": {"conversation": self.session, "body": "not cancelled"}}
        self.path.write_text(json.dumps(self.row))
        return self.stop_id

    def wall(self):
        return 1420070401 + self.now

    def local(self, url, deadline):
        row = super().local(url, deadline)
        if not self.delivered or not self.delivered[-1][2].endswith("-stop_command") or "turn-lease" not in url:
            return row
        if self.failure == "budget":
            self.now = 90
        if self.failure == "unregistered" and self.stop_id:
            raise InstanceError("missing mailbox")
        if self.failure == "lease" and self.stop_id:
            row = {"user_message_id": self.key["id"], "turn_nonce": self.key["nonce"]}
        if row is not None:
            row.update(provider="antigravity", channel_id=int(CHANNEL))
            if self.failure == "foreign":
                row.update(user_message_id=self.key["id"] + 1)
        return row

    def channel_messages(self, channel, after):
        if not self.delivered[-1][2].endswith("-stop_command"):
            return super().channel_messages(channel, after)
        if not self.stop_id or not getattr(self, "footer_id", None):
            return []
        row = {"id": self.footer_id, "channel_id": channel, "author": {"id": BOT, "bot": True},
               "content": "-# Antigravity 실행 실패"}
        if self.failure == "wrong_receipt":
            return [{**row, "id": str(int(row["id"]) + 1)}]
        if self.failure in ("check_done", "checkmark", "plain_done"):
            chrome = {"check_done": "-# ✅ 완료", "checkmark": "-# ✅ · model", "plain_done": "-# 완료"}
            return [{**row, "content": chrome[self.failure]}]
        if self.failure == "done_footer" or (self.failure == "late_done" and self.now >= self.inputs[-1][1] + 6):
            return [row, {**row, "id": str(int(row["id"]) + 1), "content": FOOTER}]
        return [row]


class AcpCell(unittest.TestCase):
    """agy-acp inputs: readiness-gated human `/turn/deliver` only, judged on recorded ACP delivery, bounded by the granted time."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = temporary.name
        profile = {**MANIFEST["profile"], "name": "agy-acp", "human_user": "42"}
        self.admitted = Admission({**MANIFEST, "root": self.root, "profile": profile}, ADMITTED.run, ADMITTED.observed)

    def run_acp(self, server, **options):
        return scenario.run_e65(self.admitted, server, scenario.load_spec(), local=server.local, clock=server.clock,
                                sleep=server.sleep, run_id="r1", acp={"agent": "antigravity", "author": "42"},
                                send=server.deliver, **options)

    def test_e66_stop_contract_is_acp_only(self):
        spec = scenario.load_spec(driver.SPEC)
        self.assertEqual(spec["pending"], ["input_while_busy", "restart_resume"])
        self.assertEqual([step["name"] for step in spec["turns"]], ["T1", "L", "T2", "stop_command", "stop_followup"])
        cell = Cell(good)
        with mock.patch.object(scenario, "inflight_session", return_value="s1"):
            headless = scenario.run_e65(ADMITTED, cell, spec, local=cell.local, clock=cell.clock,
                                        sleep=cell.sleep, run_id="r1")
        self.assertEqual((headless["status"], headless["transmissions"]), ("PASS", 3))
        profile = Path(self.root) / "profile"
        profile.write_text("agy-headless")
        report = driver.report(headless, {"state_dir": Path(self.root), "profile": profile}, "r1")
        self.assertEqual([item["key"] for item in report["assertions"]], E66_KEYS)
        missing = driver.report(headless, {"state_dir": Path(self.root), "profile": profile}, "missing", "agy-acp")
        self.assertEqual((missing["status"], missing["reason"]), ("FAIL", "incomplete_e66_assertions"))

    def test_e66_stop_requires_current_cancel_failed_release_no_done_and_a_completed_followup(self):
        cases = [(None, None), ("escalated", None), ("timeout", "stop_not_cancelled"),
                 ("lease", "lease_not_released"), ("unsettled", "stop_not_settled"),
                 ("done_footer", "unexpected_completion_footer"), ("followup", "followup_not_completed"),
                 ("unrelated", "stop_not_cancelled"), ("refusal", "stop_not_cancelled"),
                 ("unregistered", "lease_not_released"), ("late_done", "unexpected_completion_footer"),
                 ("normal_done", "unexpected_completion_footer"), ("not_consumed", "stop_command_not_consumed"),
                 ("wrong_receipt", "failed_footer_unobserved"), ("budget", "stop_not_sent"),
                 ("check_done", "unexpected_completion_footer"), ("checkmark", "unexpected_completion_footer"),
                 ("plain_done", "unexpected_completion_footer"), ("send_unconfirmed", "stop_send_unconfirmed"),
                 ("no_followup_start", "followup_not_started"),
                 ("foreign", "stop_not_sent"), ("already_cancelled", "stop_not_sent")]
        for mode, reason in cases:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory(dir=self.root) as temp:
                temp = str(Path(temp).resolve())
                server = StopServer(temp, mode)
                admitted = Admission({**self.admitted.manifest, "root": temp}, ADMITTED.run, ADMITTED.observed)
                with mock.patch.object(scenario, "admit", return_value=admitted):
                    result = scenario.execute(Path(temp), "inst", scenario.load_spec(driver.SPEC),
                                              profiles=("agy-acp",), rest_factory=lambda *_: server, local=server.local,
                                              clock=server.clock, sleep=server.sleep, wall=server.wall,
                                              run_id="r1", send=server.deliver, budget_until=90 if mode == "budget" else None)
                profile = Path(temp) / "profile"
                profile.write_text("agy-acp")
                report = driver.report(result, {"state_dir": Path(temp), "profile": profile}, "r1")
                by_key = {row["key"]: row["status"] for row in report["assertions"]}
                self.assertIn("E-66/stop_command", by_key)
                expected = "FAIL" if reason else "PASS"
                self.assertEqual((result["status"], by_key["E-66/stop_command"]), (expected, expected), result)
                if reason:
                    self.assertIn(reason, result["reasons"]["stop_command"])
                else:
                    self.assertEqual(result["transmissions"], 6)
                    self.assertEqual(result["stop_command"]["message_id"], server.stop_id)
                    self.assertTrue(result["stop_command"]["consumed"])
                    self.assertEqual(list(result["inputs"]), ["T1", "L", "T2", "stop_command", "stop_followup"])
                if mode in ("foreign", "already_cancelled", "budget"):
                    server.send_announce.assert_not_called()
                else:
                    server.send_announce.assert_called_once_with(CHANNEL, "!stop")
                self.assertEqual(any(guid.endswith("-stop_followup") for _, _, guid in server.delivered),
                                 mode in (None, "escalated", "followup", "no_followup_start"))

    def test_acp_inputs_wait_for_a_ready_writer_use_server_turn_ids_and_need_the_recorded_delivery(self):
        today = AcpServer(TODAY_DETAIL)
        unready = self.run_acp(today)
        self.assertEqual((unready["status"], unready["transmissions"], today.delivered),
                         ("UNEVALUABLE(precondition)", 0, []))
        self.assertEqual(unready["reasons"], {"preflight": ["acp_writer_unready"]})
        missing = self.run_acp(server := AcpServer(READY_DETAIL))
        self.assertIn("acp_evidence_missing", missing["reasons"]["T1"])
        self.assertNotIn("turn_identity_unobserved", missing["reasons"]["T1"])
        self.assertEqual(server.delivered[0], ("antigravity", "42", "agy-e2e-r1-T1"))
        for name in ("T1", "L", "T2"):
            acp_delivery(self.root, "r1", name, destination=int(CHANNEL) + 1)
        self.assertIn("observation_failed", self.run_acp(AcpServer(READY_DETAIL))["reasons"]["T1"])
        for name in ("T1", "L", "T2"):
            acp_delivery(self.root, "r1", name)
        passed = self.run_acp(server := AcpServer(READY_DETAIL))
        self.assertEqual((passed["status"], passed["output_path"], passed["transmissions"]), ("PASS", "acp", 3))
        self.assertEqual(passed["inputs"]["T1"], imessage_message_id(CHANNEL, "agy-e2e-r1-T1"))
        self.assertEqual(server.send_announce.call_count, 0)
        # The author is the profile's human user; a profile without one sends nothing.
        factory = mock.Mock()
        nameless = Admission({**self.admitted.manifest, "profile": {**self.admitted.manifest["profile"], "human_user": None}},
                             ADMITTED.run, ADMITTED.observed)
        with mock.patch.object(scenario, "admit", return_value=nameless):
            refused = scenario.execute(Path("/b"), "inst", scenario.load_spec(), profiles=("agy-acp",), rest_factory=factory)
        self.assertEqual((refused["status"], refused["transmissions"]), ("UNEVALUABLE(precondition)", 0))
        factory.assert_not_called()

    def test_early_footer_does_not_admit_the_next_input(self):
        acp_delivery(self.root, "r1", "T1", stage="Footer")
        server = AcpServer(READY_DETAIL)
        original_sleep = server.sleep
        sent = []
        original_deliver = server.deliver

        def sleep(seconds):
            original_sleep(seconds)
            if server.now == 8:
                for name in ("T1", "L", "T2"):
                    acp_delivery(self.root, "r1", name)

        def deliver(*args):
            sent.append(server.now)
            return original_deliver(*args)

        server.sleep, server.deliver = sleep, deliver
        self.assertEqual(self.run_acp(server)["status"], "PASS")
        self.assertEqual(sent, [0, 8, 12])

    def test_failed_record_stops_sequence_without_waiting_for_footer_or_timeout(self):
        acp_delivery(self.root, "r1", "T1", stage="Footer", terminal="Failed")
        server = AcpServer(READY_DETAIL, replies=lambda *_: [])
        result = self.run_acp(server)
        self.assertEqual((result["status"], result["transmissions"], server.now), ("FAIL", 1, 0))
        self.assertIn("acp_terminal_failed", result["reasons"]["T1"])

    def test_stale_delivery_nonce_cannot_complete_a_new_lease(self):
        acp_delivery(self.root, "r1", "T1")
        server = AcpServer(READY_DETAIL)
        original = server.local

        def local(url, deadline):
            row = original(url, deadline)
            if row is not None and "turn_nonce" in row:
                row["turn_nonce"] = str(uuid.UUID(int=1))
            return row

        server.local = local
        result = self.run_acp(server)
        self.assertEqual((result["status"], result["transmissions"]), ("FAIL", 1))
        self.assertIn("observation_failed", result["reasons"]["T1"])

    def test_marker_must_be_in_the_recorded_body(self):
        acp_delivery(self.root, "r1", "T1", terminal={"Done": {
            "conversation": "00000000-0000-4000-8000-000000000001", "body": "different answer"}})
        result = self.run_acp(AcpServer(READY_DETAIL))
        self.assertIn("acp_body_mismatch", result["reasons"]["T1"])

    def test_the_instance_config_admits_the_profile_human_as_a_deliver_author(self):
        from scripts.dev_instance.config import build_config
        profile = {"schema_version": 1, "name": "agy-acp", "human_user": "900042", "channels": [CHANNEL],
                   "bots": {"antigravity": BOT, "driver": "900003"},
                   "features": {"env": {"ADK_BUSY_INJECT": "off", "ADK_BUSY_INJECT_DISCORD_CHANNELS": [],
                                        "ADK_BUSY_INJECT_STASH_CHANNELS": [], "ADK_QUEUED_HEAD_INJECT": "0",
                                        "ADK_TURN_PRESENCE_TAIL": "0", "ADK_INTAKE_ROUTING_MODE": "disabled",
                                        "ADK_IMSG_OBLIGATIONS": "0"},
                                "tui_writer": True, "tui_turn": False, "capacity_aware": True, "preferred_node": "local"}}
        config = build_config(Path(self.root), profile, 18791, 15432, "00000000-0000-4000-8000-000000000001")
        auth = config["discord"]["bots"]["antigravity"]["auth"]
        # The server admits remote human input only with an explicit owner, and the author must be it or allowed.
        owner = config["discord"].get("owner_id")
        self.assertEqual((owner, auth["allowed_user_ids"], auth["allow_all_users"]), (900042, [900042], False))
        self.assertEqual(str(owner), profile["human_user"])

    def test_no_input_is_posted_once_the_granted_time_is_spent(self):
        for name in ("T1", "L", "T2"):
            acp_delivery(self.root, "r1", name)
        result = self.run_acp(server := AcpServer(READY_DETAIL), budget_until=3.0)
        self.assertEqual((result["status"], result["transmissions"], len(server.delivered)), ("FAIL", 1, 1))
        self.assertIn("budget_exhausted", result["reasons"]["scenario"])

    def test_a_failed_observation_after_t1_was_sent_keeps_its_input_and_evidence_as_fail(self):
        server = AcpServer(READY_DETAIL)
        server.channel_messages = mock.Mock(side_effect=InstanceError("discord unavailable"))
        profile = Path(self.root) / "profile.yaml"
        profile.write_text("name: agy-acp\n")
        with mock.patch.object(scenario, "admit", return_value=self.admitted):
            result = scenario.execute(Path("/b"), "inst", scenario.load_spec(), profiles=("agy-acp",),
                                      rest_factory=lambda *_: server, local=server.local, clock=server.clock,
                                      sleep=server.sleep, run_id="r1", send=server.deliver)
        value = driver.report(result, {"state_dir": Path(self.root), "profile": profile}, "r1")
        sent = imessage_message_id(CHANNEL, "agy-e2e-r1-T1")
        self.assertEqual((value["schema_version"], value["status"], value["transmissions"], len(server.delivered)),
                         (2, "FAIL", 1, 1))
        self.assertEqual((value["instance_id"], value["boot_id"]), ("inst", "n1"))
        self.assertEqual({item["key"]: (item["status"], item["complete"]) for item in value["assertions"]},
                         {"E-66/T1": ("FAIL", True), "E-66/L": ("FAIL", False), "E-66/T2": ("FAIL", False),
                          "E-66/scenario": ("FAIL", False)})
        evidence = read_json(Path(value["evidence_paths"][0]), None)
        self.assertEqual((evidence["inputs"], evidence["transmissions"]), ({"T1": sent}, 1))
        self.assertIn("observation_failed", evidence["reasons"]["T1"])


class AgyRotation(CellFixture):
    """The supervised E-66 tick on fake clocks, a scripted driver and a mocked release health detail."""

    def setUp(self):
        super().setUp()
        (self.root / "driver.py").write_text(FAKE_DRIVER)
        self.reply(REPORT)
        self.runner_path, self.state = self.root / "runner.json", self.root / "runner"
        self.runner = {
            "enabled": True, "state_dir": str(self.state), "cell": "agy-acp", "rotation_interval_s": 43200,
            "core_interval_s": None, "tick_interval_s": 300, "max_run_s": 500,
            "resource": {"guild": "1", "parents": [CHANNEL], "bot_set": [BOT], "scope": "single-parent"},
            "driver": [sys.executable, str(self.root / "driver.py"), str(self.root)],
            "budget": {"agy": {"rolling_requests": 1, "rolling_time_s": 480}},
            "reservation": {"R1": {"agy": {"requests": 1, "time_s": 240}}},
            "required_assertions": {"E-66": E66_KEYS},
            "release_host": {"base_url": "http://127.0.0.1:9", "deploy_lock": str(self.root / "deploy.lock")},
            "agy_cell_config": str(self.config)}
        self.runner_path.write_text(json.dumps(self.runner))
        self.head = HEAD
        observed = mock.patch.object(release_host, "detail",
                                     side_effect=lambda _url: {"release_source": {"deployed_repo_head": self.head}})
        observed.start()
        self.addCleanup(observed.stop)
        self.deploys = mock.Mock(return_value={"status": "PASS", "transmissions": 3})

    def reply(self, value):
        (self.root / "reply.json").write_text(json.dumps(value))

    def tick(self, now):
        with mock.patch("time.time", return_value=now):
            return driver.tick(self.runner_path, now, run_request=self.deploys, clock=lambda: now)

    def calls(self):
        path = self.root / "calls.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def latest(self):
        return read_json(self.state / "summary.json", {})

    def test_due_rolling_budget_and_deploy_deadline_boundaries(self):
        self.assertEqual(self.tick(100)["scheduled"]["status"], "UNEVALUABLE")
        self.assertEqual(len(self.calls()), 1)
        self.assertEqual(self.tick(100 + 43199)["scheduled"]["status"], "NOT_DUE")
        # Due again at the 12h boundary, but the one rolling request stays spent across midnight and a new head.
        self.head = "d" * 40
        for now in (100 + 43200, 86499):
            self.assertEqual(self.tick(now)["scheduled"]["status"], "DEFERRED_BUDGET", now)
        self.assertEqual(len(self.calls()), 1)
        self.assertEqual(self.tick(86500)["scheduled"]["status"], "UNEVALUABLE")
        self.assertEqual(self.calls()[-1]["argv"][-2:], ["--deploy-sha", "d" * 40])
        # The deploy request deadline: exactly at the limit still runs, one second past it has no result.
        for request, submitted in (("deploy-a", 0), ("deploy-b", 10)):
            with mock.patch("time.time", return_value=submitted):
                instance.enqueue(self.config, request, HEAD)
            outcome = self.tick(submitted + instance.NO_RESULT_S + (request == "deploy-b"))["deploy"]
            self.assertEqual(outcome["status"], "PASS" if request == "deploy-a" else "FAIL(FAIL)")
        self.assertEqual(self.deploys.call_count, 1)
        kinds = sorted(row["kind"] for _, row in budget.window(self.state, 86500 + 10))
        self.assertEqual(kinds, ["deploy", "scheduled"])

    def test_completion_at_the_time_limit_is_never_a_functional_pass(self):
        real = runner.time.monotonic
        for elapsed, functional in ((239.999, "PASS"), (240, "UNEVALUABLE")):
            marks = [0.0, elapsed]
            with self.subTest(elapsed=elapsed), mock.patch.object(
                    runner.time, "monotonic", side_effect=lambda: marks.pop(0) if marks else real()):
                self.tick(100 + 86400 * (elapsed == 240))
                row = self.latest()["occurrences"][0]
                self.assertEqual((row["functional_status"], row["timeout"]), (functional, elapsed == 240))

    def cell_up(self, launch=None):
        config = instance.load_config(self.config)
        binary = config["worktree"] / "target/debug/agentdesk"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"bin")
        config["admission"].write_text('{"kind": "admission"}')
        binary.chmod(0o700)
        config["resources"].write_text(json.dumps(dict(postgres_bin=str(binary), initdb_bin=str(binary),
            psql_bin=str(binary), herdr_bin=str(binary), startup_timeout=60, stop_grace=instance.STOP_GRACE_S,
            max_aux=2, pg_pool=4, pg_reserve=1)))

        def up(argv, *, stdout, **kwargs):
            child = mock.Mock(stdin=io.StringIO())
            try:
                spec = manifest.read_json(Path(argv[argv.index("--resources") + 1]))
                manifest.resource_spec(spec, {"PATH": str(binary.parent)})
                if launch:
                    return launch(stdout=stdout, **kwargs)
                child.poll.return_value = None
            except InstanceError as error:
                stdout.write(b'{"status":"HOLD"}\n')
                stdout.write(json.dumps({"status": "REJECTED", "reason": str(error)}).encode() + b"\nexit 2\n")
                child.poll.return_value = 2
            return contextlib.nullcontext(child)

        return config, up

    def test_up_rejection_survives_in_deploy_result_and_e66_occurrence(self):
        config, up = self.cell_up()
        (config["worktree"] / "target/debug/tmux").touch(mode=0o700)
        detail = "resource capacity differs from its declared bound"
        with mock.patch.object(Path, "home", return_value=self.root):
            result = instance.live_run(config, "u1", HEAD, mock.Mock(), popen=up,
                                       clock=mock.Mock(side_effect=(0, instance.LIVE_WAIT_S)))
        self.deploys.return_value = result
        self.reply(driver.report(result, config, "r1"))
        with mock.patch("time.time", return_value=100):
            instance.enqueue(self.config, "deploy-rejected", HEAD)
        self.tick(100)

        deploy = read_json(config["state_dir"] / "results/deploy-rejected.json", {})
        row = self.latest()["occurrences"][0]
        expected = f"up_exited:REJECTED:{detail}"
        self.assertEqual((deploy["reasons"]["instance"], row["reason"]), ([expected], expected))
        self.assertEqual(read_json(Path(row["driver_report_path"]), {})["reason"], expected)
        self.assertEqual((deploy["status"], deploy["transmissions"]), ("FAIL", 0))
        self.assertEqual((row["status"], row["transmissions"], row["request_time"]["requests"]), ("UNEVALUABLE", 0, 0))

    def test_e66_start_deadline_reason_survives_in_the_occurrence(self):
        config, up = self.cell_up()
        scenario_run = mock.Mock()
        with mock.patch.object(Path, "home", return_value=self.root):
            result = instance.live_run(config, "u1", HEAD, scenario_run,
                                       popen=up,
                                       clock=mock.Mock(side_effect=(0, instance.LIVE_WAIT_S)))
        scenario_run.assert_not_called()
        self.reply(driver.report(result, config, "r1"))
        self.tick(100)

        value = self.latest()
        row = value["occurrences"][0]
        self.assertEqual(row["reason"], "not_live_before_deadline")
        self.assertEqual(read_json(Path(row["driver_report_path"]), {})["reason"], row["reason"])
        self.assertEqual((row["transmissions"], row["status"], row["functional_status"]), (0, "UNEVALUABLE", "UNEVALUABLE"))
        self.assertEqual((value["result"], value["reason"]), ("UNEVALUABLE", "MISSING_IDENTITY"))
        self.assertEqual(read_json(self.state / "status.json", {})["agy"]["live_24h"], 0)

    def test_acp_cell_runs_e66_alone_and_publishes_functional_evidence_apart_from_usage(self):
        stop = {"key": "E-66/stop_command", "complete": True, "status": "PASS"}
        self.reply({**REPORT, "transmissions": 6, "assertions": [*REPORT["assertions"], stop]})
        self.tick(100)
        call = self.calls()[0]
        self.assertEqual(call["argv"][:4], ["--scenario", "E-66", "--cell", "agy-acp"])
        self.assertEqual(json.loads(call["lease"])["key"], channel_lock.resource_key(self.runner["resource"]))
        value = self.latest()
        row = value["occurrences"][0]
        self.assertEqual((row["functional_status"], row["transmissions"], row["request_time"]["requests"]), ("PASS", 6, 1))
        self.assertEqual((value["usage_complete"], value["result"], value["instance_id"]), (False, "UNEVALUABLE", "i1"))
        agy = read_json(self.state / "status.json", {})["agy"]
        self.assertEqual((agy["live_24h"], agy["functional_24h"], agy["attempts_24h"]), (1, {"PASS": 1}, {"scheduled": 1}))
        lines = summary.format_lines(publication.view(self.runner | {"state_dir": self.state, "head": HEAD}, head=HEAD, now=200))
        self.assertTrue(lines[-1].startswith("E2E_AGY head=" + HEAD + " live_24h=1 reason=none"))
        # An empty 24h window for the head is surfaced, not passed.
        self.assertEqual(summary.agy_evidence([value], [], HEAD, 100 + 86400)["reason"], "NO_LIVE_E66_24H")
        # Zero input, another head or an incomplete assertion set never yields a functional PASS.
        for index, bad in enumerate(({**REPORT, "transmissions": 0}, {**REPORT, "head": "e" * 40},
                                     {**REPORT, "assertions": REPORT["assertions"][:3]})):
            self.reply(bad)
            self.runner["budget"]["agy"]["rolling_requests"] = 9
            self.runner_path.write_text(json.dumps(self.runner))
            self.tick(100 + 43200 * (index + 1))
            self.assertEqual(self.latest()["occurrences"][0]["functional_status"], "UNEVALUABLE", index)
        self.reply({**REPORT, "status": "FAIL", "assertions": [*REPORT["assertions"], {**stop, "status": "FAIL"}]})
        self.tick(100 + 43200 * 4)
        self.assertEqual(self.latest()["occurrences"][0]["functional_status"], "FAIL")

    def test_single_input_holder_and_fail_closed_idle_after_a_holder_dies(self):
        single = self.runner["resource"]
        with channel_lock.acquire(self.state, single), self.assertRaises(channel_lock.LeaseBusy):
            channel_lock.acquire(self.state, single)
        with self.assertRaises(channel_lock.LeaseError):
            channel_lock.resource_key({k: v for k, v in single.items() if k != "scope"})
        ensure = mock.Mock(side_effect=InstanceError("stop here"))
        run = lambda idle: driver.run(self.config, HEAD, "r1", "agy-acp", idle=idle, ensure=ensure,  # noqa: E731
                                      inherited=lambda: None)
        config = instance.load_config(self.config)
        # While one run holds the cell input lock, deploy, scheduled and HTTP paths all send nothing.
        with instance.input_authority(config["state_dir"], lambda: True):
            self.assertEqual(run(lambda _config: True)["status"], "DEFERRED_BUSY")
            instance.enqueue(self.config, "deploy-1", HEAD)
            self.assertEqual(instance.drain(config, self.deploys)["status"], "DEFERRED_BUSY")
        ensure.assert_not_called()
        self.deploys.assert_not_called()
        # A holder killed mid-run leaves its owner mark; the next holder sends nothing until idle is confirmed.
        self.kill_holder(config["state_dir"])
        self.assertEqual(run(lambda _config: False), {"schema_version": 2, "status": "DEFERRED_BUSY", "reason": "CELL_NOT_IDLE",
                                              "transmissions": 0})
        self.assertEqual(instance.drain(config, self.deploys, idle=lambda _config: False)["status"], "DEFERRED_NOT_IDLE")
        ensure.assert_not_called()
        self.assertEqual(run(lambda _config: True)["reason"], "INSTANCE_UNAVAILABLE")
        ensure.assert_called_once()
        self.assertFalse((config["state_dir"] / "input.owner").exists())
        # The idle check itself is fail-closed on the instance pool lease a surviving `up` would still hold.
        pool, uuid = self.root / "instances", "00000000-0000-4000-8000-000000000001"
        pool.mkdir(mode=0o700)
        write_json(config["state_dir"] / "instance.json", {"instance_id": uuid})
        with pool_lease.acquire(pool / uuid, uuid):
            self.assertFalse(instance.pool_idle(config, pool))
        self.assertTrue(instance.pool_idle(config, pool))

    def test_runner_keeps_the_due_and_frees_the_request_when_the_driver_sent_nothing(self):
        self.reply({"schema_version": 2, "status": "DEFERRED_BUSY", "transmissions": 0})
        self.assertEqual(self.tick(100)["scheduled"]["status"], "DEFERRED_BUSY")
        self.reply(REPORT)
        self.assertEqual(self.tick(400)["scheduled"]["status"], "UNEVALUABLE")
        self.assertEqual(self.latest()["occurrences"][0]["functional_status"], "PASS")
        # A held deploy lock: neither the deploy drain nor the independent E-66 sends.
        self.runner["budget"]["agy"]["rolling_requests"] = 9
        self.runner_path.write_text(json.dumps(self.runner))
        instance.enqueue(self.config, "deploy-1", HEAD)
        with open(self.root / "deploy.lock", "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            held = self.tick(400 + 43200)
        self.assertEqual((held["deploy"]["status"], held["scheduled"]["status"]), ("DEFERRED_DEPLOY", "DEFERRED_DEPLOY"))
        self.assertEqual((len(self.calls()), self.deploys.call_count), (2, 0))
        self.assertEqual(self.tick(400 + 43200)["deploy"]["status"], "PASS")

    def unified(self, **runner_changes):
        """The one agy config file: cell keys plus the rotation settings under `runner`."""
        cell = json.loads(self.config.read_text())
        keep = ("cell", "rotation_interval_s", "core_interval_s", "tick_interval_s", "max_run_s", "resource", "driver",
                "budget", "reservation", "required_assertions")
        cell["runner"] = {**{key: self.runner[key] for key in keep}, "release_host": {"base_url": "http://127.0.0.1:9"},
                          **runner_changes}
        self.config.write_text(json.dumps(cell))
        return self.config

    def test_one_config_feeds_the_deploy_hook_queue_its_tick_job_and_the_tick(self):
        done = DeployRequests.hook(self, self.unified(), launchctl_print_rc=1)
        self.assertIn('"status": "SUBMITTED"', done.stdout)
        plist = (self.root / "Library/LaunchAgents/com.agentdesk.e2e-continuous-agy.plist").read_text()
        self.assertIn(f"<string>{self.config}</string>", plist)
        paths = plistlib.loads(plist.encode())["EnvironmentVariables"]["PATH"].split(":")
        self.assertEqual(paths[0], f"{self.root}/.cargo/bin")
        self.assertIn(str(self.root / "bin"), paths)
        self.assertIn("bootstrap", (self.root / "launchctl.log").read_text())
        ticked = driver.tick(self.config, 100, run_request=self.deploys, clock=lambda: 100)
        self.assertEqual((ticked["deploy"]["status"], ticked["scheduled"]["status"]), ("PASS", "UNEVALUABLE"))
        self.assertEqual(self.calls()[0]["argv"][:4], ["--scenario", "E-66", "--cell", "agy-acp"])
        self.assertTrue((self.root / "state/runner/summary.json").is_file())

    def test_preparation_and_start_up_spend_the_granted_time_before_any_input(self):
        (self.root / "profile").write_text('{"name": "agy-acp"}')
        clock, granted = [1000.0], {}

        def ensure(*_args):
            clock[0] += 200  # Building or checking the instance for this head.
            return "u1"

        def live(_config, uuid, _head, scenario_run):
            clock[0] += 100  # `up` until the verified run is live.
            return scenario_run(uuid)

        def execute(_base, _uuid, _spec, profiles, budget_until, **_older):
            granted["until"] = budget_until
            server = AcpServer(READY_DETAIL)
            server.now = clock[0]
            admitted = Admission({**MANIFEST, "root": str(self.root), "profile": {**MANIFEST["profile"], "name": "agy-acp"}},
                                 ADMITTED.run, ADMITTED.observed)
            result = scenario.run_e65(admitted, server, scenario.load_spec(), local=server.local, clock=server.clock,
                                      sleep=server.sleep, run_id="r1", acp={"agent": "antigravity", "author": "42"},
                                      send=server.deliver, budget_until=budget_until)
            granted["delivered"] = server.delivered
            return result

        result = driver.run(self.config, HEAD, "r1", "agy-acp", idle=lambda _c: True, ensure=ensure, live=live,
                            execute=execute, inherited=lambda: None, budget_s=240, clock=lambda: clock[0])
        self.assertEqual((granted["until"], granted["delivered"], result["transmissions"]), (1240.0, [], 0))

    def test_e66_reserves_and_schedules_from_its_own_start_after_a_slow_deploy_drain(self):
        self.runner["budget"]["agy"]["rolling_requests"] = 2
        self.runner_path.write_text(json.dumps(self.runner))
        instance.enqueue(self.config, "deploy-1", HEAD)
        times = iter([100, 700])  # The deploy E-65 took ten minutes.
        with mock.patch("time.time", return_value=700):
            driver.tick(self.runner_path, run_request=self.deploys, clock=lambda: next(times))
        self.assertEqual(runner.plan.cursor(self.state)["last_scheduled_at"], 700)
        self.assertEqual([row["at"] for _, row in budget.window(self.state, 700) if row["kind"] == "scheduled"], [700])

    def test_concurrent_rolling_ledger_writers_keep_every_row(self):
        write, main = budget.write_json, threading.current_thread()
        other = threading.Thread(target=budget.tally, args=(self.state, "deploy:x", "deploy", {"agy": {"requests": 1}}, 100))

        def interleaved(path, value):
            # The other writer runs between this writer's read and its write.
            if threading.current_thread() is main and not other.is_alive() and other.ident is None:
                other.start()
                other.join(timeout=0.5)
            write(path, value)

        with mock.patch.object(budget, "write_json", interleaved):
            self.assertIsNone(budget.reserve(self.state, self.runner["budget"], {"agy": {"requests": 1, "time_s": 1}},
                                             "run-a", 100))
            other.join()
        self.assertEqual(sorted(run for run, _ in budget.window(self.state, 100)), ["deploy:x", "run-a"])

    def test_a_supervisor_killed_after_its_driver_sent_spends_that_due(self):
        self.runner["budget"]["agy"]["rolling_requests"] = 9
        self.runner_path.write_text(json.dumps(self.runner))
        self.reply({**REPORT, "kill_parent": True})
        crashed = subprocess.run([sys.executable, "-m", "scripts.e2e.continuous", "--config", str(self.runner_path), "tick"],
                                 cwd=REPO, capture_output=True, timeout=60)
        self.assertEqual(crashed.returncode, -signal.SIGKILL, crashed.stderr)
        running = [read_json(path, {}) for path in (self.state / "runs").glob("*.json")]
        self.assertEqual([row["result"] for row in running], ["RUNNING"])
        self.reply(REPORT)
        later = running[0]["started_at"] + 60
        self.assertEqual(self.tick(later)["scheduled"]["status"], "NOT_DUE")
        self.assertEqual(len(self.calls()), 1)
        self.assertEqual(read_json(self.state / "runs" / f"{running[0]['run_id']}.json", {})["result"], "ABANDONED")

    def test_manual_run_takes_the_deploy_and_input_locks(self):
        execute = mock.Mock(return_value={"status": "PASS"})
        argv = ["run", "--config", str(self.config), "--instance", "00000000-0000-4000-8000-000000000001"]

        def manual():
            out = io.StringIO()
            with mock.patch.object(scenario, "execute", execute), contextlib.redirect_stdout(out):
                cell_cli.main(argv)
            return json.loads(out.getvalue())["status"]

        config = instance.load_config(self.config)
        with instance.input_authority(config["state_dir"], lambda: True):
            self.assertEqual(manual(), "DEFERRED_BUSY")
        with open(self.root / "deploy.lock", "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertEqual(manual(), "DEFERRED_DEPLOY")
        execute.assert_not_called()
        self.assertEqual(manual(), "PASS")

    def test_up_refused_for_a_busy_pool_stays_a_zero_input_deferral(self):
        binary = self.root / "worktree/target/debug/agentdesk"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"bin")
        (self.root / "admission").write_text('{"kind": "admission"}')
        busy = "import json, sys; sys.stdin.readline(); print(json.dumps({'status': 'DEFERRED_BUSY', 'live_ready': False})); sys.exit(5)"
        scenario_run = mock.Mock()
        result = instance.live_run(instance.load_config(self.config), "u1", HEAD, scenario_run,
                                   popen=lambda _argv, **kw: subprocess.Popen([sys.executable, "-c", busy], **kw),
                                   sleep=lambda _s: threading.Event().wait(0.05))
        self.assertEqual(result, {"status": "DEFERRED_BUSY", "transmissions": 0})
        scenario_run.assert_not_called()
        self.assertEqual(driver.report(result, instance.load_config(self.config), "r1")["status"], "DEFERRED_BUSY")

    def test_an_expired_request_closes_even_while_a_dead_holder_is_unconfirmed(self):
        with mock.patch("time.time", return_value=0):
            instance.enqueue(self.config, "deploy-1", HEAD)
        config = instance.load_config(self.config)
        self.kill_holder(config["state_dir"])
        outcome = instance.drain(config, self.deploys, now=instance.NO_RESULT_S + 1, idle=lambda _c: False)
        self.assertEqual(outcome["status"], "FAIL(FAIL)")
        self.deploys.assert_not_called()
        self.assertEqual(read_json(self.root / "state/requests.json", {}), {"deploy-1": "FAIL(FAIL)"})

    def test_a_live_record_left_by_an_earlier_run_is_not_this_runs_start(self):
        record = self.root / ".adk/dev/instances/u1/runtime/instance-run.json"
        # What `up` leaves after a clean stop: verified, no longer live, the old nonce.
        write_json(record, {"verified": True, "live_ready": False, "nonce": "old", "pid": 4242})
        child = ("import json, sys, time; sys.stdin.readline(); mode, path = sys.argv[1], sys.argv[2]\n"
                 "if mode == 'busy':\n print(json.dumps({'status': 'DEFERRED_BUSY'})); sys.exit(5)\n"
                 "with open(path, 'w') as out:\n"
                 " json.dump({'verified': True, 'live_ready': True, 'nonce': 'new', 'pid': 7}, out)\n"
                 "time.sleep(30)")
        def launch(**kwargs):
            return subprocess.Popen([sys.executable, "-c", child, mode, str(record)], **kwargs)

        config, up = self.cell_up(launch)
        for mode, expected in (("busy", {"status": "DEFERRED_BUSY", "transmissions": 0}), ("live", {"status": "PASS"})):
            scenario_run = mock.Mock(return_value={"status": "PASS"})
            with self.subTest(mode=mode), mock.patch.object(Path, "home", return_value=self.root):
                result = instance.live_run(config, "u1", HEAD, scenario_run, sleep=lambda _s: threading.Event().wait(0.05),
                                           popen=up)
                self.assertEqual(result, expected)
                self.assertEqual(scenario_run.call_count, mode == "live")

    def test_a_profile_switch_on_the_same_head_prepares_a_new_instance(self):
        replies = {"rev-parse": HEAD + "\n", "status": "", "prepare": '{"instance_id": "u1"}',
                   "validate": '{"status": "DECLARATION_VALID"}'}
        calls = []

        def execute(argv, timeout, env=None, cwd=None):
            calls.append(argv)
            if "down" in map(str, argv) and refuse_down:
                raise InstanceError("instance command failed: down")
            return next((value for key, value in replies.items() if key in map(str, argv)), "")

        config, refuse_down = instance.load_config(self.config), True
        instance.ensure(config, HEAD, execute=execute, pipe=lambda *a: None)
        (self.root / "profile").write_text('{"name": "agy-acp"}')
        replies["prepare"] = '{"instance_id": "u2"}'
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            self.assertEqual(instance.ensure(config, HEAD, execute=execute, pipe=lambda *a: None), "u2")
        self.assertEqual(sum("prepare" in map(str, call) for call in calls), 2)
        # Category 1: a failed teardown of the previous root stays visible instead of being swallowed.
        self.assertIn("u1", stderr.getvalue())
        stale = [{"instance_id": "u1", "reason": "InstanceError: instance command failed: down"}]
        self.assertEqual(read_json(self.root / "state/instance.json", {})["stale_instances"], stale)
        (self.root / "profile").write_text('{"name": "agy-headless"}')
        replies["prepare"], refuse_down = '{"instance_id": "u3"}', False
        instance.ensure(config, HEAD, execute=execute, pipe=lambda *a: None)
        self.assertEqual(read_json(self.root / "state/instance.json", {})["stale_instances"], stale)

    def test_inspect_expires_the_live_count_of_a_stopped_supervisor(self):
        self.tick(100)

        def inspect(now):
            out = io.StringIO()
            with mock.patch("time.time", return_value=now), contextlib.redirect_stdout(out):
                continuous_cli.main(["--config", str(self.runner_path), "inspect", "--head", HEAD])
            return out.getvalue().splitlines()[-1]

        self.assertIn("live_24h=1 reason=none functional=PASS:1 attempts=scheduled:1", inspect(200))
        self.assertIn("live_24h=0 reason=NO_LIVE_E66_24H functional=none attempts=none", inspect(100 + 86401))
        with mock.patch.object(sys, "argv", sys.argv):
            out = io.StringIO()
            with mock.patch("time.time", return_value=200), contextlib.redirect_stdout(out):
                continuous_cli.main(["--config", str(self.runner_path), "inspect", "--head", "e" * 40])
        self.assertIn("live_24h=0 reason=STALE_HEAD functional=none attempts=none", out.getvalue())
        # A heartbeat while a deploy holds its lock has no observed head; it keeps the last result's head.
        with open(self.root / "deploy.lock", "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.tick(300)
        self.assertEqual(read_json(self.state / "status.json", {})["agy"]["head"], HEAD)

    def test_state_written_before_agy_cells_still_reads(self):
        pair = {"guild": "1", "parents": ["30", "20"], "bot_set": ["4"]}
        self.assertEqual(channel_lock.resource_key(pair),
                         hashlib.sha256(json.dumps(["1", ["20", "30"], ["4"]]).encode()).hexdigest()[:32])
        # A cursor, daily ledger and summary without agy keys keep their meaning beside the rolling ledger.
        write_json(self.state / "cursor.json", {"index": 3, "last_scheduled_at": 100})
        write_json(self.state / "budget" / f"{budget.day(100)}.json", {"old": {"claude": {"turns": 1, "tokens": 1, "time_s": 1}}})
        self.assertEqual(self.tick(100 + 43199)["scheduled"]["status"], "NOT_DUE")
        self.tick(100 + 43200)
        self.assertEqual(runner.plan.cursor(self.state), {"index": 4, "last_scheduled_at": 100 + 43200})
        limits = {"claude": {"daily_turns": 2, "daily_tokens": 2, "daily_time_s": 2}}
        need = {"claude": {"turns": 1, "tokens": 1, "time_s": 1}}
        self.assertIsNone(budget.reserve(self.state, limits, need, "new", 100))
        self.assertIn("daily turns budget exhausted", budget.reserve(self.state, limits, need, "third", 100))
        old = {"schema_version": 1, "enabled": True, "heartbeat_at": 100, "tick_interval_s": 60}
        self.assertEqual(len(summary.format_lines(summary.consume(None, old, head=HEAD, now=100))), 2)


if __name__ == "__main__":
    unittest.main()
