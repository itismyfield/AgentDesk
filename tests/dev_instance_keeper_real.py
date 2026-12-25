"""Explicit real-resource caller acceptance; only synthetic Gateway credentials."""

import contextlib
import hashlib
import json
import os
from pathlib import Path
import socket
import shutil
import signal
import subprocess
import sys
import time
import unittest
import uuid
from urllib.parse import unquote, urlsplit

from scripts import release_source
from scripts.dev_instance import keeper, lease
from scripts.dev_instance.files import InstanceError
from scripts.dev_instance.manifest import prepare
from tests.test_dev_instance import profile
from tests.test_dev_instance_lifecycle import ResourceFixture

REPO = Path(__file__).resolve().parents[1]


def queue_fixture(runtime, bindings=False):
    provider = runtime / "discord_pending_queue/claude"
    token = provider / "private-token"
    token.mkdir(parents=True)
    empty = dict(version=2, items=[], retained_inputs=[], terminal_identities=[])
    item = dict(author_id=111222333, message_id=111222444, source_message_ids=[111222444, 111222555],
                channel_id=7, override_channel_id=7, queued_generation=5, text="private-text",
                source_message_queued_generations=[dict(message_id=111222444, queued_generation=5)],
                source_text_segments=[dict(message_id=111222555, text="private-segment")])
    metadata = dict(human_input=dict(origin_id="private-accepted", owner_id=111222333),
                    delegation_receipt_ref="dlg:ref:" + "a"*64, host="secret_host", kind="secret_kind")
    bind = dict(receipt="private-receipt", at=dict(kind="queued", index=0, item="digest"),
                context=dict(original=metadata, execution=dict(metadata=metadata, owner_id=111222333)))
    owed = dict(message_id=111222555, origins=["private-owed"], outcome="cancelled", at_ms=1)
    snapshot = dict(empty, items=[item], admission_binds=[bind])
    if bindings:
        target = dict(host="herdr", owner="private-owner", root="/private-root", execution_nonce="private-exec")
        selected = dict(target=target, provider="claude", session_id="private-session", transcript="/private-log",
                        file=[777888111, 777888222], offset=16, binding_watermark="private-watermark")
        pin = dict(binding_seq=1, session_id="private-session", transcript="/private-log", file=selected["file"],
                   offset=16, owner_root="/private-owner", secret_extra=777888333)
        episode = dict(user_message_id=item["message_id"], turn_nonce="private-turn", generation=5, secret_extra=777888333)
        identity = dict(primary=item["message_id"], queued_generation=5, sources=item["source_message_queued_generations"])
        attempt = dict(provider="claude", nonce="private-attempt", target=target, source=dict(kind="pre_source",
                       expected_session_id="private-session", expected_transcript="/private-log"))
        ticket = dict(channel_id=7, key=dict(identity=identity, attempt=attempt), owning_episode=episode,
                      source=None, secret_extra=777888333)
        snapshot["source_bindings"] = [
            dict(ticket=ticket, pin=pin, selected=selected),
            dict(ticket=dict(ticket, key=dict(identity=identity, attempt=dict(attempt, nonce="private-other"))),
                 pin=dict(pin, file=None), selected=None)]
        snapshot["unfinished_handoff"] = dict(id="private-id", logical="private-logical", session_key="private-key",
                                              original=identity, pin=dict(secret_pin=777888333), ended=False,
                                              failures=0, notice_acked=False)
    (token / "7.json").write_text(json.dumps(snapshot))
    (provider / "7.json").write_text(json.dumps(dict(empty, owed_drop_receipts=[owed])))


def install_history_fixture():
    from scripts.dev_instance import state_copy
    root, stage = map(Path, sys.argv[1:])
    queue_fixture(stage / "runtime")
    files = stage / "files"
    files.mkdir()
    state_copy._copy_runtime(stage / "runtime", files / "runtime", time.monotonic()+30, set())
    with state_copy._install_runtime(root, files):
        print(json.dumps(dict(sessions=[state_copy.alias(f"private-session-{i}") for i in range(5)])))


def import_activation_fixture():
    from scripts.dev_instance import state_copy
    url = urlsplit(os.environ["FIXTURE_SOURCE"])
    stage = Path(sys.argv[1])
    source = dict(host=url.hostname, role=unquote(url.username), port=url.port,
                  database=url.path.lstrip("/"), local_instance="gateway")
    if url.password:
        password = stage / "pass"
        password.write_text("*:*:*:*:" + unquote(url.password) + "\n")
        password.chmod(0o600)
        source["passfile"] = str(password)
    target = dict(host=str(stage), role="postgres", port=25432, database="postgres")
    state_copy._copy_tables(source, target, str(stage / "data"), stage, contextlib.nullcontext, time.monotonic()+30, set())
    print(json.dumps([[state_copy.channel_alias(channel), state_copy.alias("gateway")] for channel in ("7", "8")]))


class RealKeeperTests(ResourceFixture):
    def setUp(self):
        super().setUp()
        for _ in range(64):
            self.home = Path("/private/tmp" if sys.platform == "darwin" else "/tmp") / ("k" + uuid.uuid4().hex[:4])
            try:
                self.home.mkdir(mode=0o700)
                break
            except FileExistsError:
                continue
        else:
            self.fail("no fresh private HOME available")
        self.addCleanup(shutil.rmtree, self.home)
        self.base = self.home / ".adk/dev/instances"
        self.base.mkdir(mode=0o700, parents=True)
        self.manifest = prepare(self.base, self.instance_id, self.worktree, profile(), {})
        self.root = Path(self.manifest["root"])
        os.utime(self.root / "herdr-home/.config/herdr/config.toml", (time.time()-3, time.time()-3))
        for field in ("postgres_bin", "initdb_bin", "psql_bin", "herdr_bin"):
            value = os.environ.get("ADK_TEST_" + field.upper())
            self.assertIsNotNone(value, "explicit private-resource binary required: " + field)
            self.spec[field] = str(Path(value))
        self.kinds = ["postgres"] + (["tmux"] if shutil.which("tmux", path="/usr/bin:/bin") else []) + ["herdr"]
        self.binary = self.worktree / "target/debug/agentdesk"
        self.binary.parent.mkdir(parents=True)
        (self.worktree / ".git/info/exclude").write_text("target/\n")
        self.binary.write_text(f'''#!{sys.executable}
import json,os,time
from pathlib import Path
root=Path(os.environ["AGENTDESK_ROOT_DIR"])
w=json.loads(os.environ["AGENTDESK_TEST_LEASE"])
m=os.fstat(w["fd"])
(root/"child-capture.json").write_text(json.dumps({{"pid":os.getpid(),"env":dict(os.environ),"lease_inode":m.st_ino}}))
end=time.monotonic()+60
while not (root/"cooperative-stop").exists() and time.monotonic()<end: time.sleep(.01)
(root/"child-exit.json").write_text(json.dumps({{"pid":os.getpid(),"exited_cooperatively":True}}))
''')
        self.binary.chmod(0o700)
        self.digest = hashlib.sha256(self.binary.read_bytes()).hexdigest()
        self.specpath = self.scratch / "resource-spec.json"
        self.wrapper = None
        self.addCleanup(self.finish_fixture)

    def wait_for(self, check, label, timeout=25):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            try:
                value = check()
                if value:
                    return value
            except (OSError, ValueError, KeyError):
                pass
            time.sleep(.02)
        self.fail("deadline waiting for " + label)

    def record(self):
        return json.loads((self.root / keeper.OWNER_FILE).read_text())

    def run_wrapper(self):
        self.specpath.write_text(json.dumps(self.spec))
        environment = {"PATH": "/usr/bin:/bin", "HOME": str(self.home),
                       "LC_ALL": "C", "DISCORD_TOKEN": "SYNTHETIC_NEVER_FORWARD"}
        self.wrapper = subprocess.Popen([sys.executable, "-E", "-s", "-m", "scripts.dev_instance",
            "up", "--instance", self.instance_id, "--head", self.manifest["head"],
            "--binary-sha256", self.digest, "--wall-timeout", "50", "--stop-grace", "5",
            "--resources", str(self.specpath)], cwd=str(REPO), env=environment,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        return self.wrapper

    def ready(self):
        record = self.wait_for(lambda: self.record() if self.record()["state"] == "RUNNING" else None,
                               "actual keeper RUNNING")
        capture = self.wait_for(lambda: json.loads((self.root / "child-capture.json").read_text()), "Gateway capture")
        self.assertFalse(record["live_ready"])
        self.assertFalse(record["known_resources_closed"])
        self.assertEqual([item["kind"] for item in record["resources"]], self.kinds)
        self.assertNotIn("SYNTHETIC_NEVER_FORWARD", json.dumps(capture))
        with self.assertRaises(lease.LeaseBusy):
            lease.acquire(self.root, self.instance_id, self.manifest["profile"]["channels"])
        return record, capture

    def finish_fixture(self):
        if self.root.exists():
            (self.root / "cooperative-stop").write_text("cooperative fixture exit\n")
        if self.wrapper is not None:
            try:
                self.wrapper.communicate(timeout=15)
            except subprocess.TimeoutExpired:
                self.wrapper.kill()  # Only this fixture's original wrapper handle.
                self.wrapper.communicate(timeout=10)
        # A lost Gateway handle exits cooperatively; never signal its receipt PID.
        if (self.root / "child-capture.json").exists():
            self.wait_for(lambda: self._lease_free(), "last Gateway holder close", timeout=10)
        if (self.root / keeper.OWNER_FILE).exists():
            self.wait_for(lambda: self.record().get("known_resources_closed"), "owned resource exit", timeout=15)

    def _lease_free(self):
        try:
            with lease.acquire(self.root, self.instance_id, self.manifest["profile"]["channels"]):
                return True
        except lease.LeaseBusy:
            return False

    def report(self, scenario, result):
        print("KEEPER_ACTUAL " + json.dumps({"scenario": scenario, "result": result}, sort_keys=True), flush=True)

    def measurement_source(self, rows, *, bindings=False):
        source = self.scratch / "private-source"
        source.mkdir(mode=0o700)
        binary = REPO / "target/debug/agentdesk"
        env = dict(HOME=str(source), PATH=os.defpath, LC_ALL="C", AGENTDESK_ROOT_DIR=str(source),
                   AGENTDESK_CONFIG=str(source / "source.json"))
        data = source / "db"
        subprocess.run([self.spec["initdb_bin"], "-D", data, "-U", "postgres", "-A", "trust",
                        "--no-locale", "-E", "UTF8"], check=True, env=env, stdout=subprocess.DEVNULL)
        ctl = [Path(self.spec["postgres_bin"]).with_name("pg_ctl"), "-D", data, "-w", "-t", "10"]
        subprocess.run([*ctl, "-l", source / "pg.log", "-o", f"-h '' -k {source} -p 25431", "start"],
                       check=True, env=env, stdout=subprocess.DEVNULL)
        self.addCleanup(subprocess.run, [*ctl, "-m", "fast", "stop"], env=env, check=True, stdout=subprocess.DEVNULL)
        connection = dict(host=str(source), port=25431, database="postgres", role="postgres")
        config = dict(server={}, data=dict(dir=str(source / "data")),
                      database=dict(enabled=True, host=str(source), port=25431, user="postgres", dbname="postgres"))
        Path(env["AGENTDESK_CONFIG"]).write_text(json.dumps(config))
        subprocess.run([binary, "release-migrate-postgres"], cwd=source, env=env, check=True, stdout=subprocess.DEVNULL)
        subprocess.run([self.spec["psql_bin"], "-Xqw", "-v", "ON_ERROR_STOP=1", "-h", source,
                        "-p", "25431", "-U", "postgres", "-d", "postgres"], text=True, env=env, check=True, input="""
            INSERT INTO intake_session_owners(provider, raw_channel_id, owner_instance_id, generation)
              VALUES ('claude','7','gateway',4);
            INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,
                request_owner_id,user_text,turn_kind,agent_id,provider,status)
              VALUES ('gateway','hub','7','11','user','private-body','standard','agent','claude','pending');
            INSERT INTO sessions(session_key,channel_id,provider,status,instance_id)
              VALUES ('private-key','7','claude','idle','remote');
            INSERT INTO message_outbox(target,content,source,status)
              VALUES ('channel:7','private-body','headless_turn','processing');
        """)
        runtime = source / "runtime"
        queue_fixture(runtime, bindings)
        frame = dict(author="private-author", hash="hash", body_hash="body", class_hash="class",
                     header="private-header", screen_prefix="private-prefix")
        passive = []
        for i in range(rows):
            nonce = f"private-{i}"
            owner = "private-session"
            attempt = dict(nonce=nonce, provider="claude", target=dict(owner=owner), source=dict(kind="pre_source"))
            registration = dict(namespace="private-space", frame=frame, key=dict(attempt=attempt))
            receipt = dict(row=nonce, start=0, prompt_hash="hash") if i % 4 == 1 else None
            append = dict(frame_bytes=42, separator=False, target_turn=nonce, incarnation={},
                          admission="admitted", receipt=receipt)
            entry = dict(frame, id=nonce, provider="codex", session=owner, file=[1, 2], offset=0,
                         path="/private-transcript", append=append, events=[dict(key=nonce, kind="receipt")])
            passive.append(dict(state="retained", registration=None if i % 2 else registration,
                                entry=entry if i % 2 else None))
        (runtime / "injected_frames.json").write_text(json.dumps(dict(version=2, live=[], planned=[], passive=passive)))
        return dict(connection, runtime=str(runtime), local_instance="gateway", provider="claude", channel="7",
                    generation=4, sessions=["private-session"],
                    origins=["private-accepted", "private-owed", "missing", "dlg:ref:" + "a"*64])

    def measure(self, source, *, failure=None, cache="cold", scenario="activation-history-queue", before=None,
                interrupt_ack=None, inspect_queue=False):
        self.instance_id = str(uuid.uuid4())
        invalid_build = failure in ("unproven", "stale", "seal")
        tree = self.worktree if invalid_build else REPO
        self.manifest = prepare(self.base, self.instance_id, tree, profile(), {})
        self.root = Path(self.manifest["root"])
        os.utime(self.root / "herdr-home/.config/herdr/config.toml", (time.time()-3, time.time()-3))
        binary = tree / "target/debug/agentdesk"
        capture = self.scratch / self.instance_id
        if invalid_build:
            built = REPO / "target/debug/agentdesk"
            shutil.copy2(built, binary)
            if failure == "stale":
                shutil.copy2(release_source.sidecar(built), release_source.sidecar(binary))
            if failure == "seal":
                release_source.write(release_source.sidecar(binary),
                                     release_source.record(binary, self.manifest["head"], "agentdesk"))
        elif failure:
            fault = self.scratch / "fault"
            fault.write_text(f'''#!{sys.executable}
import json,os,sys,signal,socket,uuid
from pathlib import Path
with open({str(capture)!r},"a") as log: print(json.dumps([os.getpid(),*sys.argv[1:]]),file=log)
if sys.argv[1:]==["release-migrate-postgres"]:
    if {failure!r}=="foreign":
        marker=next(Path(os.environ["AGENTDESK_ROOT_DIR"]).parent.glob(".resources*.owner"))
        marker.rename(marker.with_suffix(".original"))
        marker.write_text("foreign")
        sys.exit(17)
    if {failure!r}=="migration":
        root=os.environ["AGENTDESK_ROOT_DIR"]
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(2)
            client.connect(str(Path(root)/"runtime/keeper.sock"))
            client.sendall((json.dumps(dict(root=root,nonce=str(uuid.uuid4()),action="down"))+chr(10)).encode())
            with open({str(capture)!r}+".nonce","w") as log:
                log.write(json.loads(client.makefile().readline())["state"])
        sys.exit(17)
    os.execv({str(REPO / "target/debug/agentdesk")!r},sys.argv)
if {failure!r}=="probe":
    queue=Path(os.environ["AGENTDESK_ROOT_DIR"])/"runtime/discord_pending_queue/claude"
    with open({str(capture)!r}+".queue","w") as log:
        json.dump([json.loads(p.read_text()) for p in queue.rglob("*.json")],log)
if {failure!r}=="timeout": signal.pause()
sys.exit(18)
''')
            fault.chmod(0o700)
        with binary.open("rb") as artifact:
            digest = hashlib.file_digest(artifact, "sha256").hexdigest()
        request = self.scratch / "request.json"
        request.write_text(json.dumps(source))
        spec = dict(self.spec, startup_timeout=6)
        if failure == "cancel":
            interrupt = self.scratch / "interrupt-psql"
            interrupt.write_text(f'''#!{sys.executable}
import os,signal,sys
if "default_transaction_read_only=on" in os.environ.get("PGOPTIONS",""):
    os.kill(os.getppid(),signal.SIGINT)
    sys.exit(1)
os.execv({spec["psql_bin"]!r},sys.argv)
''')
            interrupt.chmod(0o700)
            spec["psql_bin"] = str(interrupt)
        self.specpath.write_text(json.dumps(spec))
        args = [sys.executable, "-E", "-s", "-m", "scripts.dev_instance", "measure",
                "--instance", self.instance_id, "--head", self.manifest["head"], "--binary-sha256", digest,
                "--wall-timeout", "10" if failure == "timeout" else "50", "--stop-grace", "5",
                "--resources", str(self.specpath), "--source", str(request), "--scenario", scenario,
                "--cache", cache, "--key", "i9064"]
        if before is not None:
            baseline = self.scratch / "baseline.json"
            baseline.write_text(json.dumps(before))
            args.extend(["--before", str(baseline)])
        if failure and not invalid_build:
            args[3:5] = ["-c", f"""
import functools, subprocess
from scripts.dev_instance import __main__ as cli
def spawn(command, **options):
    options["executable"] = {str(fault)!r}
    return subprocess.Popen(command, **options)
cli.supervise = functools.partial(cli.supervise, spawn=spawn)
raise SystemExit(cli.main())
"""]
        elif interrupt_ack or inspect_queue:
            args[3:5] = ["-c", f"""
from scripts.dev_instance import keeper
from scripts.dev_instance.__main__ import main
import json, os
from pathlib import Path
send = keeper.send
def barrier(channel, message):
    if "probe_exit" not in message:
        return send(channel, message)
    if {bool(interrupt_ack)}:
        os.kill(os.getpid(), {int(interrupt_ack or 0)})
    else:
        queue = Path({str(self.root)!r}) / "runtime/discord_pending_queue/claude"
        Path({str(capture)!r}).write_text(next(queue.glob("*/*.json")).read_text())
    send(channel, message)
    with open({str(capture)+".ack"!r}, "a") as log:
        print(json.dumps(message["probe_exit"]), file=log)
keeper.send = barrier
raise SystemExit(main())
"""]
        run = subprocess.run(args, cwd=REPO, env=dict(PATH=os.defpath, HOME=str(self.home), LC_ALL="C"),
                             text=True, capture_output=True, timeout=60)
        if interrupt_ack:
            ack = Path(str(capture)+".ack")
            self.assertEqual(ack.read_text().splitlines() if ack.exists() else [], ["0"],
                             f"rc={run.returncode} root_remaining={self.root.exists()}")
        if inspect_queue:
            self.projected = capture.read_text()
        self.assertNotIn("private-", run.stdout + run.stderr)
        self.assertNotIn(str(self.scratch), run.stdout + run.stderr)
        result = json.loads(run.stdout.splitlines()[-1])
        if invalid_build:
            self.assertEqual((run.returncode, result["status"]), (3, "UNEVALUABLE"))
            self.assertFalse((self.root / keeper.OWNER_FILE).exists())
            self.assertTrue(self._lease_free())
            return result, run.stdout
        if failure == "foreign":
            self.assertEqual((run.returncode, result["status"]), (6, "HOLD"), run.stdout)
            self.assertEqual((self.base / lease.seat_file(keeper.MARKER_NAME, self.manifest["profile"]["channels"])).read_text(), "foreign")
            record = self.record()
            self.assertEqual(record["state"], "HOLD")
            self.assertFalse(record["gateway_exit_confirmed"])
            self.assertTrue(record["known_resources_closed"])
            self.assertTrue(self._lease_free())
            return result, run.stdout
        if result["status"] == "HOLD" and (self.root / keeper.OWNER_FILE).exists():
            record = self.record()
            fields = ("state", "purpose", "probe", "known_resources_closed", "close_order", "resources")
            self.fail("measurement held " + json.dumps({key: record.get(key) for key in fields}))
        self.assertIn(result["status"], ("MEASURED", "UNEVALUABLE", "TIMEOUT"), run.stdout)
        self.assertEqual(run.returncode == 0, result["status"] == "MEASURED")
        self.assertEqual(result["max_gateway"], 0)
        self.assertFalse(result["gateway_exit_confirmed"])
        self.assertFalse(result["live_ready"])
        self.assertTrue(result["known_resources_closed"])
        self.assertEqual(result["close_order"], self.kinds[::-1])
        self.assertFalse(self.root.exists())
        self.assertFalse((self.base / lease.seat_file(keeper.MARKER_NAME, self.manifest["profile"]["channels"])).exists())
        self.assertTrue(self._lease_free())
        with self.assertRaises(ProcessLookupError):
            os.kill(result["keeper_pid"], 0)
        if failure:
            commands = [json.loads(line) for line in capture.read_text().splitlines()]
            if failure == "migration":
                self.assertEqual(Path(str(capture)+".nonce").read_text(), "HOLD")
            if failure == "probe":
                raw = Path(str(capture)+".queue").read_text()
                self.assertNotRegex(raw, "private-|secret_|111222(333|444|555)\\b")
                empty, token = sorted(json.loads(raw), key=lambda queue: len(queue["items"]))
                item, = token["items"]
                self.assertEqual(item["message_id"], item["source_message_ids"][0])
                self.assertEqual(item["message_id"], item["source_message_queued_generations"][0]["message_id"])
                self.assertEqual(item["source_message_ids"][1], empty["owed_drop_receipts"][0]["message_id"])
                self.assertEqual(item["source_text_segments"][0]["message_id"], item["source_message_ids"][1])
                self.assertEqual(item["override_channel_id"], item["channel_id"])
                context = token["admission_binds"][0]["context"]
                self.assertEqual(list(context), ["execution"])
                self.assertEqual(set(context["execution"]["metadata"]), {"human_input", "delegation_receipt_ref"})
            expected = [["release-migrate-postgres"]]
            if failure in ("probe", "timeout"):
                expected.append(["dev-instance", "state-measure"])
            self.assertEqual([entry[1:] for entry in commands], expected)
            for pid, *_ in commands:
                with self.assertRaises(ProcessLookupError):
                    os.kill(pid, 0)
        return result, run.stdout

    def test_measurement_resources_close_before_and_after_probe_start(self):
        source = self.measurement_source(2)
        baseline, output = self.measure(source)
        self.assertEqual(baseline["status"], "MEASURED", output)
        self.assertEqual(baseline["probe"], "reaped")
        self.assertNotIn("DEV_VERIFY", output)
        for sig in (signal.SIGINT, signal.SIGTERM):
            with self.subTest(interrupt_ack=sig):
                result, output = self.measure(source, before=baseline, interrupt_ack=sig)
                self.assertEqual((result["status"], result["probe"]), ("UNEVALUABLE", "reaped"))
                self.assertEqual(result["phase"], "complete")
                self.assertTrue(result["cancelled"])
                self.assertNotIn("DEV_VERIFY", output)
        for failure in ("migration", "copy", "cancel", "probe", "timeout", "foreign"):
            with self.subTest(failure=failure):
                request = dict(source, database="missing") if failure == "copy" else source
                result, output = self.measure(request, failure=failure)
                self.assertNotIn("DEV_VERIFY", output)
                if failure == "foreign":
                    self.assertNotIn("STATE_COPY", output)
                    continue
                self.assertEqual(result["status"], "TIMEOUT" if failure == "timeout" else "UNEVALUABLE", output)
                if failure == "cancel":
                    self.assertEqual(result["phase"], "copy")
                    self.assertTrue(result["cancelled"])
                early = failure in ("migration", "copy", "cancel")
                self.assertEqual(result["probe"], "not_started" if early else "reaped")
                self.assertEqual("STATE_COPY " in output, not early)

    def test_measurement_reads_product_state_and_pairs_matching_inputs_only(self):
        source = self.measurement_source(6816, bindings=True)
        result, output = self.measure(source, inspect_queue=True)
        snapshot = json.loads(self.projected)
        bound, pending = snapshot["source_bindings"]
        with self.subTest(projection="pin"):
            self.assertIsInstance(bound["pin"], dict)
            self.assertEqual(bound["pin"]["file"], [0, 0])
            self.assertEqual((bound["pin"]["transcript"], bound["pin"]["owner_root"]), ("", ""))
            self.assertEqual(bound["selected"]["file"], [0, 0])
            self.assertEqual(bound["selected"]["transcript"], "")
            self.assertEqual(bound["selected"]["session_id"], bound["pin"]["session_id"])
            self.assertIsNone(pending["pin"]["file"])
            self.assertIsNone(pending["selected"])
            self.assertIsNone(snapshot["unfinished_handoff"].get("pin"))
            self.assertNotRegex(self.projected, r"private-|secret_|\b(111222(333|444|555)|777888\d+)\b")
            item, = snapshot["items"]
            ticket = bound["ticket"]
            self.assertEqual(ticket["channel_id"], item["channel_id"])
            self.assertEqual(ticket["owning_episode"]["user_message_id"], item["message_id"])
            self.assertEqual(ticket["key"]["identity"]["primary"], item["message_id"])
            self.assertEqual(ticket["key"]["identity"]["sources"], item["source_message_queued_generations"])
        self.assertEqual(result["status"], "MEASURED", output)
        self.assertNotIn("DEV_VERIFY", output)
        self.assertRegex(output, r"^STATE_COPY rows=4 tables=5 source_at=\d{4}-")
        self.assertEqual(result["head"], self.manifest["head"])
        self.assertEqual(result["facts"]["activation"], [[1, 1], [1, 1, 1], [0, 1, 1], [1, 0, 1]])
        self.assertEqual(result["facts"]["history"], [6816, 3408, 1704, 3408, [3408]])
        self.assertEqual(result["facts"]["queue"], ["Accepted", "Owed", "None", "Accepted"])
        self.assertEqual(set(result["metrics"]), {"activation_ns", "decode_ns", "owned_ns", "append_ns",
                                                   "notice_ns", "queue_ns"})
        after, paired = self.measure(source, before=result)
        self.assertEqual(after["status"], "MEASURED", paired)
        print(paired, end="", flush=True)
        for name, value in result["metrics"].items():
            self.assertIn(f"DEV_VERIFY i9064 {after['head'][:10]} OBSERVED metric={name} before={value} "
                          f"after={after['metrics'][name]} state=prod-copy", paired)
        warmed, output = self.measure(source, cache="warm")
        self.assertEqual(warmed["facts"], result["facts"], output)
        self.assertNotIn("DEV_VERIFY", output)
        for variation in (dict(cache="warm"), dict(scenario="replay"), dict(failure="unproven"), dict(failure="stale"),
                          dict(failure="seal"), dict(source=dict(source, origins=["missing"]))):
            with self.subTest(variation=variation):
                mismatch, output = self.measure(**{"source": source, "before": result, **variation})
                self.assertEqual(mismatch["status"], "UNEVALUABLE")
                self.assertNotIn("DEV_VERIFY", output)
        unreadable = Path(source["runtime"]) / "discord_pending_queue/claude/7.json"
        token = unreadable.parent / "private-token/7.json"
        valid = token.read_text()
        for invalid in ("pin", "opaque"):
            with self.subTest(invalid=invalid):
                queue = json.loads(valid)
                if invalid == "pin":
                    del queue["source_bindings"][0]["pin"]
                else:
                    queue["admission_binds"][0]["at"]["kind"] = "opaque"
                token.write_text(json.dumps(queue))
                failed, output = self.measure(source)
                self.assertEqual((failed["status"], failed["phase"], failed["probe"]),
                                 ("UNEVALUABLE", "copy", "not_started"))
                self.assertNotIn("STATE_COPY", output)
                self.assertNotIn("DEV_VERIFY", output)
        token.write_text(valid)
        unreadable.write_text('{"version":2,"items":"malformed"}')
        failed, output = self.measure(source)
        self.assertEqual((failed["status"], failed["phase"]), ("UNEVALUABLE", "probe"))
        self.assertNotIn("DEV_VERIFY", output)

    def test_actual_caller_down_reaps_in_reverse_order_and_refuses_foreign_nonce(self):
        self.run_wrapper()
        record, _ = self.ready()
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(5)
            client.connect(str(self.root / keeper.SOCKET_FILE))
            keeper.send(client, {"root": str(self.root), "nonce": str(uuid.uuid4()), "action": "down"})
            self.assertEqual(keeper.receive(client)["state"], "HOLD")
        self.assertEqual(self.record()["state"], "RUNNING")
        frame = {"root": str(self.root), "nonce": record["nonce"], "action": "down"}
        stdout, stderr = self.wrapper.communicate(input=json.dumps(frame)+"\n", timeout=10)
        result = json.loads(stdout)
        self.assertEqual(self.wrapper.returncode, 0, stderr)
        self.assertEqual(result["state"], "STOPPED")
        self.assertTrue(result["gateway_exit_confirmed"])
        self.assertTrue(result["known_resources_closed"])
        self.assertEqual(result["close_order"], self.kinds[::-1])
        self.assertFalse(result["live_ready"])
        self.assertTrue(all(item["exitcode"] is not None for item in result["resources"]))
        self.assertFalse((self.base / lease.seat_file(keeper.MARKER_NAME, self.manifest["profile"]["channels"])).exists())
        self.assertTrue((self.base / lease.seat_file(keeper.LOCK_NAME, self.manifest["profile"]["channels"])).exists())
        self.assertEqual(json.loads(stdout)["status"], "STOPPED")
        self.report("normal-caller-down", result)

    def test_wrapper_sigkill_is_hold_without_gateway_guess_or_credential_delete(self):
        credential = self.root / "credential/claude_bot_token"
        credential.write_text("SYNTHETIC_PRIVATE_CREDENTIAL\n")
        credential.chmod(0o600)
        self.run_wrapper()
        record, capture = self.ready()
        self.wrapper.kill()
        self.wrapper.communicate(timeout=5)
        held = self.wait_for(lambda: self.record() if self.record()["state"] == "HOLD"
                             and self.record()["known_resources_closed"] else None, "keeper visible HOLD")
        self.assertFalse(held["gateway_exit_confirmed"])
        self.assertFalse(held["live_ready"])
        self.assertEqual(credential.read_text(), "SYNTHETIC_PRIVATE_CREDENTIAL\n")
        self.assertFalse((self.root / "child-exit.json").exists())
        with self.assertRaises(lease.LeaseBusy):
            lease.acquire(self.root, self.instance_id, self.manifest["profile"]["channels"])
        (self.root / "cooperative-stop").write_text("fixture self exit")
        exited = self.wait_for(lambda: json.loads((self.root / "child-exit.json").read_text()), "cooperative Gateway exit")
        self.assertEqual(exited["pid"], capture["pid"])
        self.wait_for(self._lease_free, "independent reacquire")
        self.assertEqual(held["close_order"], self.kinds[::-1])
        self.report("wrapper-sigkill-hold", held)

    def test_foreign_tcp_listener_prevents_sql_and_resource_adoption(self):
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.bind(("127.0.0.1", self.manifest["postgres"]["port"]))
        listener.listen(4)
        listener.settimeout(.1)
        owner = self.owner()
        try:
            with self.assertRaises(InstanceError):
                owner.start()
            self.assertTrue(all(child.poll() is not None for child in owner.items))
            self.assertEqual([entry["kind"] for entry in owner.witness()["commands"]], ["initdb"])
            with self.assertRaises(socket.timeout):
                listener.accept()
            self.assertFalse(owner.witness()["known_resources_closed"])
        finally:
            listener.close()
        self.report("foreign-tcp-no-sql", owner.witness())

    def test_actual_caller_partial_start_failure_rolls_back_before_gateway(self):
        self.spec["herdr_bin"] = str(self.scratch / "fake-resource")
        self.run_wrapper()
        stdout, stderr = self.wrapper.communicate(timeout=25)
        self.assertEqual(self.wrapper.returncode, 6, stderr)
        self.assertEqual(json.loads(stdout)["status"], "HOLD")
        record = self.record()
        self.assertFalse(record["live_ready"])
        self.assertTrue(record["known_resources_closed"])
        self.assertTrue(all(item["exitcode"] is not None for item in record["resources"]))
        self.assertEqual(record["close_order"], self.kinds[::-1])
        self.assertFalse((self.root / "child-capture.json").exists())
        self.assertFalse((self.base / lease.seat_file(keeper.MARKER_NAME, self.manifest["profile"]["channels"])).exists())
        self.report("caller-partial-start-rollback", record)

    def test_actual_caller_reap_uses_same_current_run_and_waits_for_exit(self):
        self.run_wrapper()
        record, _ = self.ready()
        frame = {"root": str(self.root), "nonce": record["nonce"], "action": "reap"}
        stdout, stderr = self.wrapper.communicate(input=json.dumps(frame)+"\n", timeout=10)
        self.assertEqual(self.wrapper.returncode, 0, stderr)
        result = json.loads(stdout)
        self.assertEqual(result["status"], "STOPPED")
        self.assertEqual(result["close_order"], self.kinds[::-1])
        self.assertTrue(result["known_resources_closed"])
        self.report("normal-caller-reap", result)

    def test_replaced_global_marker_never_reports_successful_down(self):
        self.run_wrapper()
        record, _ = self.ready()
        marker = self.base / lease.seat_file(keeper.MARKER_NAME, self.manifest["profile"]["channels"])
        marker.rename(self.base / "original-owned-marker")
        marker.write_text("FOREIGN_REPLACEMENT_PRESERVED")
        marker.chmod(0o600)
        frame = {"root": str(self.root), "nonce": record["nonce"], "action": "down"}
        stdout, stderr = self.wrapper.communicate(input=json.dumps(frame)+"\n", timeout=10)
        self.assertEqual(self.wrapper.returncode, 6, stderr)
        self.assertEqual(json.loads(stdout)["status"], "HOLD")
        self.assertEqual(marker.read_text(), "FOREIGN_REPLACEMENT_PRESERVED")
        self.assertEqual(self.record()["state"], "HOLD")
        self.assertTrue(self.record()["known_resources_closed"])
        self.report("finalization-refusal-hold", self.record())

    def test_actual_live_resources_and_lost_lock_marker_refuse_another_keeper(self):
        owner_lock = keeper.ResourceLock(self.root, str(uuid.uuid4()), self.manifest["profile"]["channels"])
        owner = self.owner().start()
        try:
            with self.assertRaises(InstanceError):
                keeper.ResourceLock(self.root, str(uuid.uuid4()), self.manifest["profile"]["channels"])
            owner_lock.close()  # Controlled kernel-FD loss; original resource handles retained by fixture.
            with self.assertRaises(InstanceError):
                keeper.ResourceLock(self.root, str(uuid.uuid4()), self.manifest["profile"]["channels"])
            self.assertTrue(all(child.poll() is None for child in owner.items))
            self.assertEqual(len(owner.items), len(self.kinds))
        finally:
            owner.close(time.monotonic() + 10)
            owner_lock.close()
        self.assertTrue(owner.witness()["known_resources_closed"])
        self.report("old-live-resources-marker-refusal", owner.witness())


if __name__ == "__main__":
    unittest.main()
