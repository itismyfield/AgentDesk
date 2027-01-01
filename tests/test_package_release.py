"""Exercise real zip/tar artifacts, not copies of packaging implementation."""
from __future__ import annotations

import asyncio
from contextlib import nullcontext
import errno
import hashlib
import io
import json
import os
import re
import runpy
from pathlib import Path
import shutil
import signal
import struct
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import time
import unittest
import zipfile
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import package_release as packaging
import release_source
import verify_release_artifacts as verification
import verify_release_candidate as candidate
import install_runtime_assets as runtime_assets


class CandidateGatewayTests(unittest.IsolatedAsyncioTestCase):
    async def test_upgrade_waits_for_recovery_before_first_turn(self):
        writer = dict(provider="codex", channel_id=candidate.CHANNEL, accepts=True)
        health = dict(version="1.2.3", db=True, providers=[dict(name="codex", connected=True)],
                      tui_o_writer_readiness=[writer])
        recovering = dict(health, fully_recovered=False, status="degraded",
                          degraded_reasons=["provider:codex:reconcile_in_progress"])
        recovered = dict(health, fully_recovered=True, status="healthy")
        trial = mock.Mock(kind="codex", boot=0, origin="http://localhost", env={},
                          ask="ask", answer="answer", scheduled="scheduled", delivered="delivered")
        reports = iter((recovering, recovered))
        latest = None

        async def health_detail(path):
            nonlocal latest
            self.assertEqual(path, "/health/detail")
            latest = next(reports, recovered)
            return latest

        trial.api = health_detail
        child = mock.Mock(returncode=None)
        child.terminate.side_effect = lambda: setattr(child, "returncode", 0)
        child.wait = mock.AsyncMock()
        with (tempfile.TemporaryDirectory() as home,
              mock.patch.dict(sys.modules, aiohttp=mock.Mock(ClientConnectionError=ConnectionError)),
              mock.patch.object(candidate, "run", return_value="agentdesk 1.2.3"),
              mock.patch.object(candidate, "provision"),
              mock.patch.object(asyncio, "create_subprocess_exec", return_value=child)):
            trial.site = Path(home)
            trial.previous = trial.site / "previous"
            async with candidate.Trial.serve(trial, trial.previous):
                self.assertTrue(latest["fully_recovered"])

    async def test_candidate_http_failure_reports_only_public_reasons(self):
        trial = mock.Mock(origin="http://localhost")
        for body, labels in (
            (dict(error="provider runtime is not ready"), ["reason=provider_runtime_not_ready"]),
            (dict(code="database", context=dict(reason="database_unavailable", token="private"),
                  error="private"), ["code=database", "reason=database_unavailable"]),
            (dict(code="private", reason="private", error="private"), []),
        ):
            reply = mock.Mock(status=503, json=mock.AsyncMock(return_value=body))
            trial.client.request.return_value = nullcontext(reply)
            with self.assertRaises(candidate.ApiError) as failure:
                await candidate.Trial.api(trial, candidate.AGENTS + "/turn/start", dict(prompt="private"))
            detail = candidate.failure(failure.exception)
            self.assertIn("HTTP 503", detail)
            for label in labels:
                self.assertIn(label, detail)
            self.assertNotIn("private", detail)


class ReleasePackagingTests(unittest.TestCase):
    def test_release_dispatch_platforms_and_publish_boundary(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        validation = textwrap.dedent(workflow.split("python - <<'PY'\n", 1)[1].split("\n          PY", 1)[0])
        output = Path(self.temp.name) / "outputs"

        for linux_only, mac_only, publish, rejected in [
            ("false", "false", "false", None), ("true", "false", "false", None),
            ("false", "true", "false", None), ("true", "false", "true", "linux_only"),
            ("false", "true", "true", "mac_only"), ("true", "true", "false", "mac_only"),
        ]:
            output.write_text("")
            result = subprocess.run([sys.executable, "-c", validation], cwd=ROOT, capture_output=True, text=True,
                                    env={**os.environ, "GITHUB_EVENT_NAME": "workflow_dispatch",
                                         "GITHUB_OUTPUT": str(output), "REQUEST_PUBLISH": publish,
                                         "REQUEST_LINUX_ONLY": linux_only, "REQUEST_MAC_ONLY": mac_only})
            data = dict(row.split("=", 1) for row in output.read_text().splitlines())
            if rejected:
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(rejected, result.stderr)
                self.assertFalse(data)
            else:
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(data["publish"], "false")

    def wsl_commit(self, name):
        packaging.git(self.root, "-c", "user.name=Release Test", "-c", "user.email=release@example.invalid",
                      "commit", "--allow-empty", "-qm", name)
        head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        return head

    def wsl_package(self, name):
        head = self.wsl_commit(name)
        output = self.packages[head] = self.output / head
        linux = verification.LINUX
        binary = self.binary("linux")
        witness = release_source.sidecar(binary)
        release_source.write(witness, release_source.record(binary, head, linux))
        self.archive = packaging.package(self.root, binary, linux, output, profile="release-fast", source_record=witness)
        stages = verification.NATIVE + verification.PREPARATION + verification.SCENARIOS
        report = dict(commit=head, version="1.2.3", target=linux, sha256=packaging.sha256(self.archive),
                      run=None, previous=verification.previous_source(hashlib.sha256(b"comparison").hexdigest()),
                      rollback_commit=verification.PREVIOUS_COMMIT,
                      stages=[[name, "pass"] for name in stages])
        (output / f"candidate-{linux}.json").write_text(json.dumps(report))
        return head

    def wsl_fixture(self, *, witness=True):
        self.ignore_private_files()
        self.packages = {}
        packaging.git(self.root, "branch", "-M", "main")
        packaging.git(self.root, "clone", "--quiet", "--no-checkout", ".", str(Path(self.temp.name) / "adk/agentdesk"))
        self.initial = packaging.git(self.root, "rev-parse", "HEAD").strip()
        self.enterContext(mock.patch.object(verification, "PREVIOUS_COMMIT", self.initial))
        self.old = self.wsl_commit("installed")
        self.head = self.wsl_package("first")
        self.updates = iter(())
        self.rollout = iter(())
        linux = verification.LINUX
        self.site = Path(self.temp.name) / "release"
        self.tools = Path(self.temp.name) / "tools"
        self.tools.mkdir()
        hc = Path(self.temp.name) / ".local/bin/hc"
        hc.parent.mkdir(parents=True)
        hc.touch()
        (self.tools / "git").symlink_to(shutil.which("git"))
        self.installed = self.site / "bin/agentdesk"
        self.installed.parent.mkdir(parents=True)
        self.installed.write_bytes(b"old executable")
        if witness:
            release_source.write(release_source.sidecar(self.installed), release_source.record(self.installed, self.old, linux))
        self.status = self.site / "runtime/wsl-follow.json"
        self.target = self.head
        self.build = dict(source_sha=self.old, boot_id="first", target=linux)
        self.events, self.restarts = [], []

    def wsl_call(self, args, **kwargs):
        cmd = Path(args[0]).name
        if cmd == "sync":
            self.events.append("sync")
            if self.fault == "slow-sync" and self.restarts:
                raise subprocess.TimeoutExpired(args, kwargs["timeout"])
            return ""
        stopped = self.fault.startswith("boot") and len(self.restarts) == self.before_boot
        if cmd == "systemd-notify":
            self.events.append(args[1])
            return ""
        if cmd == "agentdesk":
            self.assertEqual(args[1:3], ("api", "GET"))
            blocked = self.fault == "schema-ahead" and not self.restarts
            path = args[3]
            if path == "/api/health/detail":
                self.assertNotIn("AGENTDESK_API_URL", kwargs["env"])
                if blocked:
                    raise subprocess.CalledProcessError(1, args)
                if self.fault == "starting" and len(self.restarts) > self.before_boot and "starting" not in self.events:
                    self.events.append("starting")
                    raise subprocess.CalledProcessError(1, args)
                busy = self.fault in ("boot-build", "advance", "rollout") and "turn" not in self.events
                if self.fault == "late-turn" and "sync" in self.events and "turn" not in self.events:
                    busy = True
                self.events.append("turn" if busy else "idle")
                return dict(boot_incarnation=self.build["boot_id"], running_binary=dict(binary_digest=self.build.get("sha256")),
                            global_active=0, global_finalizing=0,
                            providers=[dict(runtime_state_complete=True, active_turns=int(busy))])
            self.assertEqual(kwargs["env"]["AGENTDESK_API_URL"], "https://hub.invalid")
            if path == "/api/decision-inbox?status=open&limit=1":
                return dict(open_count=int(self.fault == "boot"))
            self.assertEqual(path, "/api/cluster/nodes")
            pair = self.target, self.target
            if stopped or "turn" in self.events or (self.fault == "boot" and "verified" in self.events):
                pair = next(self.rollout, pair)
                if pair is None:
                    raise subprocess.CalledProcessError(1, args)
                self.target = pair[0]
                if pair[0] == pair[1]:
                    self.events.append("agreed")
            nodes = [dict(instance_id=name, status="online" if sha else "offline", running_build=dict(source_sha=sha))
                     for name, sha in zip(("mac1", "mac2"), pair)]
            stale = blocked and "wait" in self.events
            online = not stopped and not stale and self.fault != "boot-unregistered"
            nodes.append(dict(instance_id="wsl", status="online" if online else "offline",
                              capabilities={"startup_failure": "schema_ahead"} if blocked else {},
                              active_session_count=int(stale), running_build=self.build))
            return dict(nodes=nodes)
        if cmd == "systemctl":
            if args[2] == "daemon-reload":
                return ""
            self.assertEqual(args[-1], "agentdesk-dcserver.service")
            if args[2] == "show":
                return 0 if stopped else 123
            self.assertEqual(args[2], "start" if stopped else "restart")
            self.events.append(args[2])
            record = release_source.verified(release_source.sidecar(self.installed), self.installed)
            self.restarts.append(record["source_sha"])
            boot = self.build["boot_id"] if self.fault == "registration" else str(len(self.restarts))
            self.build = dict(record, boot_id=boot)
            return ""
        self.fail(f"unexpected command: {cmd}")

    def wsl_build(self, args, cwd, env, execute):
        if args[0] == "git":
            return execute(args, cwd=cwd, env=env, check=True, capture_output=True, text=True).stdout
        if args[0] == "bash":
            commit = execute(["git", "rev-parse", "HEAD"], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()
            if commit == self.initial:
                self.events.append("comparison")
                (cwd / "dist").mkdir()
                (cwd / "dist/agentdesk-linux-x86_64.tar.gz").write_bytes(b"comparison")
            else:
                self.events.append(commit)
                if self.fault == "transient":
                    raise subprocess.CalledProcessError(1, args)
                shutil.copytree(self.packages[commit], cwd / "dist")
                (cwd / "dashboard/dist").mkdir(parents=True)
                self.target = next(self.updates, self.target)
        elif args[0] == "unshare":
            self.events.append("verified")
            report = cwd / "dist" / f"candidate-{verification.LINUX}.json"
            data = json.loads(report.read_text())
            rid, = [item.split("=", 1)[1] for item in args if str(item).startswith("GITHUB_RUN_ID=")]
            data["run"] = "another-run" if self.fault == "wrong-run" else rid
            if self.fault == "missing-restore":
                data["stages"].pop()
            if self.fault == "wrong-previous":
                data["previous"]["sha256"] = "f" * 64
            if self.fault == "wrong-rollback":
                data["rollback_commit"] = data["commit"]
            report.write_text(json.dumps(data))
        elif "-c" in args:
            return self.initial
        else:
            self.assertIn("-m", args)
        return ""

    def run_wsl(self, fault="", failure=None, *, refresh=False):
        self.fault = fault
        self.before_boot = len(self.restarts)
        run_path = runpy.run_path
        script = ROOT / "scripts/wsl-follow-release.sh"
        program = script.read_text().split("<<'PY'\n", 1)[1].rsplit("\nPY", 1)[0]
        env = dict(HOME=self.temp.name, PATH=str(self.tools),
                   AGENTDESK_ROOT_DIR=str(self.site), AGENTDESK_WSL_HUB_URL="https://hub.invalid",
                   AGENTDESK_WSL_MACS="mac1 mac2", AGENTDESK_WSL_NODE_ID="wsl")
        if fault.startswith("boot"):
            env["NOTIFY_SOCKET"] = "/fixture"

        execute = subprocess.run

        def take(prefix, slots, *, mem_min, wait):
            self.events.append("slot")
            if self.fault == "no-slot":
                signal.raise_signal(signal.SIGALRM)
            return os.open(os.devnull, os.O_RDWR), 1

        def scripts(path):
            if Path(path).name == "pool_slot.py":
                return dict(take=take)
            return run_path(path)

        def digest(path):
            if Path(path).name == "hc":
                return "10efdba04b80f46be9c13a68fc28f9293084456f778f60c49f1ed0e4e6eedbee"
            return packaging.sha256(path)

        def command(args, **kwargs):
            if args[0] == "nice":
                if fault == "boot-build" and args[10] == "bash":
                    reader, writer = os.pipe()
                    try:
                        execute([sys.executable, "-c", f"import os; os.fork() or os.read({reader}, 1)"],
                                pass_fds=(reader,), stdout=kwargs["stdout"], stderr=kwargs["stderr"], timeout=2, check=True)
                    finally:
                        os.close(writer)
                        os.close(reader)
                try:
                    kwargs["stdout"].write(self.wsl_build(args[10:], kwargs["cwd"], kwargs["env"], execute))
                except subprocess.CalledProcessError as error:
                    return subprocess.CompletedProcess(args, error.returncode)
                return subprocess.CompletedProcess(args, 0)
            if Path(args[0]).name in {"node", "bash", "git"}:
                return execute(args, **kwargs)
            if args[1:] == ("dcserver", "--check-schema"):
                installed = Path(args[0]).read_bytes() == b"old executable"
                ahead = fault == "schema-advanced" or (installed and fault in ("boot-schema-ahead", "schema-ahead"))
                return subprocess.CompletedProcess(args, 0, stdout="schema_ahead" if ahead else "compatible")
            result = self.wsl_call(args, **kwargs)
            return subprocess.CompletedProcess(args, 0, stdout=json.dumps(result))

        self.log = io.StringIO()
        argv = ["-", str(script.parent)] + (["--refresh-assets"] if refresh else [])
        follower_time = mock.Mock(wraps=time)
        follower_time.sleep.side_effect = (self.events.append("wait") for _ in range(64))
        with (mock.patch.dict(os.environ, env, clear=True), mock.patch.object(sys, "argv", argv),
              mock.patch.object(sys, "stdout", self.log),
              mock.patch.object(sys, "path", sys.path.copy()), mock.patch.object(sys, "stderr", io.StringIO()),
              mock.patch.dict(sys.modules, time=follower_time),
              mock.patch.object(runpy, "run_path", scripts), mock.patch.object(verification, "sha256", digest),
              mock.patch.object(subprocess, "run", command),
              self.assertRaisesRegex(SystemExit, failure) if failure else nullcontext()):
            exec(compile(program, str(script), "exec"), {})

    def test_install_revision_supports_python39_tarfile(self):
        extractall = tarfile.TarFile.extractall

        def extract39(archive, path=".", members=None, *, numeric_owner=False):
            return extractall(archive, path, members, numeric_owner=numeric_owner)

        with mock.patch.object(tarfile.TarFile, "extractall", extract39):
            for guides_only in (True, False):
                with self.subTest(guides_only=guides_only):
                    site = Path(self.temp.name) / str(guides_only)
                    runtime_assets.install_revision(self.root, site, "HEAD", guides_only)
                    ledger = json.loads((site / "runtime/install-assets.json").read_text())
                    for name in runtime_assets.runtime_assets(ROOT):
                        if name.startswith(("prompts/", "scripts/")):
                            if guides_only and name.startswith("scripts/"):
                                self.assertFalse((site / name).exists())
                            else:
                                self.assertEqual((site / name).read_bytes(), (self.root / name).read_bytes())
                                self.assertEqual(ledger[name], packaging.sha256(self.root / name))

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_waits_for_turn_started_during_sync(self):
        self.wsl_fixture()
        self.run_wsl("late-turn")
        self.assertLess(self.events.index("sync"), self.events.index("turn"))
        waited = self.events.index("wait", self.events.index("turn"))
        self.assertLess(self.events.index("idle", waited), self.events.index("restart"))
        self.assertEqual(self.restarts, [self.head])

    def edit_during_wsl_wait(self, *, interrupt=False):
        self.wsl_fixture()
        if interrupt:
            self.run_wsl()
        guide = "prompts/agentdesk-runtime-guide.md"
        rules = "prompts/review-rules.md"
        (self.site / "prompts").mkdir(exist_ok=True)
        shutil.copyfile(self.root / guide, self.site / guide)
        (self.root / guide).write_text("new guide")
        packaging.git(self.root, "add", guide)
        self.target = self.head = self.wsl_package("guide update")

        def after_busy_turn():
            self.assertEqual(self.events[-1], "wait")
            saved = self.site / "prompts/draft"
            saved.write_text("operator edit")
            saved.replace(self.site / guide)
            (self.site / rules).write_text("operator new file")
            if interrupt:
                os.kill(os.getpid(), signal.SIGTERM)
            yield self.head, self.head

        self.rollout = after_busy_turn()
        return guide, rules

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_preserves_edits_during_wait(self):
        guide, rules = self.edit_during_wsl_wait()
        self.run_wsl("late-turn")
        self.assertEqual(self.restarts, [self.head])
        self.assertEqual((self.site / guide).read_text(), "operator edit")
        self.assertEqual((self.site / rules).read_text(), "operator new file")
        ledger = json.loads((self.site / "runtime/install-assets.json").read_text())
        for path in (guide, rules):
            self.assertIn("Preserved operator asset: " + path, self.log.getvalue())
            self.assertNotIn(path, ledger)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_interrupted_wait_keeps_edits_on_boot(self):
        guide, rules = self.edit_during_wsl_wait(interrupt=True)
        child = os.fork()
        if not child:
            try:
                self.run_wsl("late-turn")
            finally:
                os._exit(1)
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]), -signal.SIGTERM)
        self.rollout = iter(())
        self.target = self.restarts[-1]
        self.run_wsl("boot")
        self.assertEqual((self.site / guide).read_text(), "operator edit")
        self.assertEqual((self.site / rules).read_text(), "operator new file")
        self.assertEqual(self.restarts, [self.target])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_slow_sync_after_registration_keeps_new_boot(self):
        self.wsl_fixture()
        self.run_wsl("slow-sync")
        self.assertIn("timed out", self.log.getvalue())
        self.assertFalse((self.site / "bin/.wsl-previous").exists())
        self.run_wsl()
        self.assertEqual(self.restarts, [self.head])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_refresh_waits_for_running_follower(self):
        import fcntl
        self.wsl_fixture()
        self.status.parent.mkdir(exist_ok=True)
        flock = fcntl.flock
        with self.status.with_suffix(".lock").open("a") as owner:
            flock(owner, fcntl.LOCK_EX)
            with self.assertRaisesRegex(SystemExit, "^0$"):
                self.run_wsl("boot")
            self.assertEqual(self.events, ["--ready"])

            def release_when_waiting(lock, flags):
                if flags == fcntl.LOCK_EX:
                    flock(owner, fcntl.LOCK_UN)
                flock(lock, flags)

            with mock.patch.object(fcntl, "flock", release_when_waiting):
                self.run_wsl(refresh=True)
        self.assertEqual(self.restarts, [self.head])
        self.assertTrue((self.site / "scripts/wsl-follow-release.sh").is_file())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_queued_refresh_skips_completed_install(self):
        import fcntl
        self.wsl_fixture()
        flock, run = fcntl.flock, subprocess.run

        def finish_first_request(lock, flags):
            with mock.patch.object(fcntl, "flock", flock), mock.patch.object(subprocess, "run", run):
                self.run_wsl(refresh=True)
            flock(lock, flags)

        with mock.patch.object(fcntl, "flock", finish_first_request):
            self.run_wsl(refresh=True)
        self.assertEqual(self.restarts, [self.head])
        self.assertEqual(self.events.count("verified"), 1)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_upgrades_first_dashboard_and_retires_only_owned_files(self):
        dashboard = Path("dashboard/dist")
        assets = self.root / dashboard / "assets"
        assets.mkdir()
        (assets / "old.js").write_text("original")
        (assets / "edited.js").write_text("original")
        self.wsl_fixture()
        for name, data in self.read_archive(self.archive).items():
            relative = Path(*Path(name).parts[1:])
            if relative.is_relative_to(dashboard) or relative.name == "release-manifest.json":
                (self.site / relative).parent.mkdir(parents=True, exist_ok=True)
                (self.site / relative).write_bytes(data)
        live = self.site / dashboard
        (live / "assets/edited.js").write_text("operator")
        (live / "assets/local.js").write_text("local")
        outside = self.site / "operator.txt"
        outside.write_text("private")
        (live / "assets/link.js").symlink_to(outside)
        manifest = self.site / "release-manifest.json"
        initial = json.loads(manifest.read_bytes())
        for path in ("dashboard/dist/../../operator.txt", "dashboard/dist/assets/link.js"):
            initial["files"][path] = packaging.sha256(outside)
        manifest.write_text(json.dumps(initial))
        (assets / "edited.js").unlink()
        for old, new in (("old", "second"), ("second", "third")):
            (assets / f"{old}.js").unlink()
            (assets / f"{new}.js").write_text(new)
            (self.root / dashboard / "index.html").write_text(new)
            self.target = self.wsl_package(new)
            if old == "old":
                self.run_wsl("registration", "did not register")
                self.assertEqual((live / "assets/old.js").read_text(), "original")
                self.assertEqual((live / "index.html").read_text(), "<html>test</html>")
                self.assertFalse((live / "assets/second.js").exists())
            restarts = len(self.restarts)
            self.run_wsl("starting" if old == "old" else "")
            self.assertEqual(len(self.restarts), restarts + 1)
            self.assertEqual((live / "index.html").read_text(), new)
            self.assertFalse((live / f"assets/{old}.js").exists())
            self.assertEqual((live / f"assets/{new}.js").read_text(), new)
            self.assertEqual((live / "assets/edited.js").read_text(), "operator")
            self.assertEqual((live / "assets/local.js").read_text(), "local")
            self.assertEqual(outside.read_text(), "private")
            self.assertTrue((live / "assets/link.js").is_symlink())
            ledger = json.loads((self.site / "runtime/install-assets.json").read_text())
            self.assertNotIn(f"dashboard/dist/assets/{old}.js", ledger)
            self.assertEqual(ledger["dashboard/dist/index.html"], packaging.sha256(live / "index.html"))

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_without_modern_node_keeps_server_available(self):
        self.wsl_fixture()
        self.run_wsl("boot")
        self.assertEqual(self.restarts, [self.old, self.head])
        env = self.site / "runtime/wsl-node.env"
        self.assertIn("AGENTDESK_WSL_NODE_MISSING=1", env.read_text())
        old = self.tools / "node"
        old.write_text("#!/bin/sh\necho v18.19.1\n")
        old.chmod(0o755)
        self.run_wsl(refresh=True)
        self.assertEqual(self.restarts, [self.old, self.head, self.head])
        self.assertIn("AGENTDESK_WSL_NODE_MISSING=1", env.read_text())

    @unittest.skipUnless(sys.platform == "linux" and os.getenv("WSL_ACP_SMOKE"), "ACP install smoke")
    def test_wsl_follow_initializes_pinned_adapters(self):
        self.wsl_fixture()
        old = self.tools / "node"
        old.write_text("#!/bin/sh\necho v18.19.1\n")
        old.chmod(0o755)
        path = os.pathsep.join([str(self.tools), os.environ["PATH"]])
        failure = Path(self.temp.name) / "fail"
        failure.mkdir()
        (failure / "node").symlink_to(shutil.which("node"))
        (failure / "npm").symlink_to("/bin/false")
        self.tools = os.pathsep.join([str(failure), path])
        self.run_wsl("boot", "ACP npm")
        self.assertEqual(self.restarts, [self.old])
        self.assertLess(self.events.index("--ready"), self.events.index("verified"))
        self.tools = old.parent
        self.run_wsl()
        dropin = Path(self.temp.name) / ".config/systemd/user/agentdesk-dcserver.service.d/agentdesk-wsl-node.conf"
        env_file = Path(dropin.read_text().split("EnvironmentFile=-")[1].strip())
        self.assertIn("AGENTDESK_WSL_NODE_MISSING=1", env_file.read_text())
        self.tools = path
        self.run_wsl()
        self.assertEqual(self.restarts, [self.old, self.head, self.head])
        setting = env_file.read_text()
        folder = json.loads(setting.removeprefix("AGENTDESK_WSL_NODE_BIN="))
        env = dict(HOME=self.temp.name, PATH=os.pathsep.join([folder, path]))
        link = self.site / "acp-agents/node_modules"
        good = link.readlink()
        pins = self.root / "sidecars/acp-agents"
        self.assertEqual(good.parent.name, packaging.sha256(pins / "package-lock.json"))
        verify = ["node", pins / "verify.mjs", link.parent]
        subprocess.run(verify, env=env, check=True)
        with (pins / "package-lock.json").open("a") as lock:
            lock.write("\n")
        packaging.git(self.root, "add", "sidecars")
        self.target = self.wsl_package("changed lock")
        self.tools = os.pathsep.join([str(failure), path])
        self.run_wsl("", "ACP npm")
        self.assertEqual(self.restarts, [self.old, self.head, self.head])
        self.assertIn("ACP npm", json.loads(self.status.read_text())["reason"])
        self.assertEqual(link.readlink(), good)
        self.tools = path
        self.run_wsl("registration", "did not register")
        self.assertEqual(self.restarts, [self.old, self.head, self.head] + [self.target, self.head] * 2)
        self.assertEqual(link.readlink(), good)
        self.assertEqual(env_file.read_text(), setting)
        subprocess.run(verify, env=env, check=True)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_busy_then_idempotent(self):
        self.wsl_fixture()
        follower = "scripts/wsl-follow-release.sh"
        guide = "prompts/agentdesk-runtime-guide.md"
        same = "scripts/release_source.py"
        edited = "prompts/base-discord.md"
        (self.site / "scripts").mkdir()
        (self.site / "prompts").mkdir()
        for name in (follower, guide, same):
            shutil.copyfile(self.root / name, self.site / name)
        (self.site / edited).write_text("operator guidance")
        for name in (follower, guide, edited):
            (self.root / name).write_text("updated " + name)
        packaging.git(self.root, "add", "scripts", "prompts")
        self.target = self.head = self.wsl_package("new runtime files")
        self.run_wsl("boot-build")
        self.assertLess(self.events.index("--ready"), self.events.index("start"))
        self.assertLess(self.events.index("start"), self.events.index(self.head))
        self.assertLess(self.events.index("comparison"), self.events.index("verified"))
        self.assertLess(self.events.index("turn"), self.events.index("idle"))
        self.assertLess(self.events.index("idle"), self.events.index("restart"))
        self.assertEqual(self.restarts, [self.old, self.head])
        self.assertEqual(self.installed.read_bytes(), self.binary("linux").read_bytes())
        ledger = json.loads((self.site / "runtime/install-assets.json").read_text())
        for name in (follower, guide, same, "dashboard/dist/index.html"):
            self.assertEqual(packaging.sha256(self.site / name), packaging.sha256(self.root / name))
            self.assertEqual(ledger[name], packaging.sha256(self.root / name))
        self.assertEqual((self.site / edited).read_text(), "operator guidance")
        self.assertNotIn(edited, ledger)
        self.assertIn(edited, self.log.getvalue())
        self.assertEqual(json.loads((self.site / "runtime/release-source.json").read_text())["repo_head"], self.head)
        self.events.clear()
        self.run_wsl()
        self.assertEqual(self.events, [])
        self.assertFalse(self.status.exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_repairs_stale_guide_on_an_already_updated_binary(self):
        self.wsl_fixture()
        guide = "prompts/base-discord.md"
        other = "scripts/release_source.py"
        self.install_assets(self.root, self.site)
        (self.root / guide).write_text("intermediate")
        packaging.git(self.root, "add", guide)
        self.wsl_commit("guide update")
        shutil.copyfile(self.root / guide, self.site / guide)
        shutil.copyfile(self.root / guide, self.site / other)
        (self.root / guide).write_text("current")
        packaging.git(self.root, "add", guide)
        self.target = self.wsl_package("binary only")
        self.installed.write_bytes(self.binary("linux").read_bytes())
        release_source.write(release_source.sidecar(self.installed),
                             release_source.record(self.installed, self.target, verification.LINUX))
        self.build["source_sha"] = self.target
        self.run_wsl(refresh=True)
        self.assertEqual((self.site / guide).read_text(), "current")
        self.assertEqual((self.site / other).read_text(), "intermediate")
        self.assertIn(other, self.log.getvalue())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_catches_up_while_macs_advance(self):
        self.wsl_fixture()
        second = self.wsl_package("second")
        migration = "migrations/postgres/0002_new.sql"
        (self.root / migration).touch()
        packaging.git(self.root, "add", migration)
        latest = self.wsl_package("latest")
        self.updates = iter((second, latest))
        self.run_wsl("advance")
        self.assertEqual(self.restarts, [self.head, latest])
        self.assertEqual([event for event in self.events if event in self.packages], [self.head, second, latest])
        self.assertEqual(json.loads((self.site / "runtime/release-source.json").read_text())["repo_head"], latest)
        self.assertFalse(self.status.exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_waits_for_both_macs_after_busy_turn(self):
        self.wsl_fixture()
        latest = self.wsl_package("latest")
        agreed = (latest, latest)
        self.rollout = iter(((latest, self.head), None, None, (latest, None), agreed, agreed, None, agreed))
        self.run_wsl("rollout")
        self.assertEqual(self.restarts, [self.head, latest])
        self.assertLess(self.events.index("agreed"), self.events.index("restart"))
        self.assertEqual(self.events.count("verified"), 2)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_boot_does_not_wait_for_mac_rollout(self):
        self.wsl_fixture()
        self.rollout = iter(((self.head, None),))
        self.run_wsl("boot", "Mac nodes offline")
        self.assertFalse(self.restarts)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_boot_releases_server_before_waiting_for_build(self):
        self.wsl_fixture()
        self.rollout = iter(((self.head, self.head), (self.head, None), (self.head, None)))
        self.run_wsl("boot")
        self.assertEqual(self.events.count("--ready"), 1)
        self.assertLess(self.events.index("--ready"), self.events.index("wait"))
        self.assertEqual(self.restarts, [self.old, self.head])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_skips_ancestor_at_compare_file_limit(self):
        self.wsl_fixture()
        changes = self.root / "changes"
        changes.mkdir()
        for index in range(300):
            (changes / str(index)).touch()
        packaging.git(self.root, "add", "changes")
        latest = self.wsl_package("large release")
        self.updates = iter((latest,))
        self.run_wsl()
        self.assertEqual(self.restarts, [latest])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_replaces_server_held_by_schema_ahead(self):
        self.wsl_fixture()
        self.run_wsl("schema-ahead")
        self.assertEqual(self.restarts, [self.head])
        self.assertFalse(self.status.exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_builds_before_starting_when_database_is_ahead(self):
        self.wsl_fixture()
        self.run_wsl("boot-schema-ahead")
        self.assertEqual(self.restarts, [self.head])
        self.assertEqual(self.build["source_sha"], self.head)
        self.assertFalse(self.status.exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_keeps_serving_when_candidate_is_behind_database(self):
        self.wsl_fixture()
        self.run_wsl("schema-advanced", "schema ahead of candidate")
        self.assertFalse(self.restarts)
        self.assertEqual(self.installed.read_bytes(), b"old executable")
        self.assertEqual(self.build["source_sha"], self.old)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_retries_each_new_target(self):
        self.wsl_fixture()
        self.run_wsl("transient", "build")
        reason = json.loads(self.status.read_text())["reason"]
        self.assertIn("build", reason)
        self.run_wsl(failure="build", refresh=True)
        self.assertEqual(self.events.count(self.head), 1)
        self.assertFalse(self.restarts)
        self.assertEqual(self.installed.read_bytes(), b"old executable")
        latest = self.target = self.wsl_package("latest")
        self.run_wsl()
        self.assertEqual(self.restarts, [latest])
        self.assertEqual(json.loads(self.status.read_text()), {"build_failures": {self.head: reason}})

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_discards_diverged_build(self):
        self.wsl_fixture()
        packaging.git(self.root, "checkout", "--detach", "-q", self.old)
        fork = self.wsl_commit("fork")
        packaging.git(self.root, "checkout", "--detach", "-q", self.head)
        self.updates = iter((fork,))
        self.run_wsl(failure="target is not on main")
        self.assertNotIn(fork, self.events)
        self.assertFalse(self.restarts)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_discards_rollback_before_staging(self):
        self.wsl_fixture()
        self.updates = iter((self.old,))
        self.run_wsl()
        self.assertIn(self.head, self.events)
        self.assertNotIn("sync", self.events)
        self.assertFalse(self.restarts)
        self.assertEqual(self.installed.read_bytes(), b"old executable")

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_offline_boot_updates_before_server_start(self):
        self.wsl_fixture(witness=False)
        self.run_wsl("boot")
        self.assertEqual(self.restarts, [self.head])
        self.assertEqual((self.site / "prompts/base-discord.md").read_bytes(), (self.root / "prompts/base-discord.md").read_bytes())
        self.assertLess(self.events.index("--ready"), self.events.index("start"))

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_unregistered_old_server(self):
        self.wsl_fixture()
        self.run_wsl("boot-unregistered", "not registered with hub")
        self.assertEqual(self.restarts, [self.old])
        self.assertIn("not registered with hub", json.loads(self.status.read_text())["reason"])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_rejects_corruption_and_downgrade(self):
        self.wsl_fixture()
        self.target = self.initial
        self.run_wsl(failure="downgrade")
        self.assertFalse(self.events)
        self.target = self.head
        self.archive.write_bytes(self.archive.read_bytes() + b"changed")
        self.run_wsl("", "checksum mismatch")
        self.assertEqual(self.events.count(self.head), 1)
        self.assertEqual(json.loads(self.status.read_text())["attempts"], 1)
        self.assertEqual(self.installed.read_bytes(), b"old executable")

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_rejects_escaping_directory_and_link_before_extraction(self):
        self.wsl_fixture()
        original = self.archive.read_bytes()
        for kind, error in ((tarfile.DIRTYPE, "unsafe release member"), (tarfile.SYMTYPE, "link or special")):
            with self.subTest(kind=kind), tarfile.open(fileobj=io.BytesIO(original)) as src:
                with tarfile.open(self.archive, "w:gz") as dst:
                    for member in src:
                        dst.addfile(member, src.extractfile(member) if member.isfile() else None)
                    extra = tarfile.TarInfo("agentdesk-linux-x86_64/" + ("../../escape" if kind == tarfile.DIRTYPE else "link"))
                    extra.type = kind
                    extra.linkname = "../escape"
                    dst.addfile(extra)
                digest = packaging.sha256(self.archive)
                self.archive.with_name(self.archive.name + ".sha256").write_text(f"{digest}  {self.archive.name}\n")
                report = self.archive.parent / f"candidate-{verification.LINUX}.json"
                report.write_text(json.dumps(dict(json.loads(report.read_text()), sha256=digest)))
                self.run_wsl("", error)
                self.assertFalse(self.restarts)
                self.assertFalse((self.site / "scripts").exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_restores_on_stale_registration(self):
        self.wsl_fixture()
        contract = Path(self.temp.name) / "initial"
        contract.write_text("scripts/wsl-follow-release.sh\nprompts/base-discord.md\n")
        self.install_assets(self.root, self.site, contract=contract)
        ledger = self.site / "runtime/install-assets.json"
        original = ledger.read_bytes()
        for name in contract.read_text().splitlines():
            (self.root / name).write_text("new version")
        packaging.git(self.root, "add", "scripts", "prompts")
        self.target = self.head = self.wsl_package("unhealthy")
        self.run_wsl("registration", "did not register")
        self.assertEqual(self.events.count("slot"), 1)
        self.assertEqual(self.events.count(self.head), 1)
        self.assertEqual(self.restarts, [self.head, self.old] * 2)
        self.assertEqual(self.installed.read_bytes(), b"old executable")
        self.assertFalse((self.site / "runtime/release-source.json").exists())
        self.assertEqual(ledger.read_bytes(), original)
        for name, digest in json.loads(original).items():
            self.assertEqual(packaging.sha256(self.site / name), digest)
        self.assertFalse((self.site / "scripts/release_source.py").exists())
        self.assertIn("did not register", json.loads(self.status.read_text())["reason"])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_power_loss_recovers_before_contacting_hub(self):
        self.wsl_fixture()
        replace = Path.replace

        def power_loss(path, target):
            replace(path, target)
            if target == self.installed:
                os._exit(72)

        child = os.fork()
        if not child:
            try:
                with mock.patch.object(Path, "replace", power_loss):
                    self.run_wsl()
            finally:
                os._exit(1)
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]), 72)
        self.assertEqual(self.installed.read_bytes(), self.binary("linux").read_bytes())
        self.assertTrue((self.site / "scripts/wsl-follow-release.sh").is_file())
        self.rollout = iter((None,))
        self.target = self.old
        self.run_wsl("boot")
        self.assertEqual(self.restarts, [self.old])
        self.assertEqual(self.installed.read_bytes(), b"old executable")
        for name in ("runtime/install-assets.json", "scripts/wsl-follow-release.sh", "prompts/base-discord.md",
                     "dashboard/dist/index.html"):
            self.assertFalse((self.site / name).exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_out_of_space_restores_first_install(self):
        self.wsl_fixture()
        replace = Path.replace

        def disk_full(path, target):
            if target == self.installed and path.name == "agentdesk" and not path.samefile(target):
                raise OSError(errno.ENOSPC, "disk full")
            return replace(path, target)

        with mock.patch.object(Path, "replace", disk_full):
            self.run_wsl("", "disk full")
        self.assertEqual(self.installed.read_bytes(), b"old executable")
        self.assertFalse((self.site / "runtime/install-assets.json").exists())
        self.assertFalse((self.site / "prompts/base-discord.md").exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_retries_same_commit_after_slot_timeout(self):
        self.wsl_fixture()
        self.run_wsl("no-slot", "pool slot unavailable")
        self.assertFalse(self.restarts)
        self.assertNotIn(self.head, self.events)
        self.assertEqual(self.installed.read_bytes(), b"old executable")
        record = json.loads(self.status.read_text())
        self.assertIn("pool slot unavailable after 600s", record["reason"])
        self.run_wsl()
        self.assertEqual(record["attempts"], 2)
        self.assertNotIn("build_failures", record)
        self.assertEqual(self.events.count("slot"), 3)
        self.assertEqual(self.events.count(self.head), 1)
        self.assertEqual(self.restarts, [self.head])
        self.assertFalse(self.status.exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_keeps_installed_build_on_verification_failure(self):
        self.wsl_fixture()
        for fault, reason in (("wrong-run", "identity mismatch"), ("wrong-previous", "identity mismatch"),
                              ("wrong-rollback", "identity mismatch"), ("missing-restore", "restore_backup")):
            with self.subTest(fault=fault):
                self.target = self.wsl_package(fault)
                self.run_wsl(fault, reason)
                self.assertIn(reason, json.loads(self.status.read_text())["reason"])
                self.run_wsl(failure=reason)
                self.assertEqual(self.events.count(self.target), 1)
                self.assertFalse(self.restarts)
                self.assertEqual(self.installed.read_bytes(), b"old executable")

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_rejects_wrong_archive_commit(self):
        self.wsl_fixture()
        self.target = self.wsl_commit("wrong archive")
        self.packages[self.target] = self.packages[self.head]
        self.run_wsl(failure="does not match the publishing commit")
        self.assertFalse(self.restarts)
        self.assertEqual(self.installed.read_bytes(), b"old executable")

    @classmethod
    def setUpClass(cls):
        seed = tempfile.TemporaryDirectory()
        cls.addClassCleanup(seed.cleanup)
        cls.seed = Path(seed.name)
        for name, text in {
            "Cargo.toml": '[package]\nname="agentdesk"\nversion="1.2.3"\n',
            "Cargo.lock": "version = 4\n",
            "routines/lib/shared.js": "module.exports = { enabled: true };\n",
            "routines/timeouts/default.js": "module.exports = 30;\n",
            "routines/queue.js": "module.exports = {};\n",
            "scripts/_defaults.sh": "# defaults\n",
            "scripts/launchd-migrated/operator-only.sh": "exit 1\n",
            "migrations/postgres/0001_initial.sql": "SELECT 1;\n",
        }.items():
            path = cls.seed / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode("utf-8"))
        for relative in runtime_assets.runtime_assets(ROOT):
            path = cls.seed / relative
            if relative in {"routines", "skills"} or (ROOT / relative).is_dir():
                path = path / "contract-fixture.dat"
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists():
                path.write_bytes(b"runtime fixture\n")
        for relative in (".gitattributes", "scripts/runtime-assets.txt", "scripts/install_runtime_assets.py"):
            shutil.copyfile(ROOT / relative, cls.seed / relative)
        for relative in packaging.WSL_ACP:
            (cls.seed / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, cls.seed / relative)
        guide = Path("prompts/agentdesk-runtime-guide.md")
        (cls.seed / guide).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / guide, cls.seed / guide)
        for args in [["init", "-q"], ["add", "."],
                     ["-c", "user.name=Release Test", "-c", "user.email=release@example.invalid",
                      "-c", "maintenance.auto=false", "commit", "-qm", "fixture"]]:
            subprocess.run(["git", "-C", str(cls.seed), *args], check=True, capture_output=True)
        # These local files must never leak into packages, even under assets.
        (cls.seed / "agentdesk.yaml").write_text("private configuration")
        (cls.seed / "routines/operator-local.yaml").write_text("private routine")
        dashboard = cls.seed / "dashboard/dist"
        dashboard.mkdir(parents=True)
        (dashboard / "index.html").write_text("<html>test</html>")

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = shutil.copytree(self.seed, Path(self.temp.name) / "repo")
        self.output = Path(self.temp.name) / "dist"

    def ignore_private_files(self):
        (self.root / ".git/info/exclude").write_text("/agentdesk.yaml\n/routines/operator-local.yaml\n/dashboard/dist/\n")

    def binary(self, system):
        path = Path(self.temp.name) / f"binary-{system}"
        if system == "windows":
            header = bytearray(64)
            header[:2] = b"MZ"
            struct.pack_into("<I", header, 60, 64)
            header += b"PE\0\0" + struct.pack("<H", 0x8664)
        elif system == "darwin":
            header = b"\xcf\xfa\xed\xfe" + struct.pack("<I", 0x0100000C) + bytes(56)
        else:
            header = bytearray(64)
            header[:6] = b"\x7fELF\x02\x01"
            struct.pack_into("<H", header, 18, 62)
        path.write_bytes(header)
        return path

    def read_archive(self, archive):
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as bundle:
                return {n: bundle.read(n) for n in bundle.namelist()}
        with tarfile.open(archive) as bundle:
            return {m.name: bundle.extractfile(m).read() for m in bundle if m.isfile()}

    def test_all_three_platform_layouts_and_manifest_hashes(self):
        guide = (ROOT / "docs/native-installation.md").read_text(encoding="utf-8")
        _, _, adapters = guide.partition("## Install the Claude and Codex connection programs\n")
        adapters = adapters.partition("\n## ")[0]
        linux, windows = ("".join(re.findall(rf"```{shell}\n(.*?)```", adapters, re.S)) for shell in ("sh", "powershell"))
        pins = {Path(name).name for name in packaging.WSL_ACP if name.startswith("sidecars/acp-agents/")}
        for target, system in [("x86_64-pc-windows-msvc", "windows"),
                               ("aarch64-apple-darwin", "darwin"),
                               ("x86_64-unknown-linux-gnu", "linux")]:
            with self.subTest(target=target):
                archive = packaging.package(self.root, self.binary(system), target, self.output)
                files = self.read_archive(archive)
                prefix = archive.name.removesuffix(".tar.gz").removesuffix(".zip") + "/"
                manifest = json.loads(files[prefix + "release-manifest.json"])
                self.assertEqual(manifest["target"], target)
                self.assertEqual(manifest["version"], "1.2.3")
                self.assertTrue(manifest["dashboard_included"])
                self.assertIn("dashboard/dist/index.html", manifest["files"])
                self.assertNotIn("agentdesk.yaml", manifest["files"])
                self.assertNotIn("routines/operator-local.yaml", manifest["files"])
                self.assertFalse(any("/launchd-migrated/" in path for path in files))
                if system == "linux":
                    source = re.search(r"cp -R (\S+) acp-agents\n", linux)
                    self.assertIsNotNone(source, "connection program setup is missing from the guide")
                    self.assertLessEqual({f"{source[1]}/{name}" for name in pins}, set(manifest["files"]))
                elif system == "windows":
                    self.assertIn(r"-LiteralPath .\VERSION", windows)
                    self.assertIn(prefix + "VERSION", files)
                    self.assertIn(prefix + "agentdesk.exe", files)
                    self.assertEqual(set(re.findall(r"'([^']+)'", windows)), pins)
                for relative, digest in manifest["files"].items():
                    self.assertEqual(hashlib.sha256(files[prefix + relative]).hexdigest(), digest)
                runtime = json.loads(files[prefix + "runtime/release-source.json"])
                self.assertEqual(runtime["repo_head"], packaging.git(self.root, "rev-parse", "HEAD").strip())
                self.assertIsInstance(runtime["repo_dirty"], str)
                checksum = (self.output / (archive.name + ".sha256")).read_text()
                self.assertEqual(checksum, f"{packaging.sha256(archive)}  {archive.name}\n")
                self.assertEqual(verification.verify_archive(
                    archive, manifest["repo_head"], "1.2.3", allow_dirty=True), target)
        self.assertEqual(len((self.output / "checksums.txt").read_text().splitlines()), 3)

    @unittest.skipUnless(os.name == "posix", "Unix process groups")
    def test_candidate_waits_for_native_server_writer_before_cleanup(self):
        home = Path(self.temp.name)
        (home / "dcserver").write_text("(sleep 0.5 && touch finished) &\ntouch ready\nwait\n")

        def health():
            if not (home / "ready").exists():
                raise ConnectionRefusedError
            return io.BytesIO(b'{"server_up":true,"db":true,"version":"1.2.3"}')

        with (mock.patch.dict(os.environ, PGBIN="/usr/bin"), mock.patch.object(candidate, "provision"),
              mock.patch.object(candidate, "run"), mock.patch.object(candidate, "HTTPConnection") as http):
            http.return_value.getresponse.side_effect = health
            asyncio.run(candidate.native_start(Path("/bin/sh"), home, candidate.isolated(home)))
        self.assertTrue((home / "finished").exists())

    def test_candidate_failure_reports_command_and_exit_without_child_output(self):
        self.ignore_private_files()
        head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        packaging.package(self.root, self.binary("linux"), verification.LINUX, self.output, profile="release-fast")
        argv = ["verify_release_candidate.py", str(self.output), "--commit", head,
                "--version", "1.2.3", "--target", verification.LINUX]
        error = subprocess.CalledProcessError(23, ["agentdesk", "build-info"], stderr="private-output")
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.dict(os.environ, GITHUB_RUN_ID="712"),
            mock.patch.object(subprocess, "run", side_effect=error),
            mock.patch("sys.stderr", new_callable=io.StringIO) as log,
            mock.patch("sys.stdout", log),
            self.assertRaises(SystemExit) as stopped,
        ):
            candidate.main()
        self.assertEqual(stopped.exception.code, 1)
        self.assertIn("1.2.3 start failed", log.getvalue())
        self.assertIn("agentdesk build-info", log.getvalue())
        self.assertIn("exit=23", log.getvalue())
        self.assertNotIn("private-output", log.getvalue())

    def test_publish_requires_every_candidate_stage_for_the_same_build(self):
        self.ignore_private_files()
        head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        command = [sys.executable, str(ROOT / "scripts/verify_release_artifacts.py"), str(self.output),
                   "--commit", head, "--version", "1.2.3", "--profile", "release-fast"]
        env = dict(os.environ, GITHUB_RUN_ID="712", PREVIOUS_SHA256="b" * 64,
                   ROLLBACK_COMMIT=verification.PREVIOUS_COMMIT)
        for target, system in [("aarch64-apple-darwin", "darwin"), ("x86_64-pc-windows-msvc", "windows"),
                               ("x86_64-unknown-linux-gnu", "linux")]:
            archive = packaging.package(self.root, self.binary(system), target, self.output, profile="release-fast")
            command += ["--target", target]
            stages = [[name, "pass"] for name in ("install", "start", "version")]
            stages += [[name, "pass" if system == "linux" else "not_run"]
                       for name in ("comparison", "environment", "clean_restore", "upgrade_once",
                                    "rollback_guard", "restore_backup")]
            previous = dict(kind="source", commit=verification.PREVIOUS_COMMIT,
                            version=verification.PREVIOUS_VERSION, sha256="b" * 64) if system == "linux" else None
            report = dict(commit=head, version="1.2.3", target=target, sha256=packaging.sha256(archive),
                          run="712", previous=previous, stages=stages,
                          rollback_commit=verification.PREVIOUS_COMMIT if previous else None)
            path = self.output / f"candidate-{target}.json"
            path.write_text(json.dumps(report))
        for change in (None, {"stages": stages[:-1]}, {"stages": stages + stages[-1:]},
                       {"stages": stages[:-1] + [["restore_backup", "cancelled"]]},
                       {"stages": stages[:-1] + [["restore_backup", "failed"]]},
                       {"commit": "0" * 40}, {"target": "aarch64-apple-darwin"}, {"version": "1.2.2"},
                       {"sha256": "a" * 64}, {"run": "711"}, {"previous": None},
                       {"previous": previous | {"sha256": "c" * 64}}, {"rollback_commit": head},
                       {"rollback_commit": None}, {"stages": stages[:3] + stages[4:]}, {}):
            with self.subTest(change=change):
                if change is None:
                    path.unlink()
                else:
                    path.write_text(json.dumps(report | change))
                result = subprocess.run(command, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, int(change != {}), result.stderr)
                if change != {}:
                    self.assertIn("1.2.3", result.stderr)
        path.write_text(json.dumps(report | {"rollback_commit": head}))
        result = subprocess.run(command, env=env | {"ROLLBACK_COMMIT": head}, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_packaged_source_provenance_requires_matching_ci_and_binary(self):
        self.ignore_private_files()
        head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        lock = hashlib.sha256(subprocess.check_output(
            ["git", "--no-replace-objects", "-C", str(self.root), "show", f"{head}:Cargo.lock"],
            timeout=5)).hexdigest()
        target = "x86_64-pc-windows-msvc"
        binary = self.binary("windows")
        identity = Path(self.temp.name) / "source-record.json"
        ci = dict(head_sha=head, head_branch="main", status="completed",
                  conclusion="success", id=81011, run_attempt=3)
        for label, run, source, expected in (
            ("verified", ci, head, (81011, 3, lock)),
            ("wrong commit", {**ci, "head_sha": "0" * 40}, head, (None, None, lock)),
            ("failed run", {**ci, "conclusion": "failure"}, head, (None, None, lock)),
            ("wrong branch", {**ci, "head_branch": "elsewhere"}, head, (None, None, lock)),
            ("invalid attempt", {**ci, "run_attempt": True}, head, (None, None, lock)),
            ("missing run", None, head, (None, None, lock)),
            ("wrong binary source", ci, "0" * 40, (None, None, None)),
        ):
            with self.subTest(label=label), mock.patch.dict(os.environ, {"AGENTDESK_RELEASE_CI_RUN": json.dumps(run)}):
                identity.write_text(json.dumps(release_source.record(binary, source, target)))
                archive = packaging.package(self.root, binary, target, self.output, source_record=identity)
                files = self.read_archive(archive)
                prefix = archive.stem + "/"
                for name in ("release-manifest.json", "runtime/release-source.json"):
                    manifest = json.loads(files[prefix + name])
                    self.assertEqual(manifest["repo_head"], head)
                    self.assertEqual(tuple(manifest[key] for key in
                                           ("ci_run_id", "ci_run_attempt", "cargo_lock_sha256")), expected)
                self.assertNotIn(prefix + "Cargo.lock", files)
                self.assertEqual(verification.verify_archive(archive, head, "1.2.3"), target)

    def test_ci_lookup_requires_the_exact_successful_main_run(self):
        head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        ci = dict(head_sha=head, head_branch="main", status="completed",
                  conclusion="success", id=81011, run_attempt=3)
        rows = [{**ci, "head_sha": "0" * 40}, {**ci, "status": "in_progress"}, ci]
        with mock.patch.object(packaging.subprocess, "check_output",
                               return_value=json.dumps({"workflow_runs": rows}).encode()) as api:
            self.assertEqual(packaging.ci_main_run(self.root, head), ci)
        args = api.call_args.args[0]
        self.assertIn("repos/{owner}/{repo}/actions/workflows/ci-main.yml/runs", args)
        self.assertIn(f"head_sha={head}", args)
        self.assertIn("branch=main", args)
        self.assertIn("status=success", args)
        with mock.patch.object(packaging.subprocess, "check_output", side_effect=subprocess.TimeoutExpired("gh", 10)):
            self.assertIsNone(packaging.ci_main_run(self.root, head))

    def test_publishing_rejects_a_different_build_profile(self):
        target = "x86_64-pc-windows-msvc"
        archive = packaging.package(self.root, self.binary("windows"), target, self.output, profile="release-fast")
        head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        self.assertEqual(verification.verify_archive(archive, head, "1.2.3", allow_dirty=True, profile="release-fast"), target)
        with self.assertRaisesRegex(ValueError, "build profile"):
            verification.verify_archive(archive, head, "1.2.3", allow_dirty=True, profile="release")

    def test_verify_release_cli_publishes_checksums_only_for_intact_archives(self):
        self.ignore_private_files()
        command = [sys.executable, str(ROOT / "scripts/verify_release_artifacts.py"), str(self.output),
                   "--commit", packaging.git(self.root, "rev-parse", "HEAD").strip(), "--version", "1.2.3"]
        for target, system in [("x86_64-pc-windows-msvc", "windows"), ("x86_64-unknown-linux-gnu", "linux")]:
            archive = packaging.package(self.root, self.binary(system), target, self.output)
            command += ["--target", target]
        checksums = self.output / "checksums.txt"
        intact, expected = archive.read_bytes(), checksums.read_bytes()
        checksums.unlink()
        for content, outcome in [(intact + b"corrupt", (1, True, False)), (intact, (0, False, True))]:
            archive.write_bytes(content)
            result = subprocess.run(command, capture_output=True, text=True, check=False)
            self.assertEqual((result.returncode, "archive checksum mismatch" in result.stderr, checksums.exists()), outcome)
        self.assertEqual(checksums.read_bytes(), expected)

    def test_dashboard_exclusion_is_explicit_and_missing_dashboard_fails(self):
        binary = self.binary("windows")
        archive = packaging.package(self.root, binary, "x86_64-pc-windows-msvc", self.output, False)
        self.assertFalse(any("/dashboard/" in n for n in self.read_archive(archive)))
        (self.root / "dashboard/dist/index.html").unlink()
        with self.assertRaisesRegex(ValueError, "dashboard/dist/index.html"):
            packaging.package(self.root, binary, "x86_64-pc-windows-msvc", self.output)

    def test_wrong_binary_target_is_rejected_before_archive_is_written(self):
        with self.assertRaisesRegex(ValueError, "format/architecture"):
            packaging.package(self.root, self.binary("linux"), "x86_64-pc-windows-msvc", self.output)
        self.assertFalse(self.output.exists())

    def test_publish_rejects_dirty_checkout_wrong_commit_and_corrupt_archive(self):
        archive = packaging.package(self.root, self.binary("windows"), "x86_64-pc-windows-msvc", self.output)
        head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        with self.assertRaisesRegex(ValueError, "dirty checkout"):
            verification.verify_archive(archive, head, "1.2.3")
        with self.assertRaisesRegex(ValueError, "source/version"):
            verification.verify_archive(archive, "0" * 40, "1.2.3", allow_dirty=True)
        with archive.open("ab") as stream:
            stream.write(b"corrupt")
        with self.assertRaisesRegex(ValueError, "archive checksum"):
            verification.verify_archive(archive, head, "1.2.3", allow_dirty=True)

    def test_publish_rejects_missing_and_modified_runtime_files(self):
        for corrupt in ["missing", "modified"]:
            with self.subTest(corrupt=corrupt):
                archive = packaging.package(self.root, self.binary("windows"), "x86_64-pc-windows-msvc", self.output)
                files = self.read_archive(archive)
                entry = "agentdesk-windows-x86_64/dashboard/dist/index.html"
                if corrupt == "missing":
                    del files[entry]
                else:
                    files[entry] = b"unexpected replacement"
                with zipfile.ZipFile(archive, "w") as bundle:
                    for name, content in files.items():
                        bundle.writestr(name, content)
                (self.output / (archive.name + ".sha256")).write_text(
                    f"{packaging.sha256(archive)}  {archive.name}\n")
                with self.assertRaisesRegex(ValueError, "contents differ|runtime file checksum"):
                    verification.verify_archive(archive, packaging.git(self.root, "rev-parse", "HEAD").strip(),
                                                "1.2.3", allow_dirty=True)

    def test_asset_link_cannot_escape_package_source_boundary(self):
        outside = Path(self.temp.name) / "operator-secret"
        outside.write_text("do not package")
        with self.assertRaisesRegex(ValueError, "outside"):
            packaging.copy_file(outside, self.output / "leak", self.root)
        self.assertFalse(self.output.exists())

    def install_assets(self, source, destination, helper=None, contract=None):
        command = [sys.executable, str(helper or source / "scripts/install_runtime_assets.py"),
                   str(source), str(destination)]
        if contract is not None:
            command.extend(["--contract", str(contract)])
        result = subprocess.run(
            command,
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def unpack_darwin_release(self):
        archive = packaging.package(self.root, self.binary("darwin"), "aarch64-apple-darwin", self.output)
        release = Path(self.temp.name) / "unpacked"
        prefix = "agentdesk-darwin-aarch64/"
        for name, content in self.read_archive(archive).items():
            path = release / name.removeprefix(prefix)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        return release

    def test_installed_runtime_guide_covers_discord_delivery_and_session_controls(self):
        destination = Path(self.temp.name) / "install"
        self.install_assets(self.unpack_darwin_release(), destination)
        guide = (destination / "prompts/agentdesk-runtime-guide.md").read_text(encoding="utf-8")
        self.assertLessEqual(len(guide), 2_000)
        self.assertIn(
            'agentdesk discord-sendfile "<filepath>" --channel {{channel_id}} --key {{sendfile_key}}',
            guide,
        )
        values = {
            "{{#if agent.id}}{{agent.id}}{{else}}ID{{/if}}": "a" * 32,
            "{{channel_id}}": str(2**64 - 1),
            "{{sendfile_key}}": "discord_" + "x" * 16,
            "{{private_images}}": "/Users/" + "a" * 40 + "/Library/Application Support/AgentDesk/runtime/private_images",
            "{{bot.name}}": "p" * 32,
            "{{bot.command}}": "command",
            "{{bot.notify}}": "notify",
        }
        rendered = guide
        for name, value in values.items():
            self.assertIn(name, guide)
            rendered = rendered.replace(name, value)
        self.assertNotIn("{{", rendered)
        self.assertLessEqual(len("[AgentDesk Runtime Guide]\n" + rendered), 2_000,
                             f"guide including header (template {len(guide)}, bound body {len(rendered)})")

        text = " ".join(guide.casefold().split())
        self.assertIn("키 비공개", text)
        self.assertRegex(text, r"결과 이미지[^.]*자동 첨부[^.]*재전송 금지")
        self.assertIn("사용자 요청 시 자기 채널만 제어", text)

    def test_source_and_release_install_every_packaged_contract_asset(self):
        release = self.unpack_darwin_release()
        expected = set(packaging.git(self.root, "ls-files", "-z", "--", *runtime_assets.runtime_assets(self.root)).split("\0")) - {""}
        for source in (self.root, release):
            with self.subTest(source=source):
                destination = Path(self.temp.name) / (source.name + "-install")
                self.install_assets(source, destination)
                guide = Path("prompts/agentdesk-runtime-guide.md")
                self.assertEqual((destination / guide).read_bytes(), (ROOT / guide).read_bytes())
                ledger = json.loads((destination / "runtime/install-assets.json").read_text())
                self.assertEqual(set(ledger), expected)
                for relative in expected:
                    self.assertEqual((destination / relative).read_bytes(), (source / relative).read_bytes())
                self.assertFalse((destination / "routines/operator-local.yaml").exists())

    def test_old_release_uses_external_helper_contract_and_preserves_operator_edits(self):
        archive = packaging.package(self.root, self.binary("darwin"), "aarch64-apple-darwin", self.output)
        release = Path(self.temp.name) / "old-release"
        prefix = "agentdesk-darwin-aarch64/"
        bootstrap = {"scripts/runtime-assets.txt", "scripts/install_runtime_assets.py"}
        for name, content in self.read_archive(archive).items():
            relative = name.removeprefix(prefix)
            if relative in bootstrap:
                continue
            path = release / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        destination = Path(self.temp.name) / "old-release-install"
        operator = destination / "routines/operator.js"
        operator.parent.mkdir(parents=True)
        operator.write_text("operator routine")
        helper = ROOT / "scripts/install_runtime_assets.py"
        contract = ROOT / "scripts/runtime-assets.txt"
        self.install_assets(release, destination, helper=helper, contract=contract)
        expected = set(packaging.git(self.root, "ls-files", "-z", "--",
                                    *runtime_assets.runtime_assets(self.root)).split("\0")) - {""} - bootstrap
        ledger = destination / "runtime/install-assets.json"
        self.assertEqual(set(json.loads(ledger.read_text())), expected)
        owned = "routines/lib/shared.js"
        edited = destination / "routines/queue.js"
        edited.write_text("operator edit")
        (release / owned).write_text("module.exports = { updated: true };\n")
        (release / "routines/queue.js").write_text("upstream edit")
        self.install_assets(release, destination, helper=helper, contract=contract)
        self.assertEqual((destination / owned).read_bytes(), (release / owned).read_bytes())
        self.assertEqual(edited.read_text(), "operator edit")
        self.assertEqual(operator.read_text(), "operator routine")
        for relative in bootstrap:
            self.assertFalse((release / relative).exists())
            self.assertFalse((destination / relative).exists())

    def test_reinstall_updates_owned_assets_and_preserves_operator_files_and_links(self):
        destination = Path(self.temp.name) / "install"
        private = {
            "config/agentdesk.yaml": "operator config",
            "credentials/token": "operator credential",
            "workspaces/example/file": "operator workspace",
            "routines/operator.js": "operator routine",
        }
        for relative, content in private.items():
            path = destination / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
        self.install_assets(self.root, destination)
        edited = destination / "routines/queue.js"
        edited.write_text("operator edit")
        private["routines/queue.js"] = "operator edit"
        owned = "routines/lib/shared.js"
        (self.root / owned).write_text("module.exports = { updated: true };\n")
        (self.root / "routines/queue.js").write_text("upstream change")
        outside = Path(self.temp.name) / "outside"
        outside.mkdir()
        (outside / "default.js").write_text("operator symlink target")
        timeout = destination / "routines/timeouts"
        shutil.rmtree(timeout)
        timeout.symlink_to(outside, target_is_directory=True)
        result = self.install_assets(self.root, destination)
        self.assertIn("Preserved operator asset", result.stdout)
        self.assertEqual((destination / owned).read_bytes(), (self.root / owned).read_bytes())
        for relative, content in private.items():
            self.assertEqual((destination / relative).read_text(), content)
        self.assertTrue(timeout.is_symlink())
        self.assertEqual((outside / "default.js").read_text(), "operator symlink target")
        ledger = destination / "runtime/install-assets.json"
        saved = ledger.read_bytes()
        ledger.unlink()
        ledger.symlink_to(outside / "ledger")
        failure = subprocess.run([sys.executable, str(self.root / "scripts/install_runtime_assets.py"),
                                  str(self.root), str(destination)], capture_output=True, text=True)
        self.assertNotEqual(failure.returncode, 0)
        self.assertIn("ledger is linked", failure.stderr)
        self.assertFalse((outside / "ledger").exists())
        self.assertTrue(saved)


if __name__ == "__main__":
    unittest.main()
