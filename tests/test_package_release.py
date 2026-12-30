"""Exercise real zip/tar artifacts, not copies of packaging implementation."""
from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import textwrap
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


class ReleasePackagingTests(unittest.TestCase):
    def test_release_dispatch_platforms_and_publish_boundary(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        validation = textwrap.dedent(workflow.split("python - <<'PY'\n", 1)[1].split("\n          PY", 1)[0])
        output = Path(self.temp.name) / "outputs"

        def dispatch(**inputs):
            output.write_text("")
            result = subprocess.run([sys.executable, "-c", validation], cwd=ROOT, capture_output=True, text=True,
                                    env={**os.environ, "GITHUB_EVENT_NAME": "workflow_dispatch",
                                         "GITHUB_OUTPUT": str(output), "REQUEST_PUBLISH": "false",
                                         "REQUEST_LINUX_ONLY": "false", **inputs})
            return result, dict(row.split("=", 1) for row in output.read_text().splitlines())

        for inputs, expected in [({}, "false"), ({"REQUEST_LINUX_ONLY": "true"}, "true")]:
            result, data = dispatch(**inputs)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(data["publish"], "false")
            self.assertEqual(data["linux_only"], expected)
        result, data = dispatch(REQUEST_LINUX_ONLY="true", REQUEST_PUBLISH="true")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("linux_only", result.stderr)
        self.assertFalse(data)

    def wsl_fixture(self):
        self.ignore_private_files()
        self.head = packaging.git(self.root, "rev-parse", "HEAD").strip()
        linux = verification.LINUX
        binary = self.binary("linux")
        witness = release_source.sidecar(binary)
        release_source.write(witness, release_source.record(binary, self.head, linux))
        self.archive = packaging.package(self.root, binary, linux, self.output, profile="release-fast", source_record=witness)
        stages = verification.NATIVE + verification.PREPARATION + verification.SCENARIOS
        report = dict(commit=self.head, version="1.2.3", target=linux, sha256=packaging.sha256(self.archive),
                      run="712", previous=verification.previous_source("b" * 64), rollback_commit=verification.PREVIOUS_COMMIT,
                      stages=[[name, "pass"] for name in stages])
        (self.output / f"candidate-{linux}.json").write_text(json.dumps(report))
        self.site = Path(self.temp.name) / "release"
        self.installed = self.site / "bin/agentdesk"
        self.installed.parent.mkdir(parents=True)
        self.installed.write_bytes(b"old executable")
        self.old = "a" * 40
        release_source.write(release_source.sidecar(self.installed), release_source.record(self.installed, self.old, linux))
        self.status = self.site / "runtime/wsl-follow.json"
        (self.root / "scripts/_defaults.sh").write_text("prior defaults")
        runtime_assets.install(self.root, self.site)
        (self.site / "defaults.json").write_text("operator")
        self.ledger = self.site / "runtime/install-assets.json"
        self.prior = self.ledger.read_bytes()
        self.target = self.head
        self.build = dict(source_sha=self.old, boot_id="first", target=linux)
        self.events, self.refs, self.restarts = [], {}, []
        self.fault = None

    def wsl_call(self, args, **kwargs):
        cmd = Path(args[0]).name
        if cmd == "systemd-notify":
            self.events.append(args[1])
            return ""
        if cmd == "agentdesk" and args[1] != "restart-dcserver":
            self.assertEqual(args[1:3], ("api", "GET"))
            path = args[3]
            if path == "/api/health/detail":
                self.assertNotIn("AGENTDESK_API_URL", kwargs["env"])
                if self.build["source_sha"] == self.head:
                    if self.fault == "unstable" and "refused" not in self.events:
                        self.events.append("refused")
                        raise subprocess.CalledProcessError(1, args)
                    busy = self.fault == "registration" and self.events[-1] == "restart"
                    self.events.append("rollback-turn" if busy else "registered")
                    return dict(boot_incarnation=self.build["boot_id"], running_binary=dict(binary_digest=self.build["sha256"]),
                                global_active=int(busy), global_finalizing=0, providers=[])
                if self.fault == "busy" and self.installed.read_bytes() != b"old executable" and "late" not in self.events:
                    self.events.append("late")
                    return dict(global_active=1, global_finalizing=0, providers=[])
                busy = self.fault == "busy" and "turn" not in self.events
                self.events.append("turn" if busy else "idle")
                return dict(global_active=0, global_finalizing=0, providers=[dict(runtime_state_complete=True, active_turns=int(busy))])
            remote = "AGENTDESK_API_URL" in kwargs["env"]
            if remote:
                self.assertEqual(kwargs["env"]["AGENTDESK_API_URL"], "https://hub.invalid")
            if self.fault == "registration" and len(self.restarts) == 3 and remote:
                raise subprocess.CalledProcessError(1, args)
            if path == "/api/decision-inbox?status=open&limit=1":
                card = self.fault in ("boot", "cached-boot") or self.fault == "busy" and "card" not in self.events
                if card:
                    self.events.append("card")
                return dict(open_count=int(card))
            self.assertEqual(path, "/api/cluster/nodes")
            nodes = [dict(instance_id=name, status="online", running_build=dict(source_sha=self.target))
                     for name in ("mac1", "mac2")]
            if self.fault == "power-loss" and self.installed.read_bytes() != b"old executable":
                raise SystemExit("power loss")
            if self.fault == "unstable":
                if "hub-down" not in self.events:
                    self.events.append("hub-down")
                    raise subprocess.TimeoutExpired(args, 15)
                if "idle" in self.events and "mac-down" not in self.events:
                    self.events.append("mac-down")
                    nodes[0]["status"] = "offline"
                if self.restarts and "hub-restarting" not in self.events:
                    self.events.append("hub-restarting")
                    raise subprocess.CalledProcessError(1, args)
            online = self.fault not in ("boot", "cached-boot") or self.restarts
            nodes.append(dict(instance_id="wsl", status="online" if online else "offline",
                              active_session_count=int(not online), running_build=self.build))
            return dict(nodes=nodes)
        if cmd == "systemctl" and args[2] == "show":
            self.assertEqual(args[3:5], ("--property=MainPID", "--value"))
            return 123
        if cmd in ("agentdesk", "systemctl"):
            if self.fault in ("boot", "cached-boot"):
                self.assertEqual(cmd, "systemctl")
                self.assertEqual(args[-1], "agentdesk-dcserver.service")
                self.assertEqual(args[2], "start" if self.fault == "cached-boot" else "restart")
                self.events.append(args[2])
            else:
                self.assertEqual((cmd, *args[1:]), ("agentdesk", "restart-dcserver"))
                self.events.append("restart")
            record = release_source.verified(release_source.sidecar(self.installed), self.installed)
            if record["source_sha"] == self.old:
                self.assertEqual(self.ledger.read_bytes(), self.prior)
                self.assertEqual((self.site / "scripts/_defaults.sh").read_text(), "prior defaults")
            self.restarts.append(record["source_sha"])
            boot = "first" if self.fault == "registration" and len(self.restarts) == 1 else str(len(self.restarts))
            self.build = dict(record, boot_id=boot)
            return ""
        if cmd == "git":
            if args[1] != "init":
                ref = args[-1].removeprefix(":")
                self.assertIn("--force-with-lease=" + ref + ":" + self.refs[ref], args)
                self.refs.pop(ref)
                self.events.append("delete")
            return ""
        self.assertEqual(cmd, "gh")
        if args[1] == "run":
            self.assertEqual(args[3], "712")
            self.events.append(args[2])
            if args[2] == "watch":
                self.assertIn("--exit-status", args)
                if self.fault in ("cancel", "disconnected"):
                    raise subprocess.CalledProcessError(1, args)
                if self.fault == "twice" and self.requested == "c" * 40:
                    self.target = "d" * 40
                elif self.fault != "moved":
                    self.target = self.head
            else:
                self.assertEqual(args[2], "download")
                shutil.copytree(self.output, args[args.index("--dir") + 1], dirs_exist_ok=True)
            return ""
        path = args[4].removeprefix("repos/itismyfield/AgentDesk/")
        repo = dict(full_name="itismyfield/AgentDesk")
        row = dict(repository=repo, head_repository=repo, name="Release", path=".github/workflows/release.yml",
                   id=712, status="completed", conclusion="success", event="workflow_dispatch", head_sha=self.head)
        if path.startswith("compare/"):
            return dict(status="behind" if self.fault == "older" and path.endswith(self.head) else "ahead")
        if path.startswith("actions/workflows/release.yml/runs?"):
            return dict(workflow_runs=[row] if self.fault in ("reuse", "cached-boot") else [])
        if path.startswith("actions/runs/712/artifacts?"):
            return dict(artifacts=[dict(name="agentdesk-" + verification.LINUX, expired=False)])
        if path == "actions/runs/712":
            if self.fault == "disconnected":
                row.update(status="in_progress", conclusion=None)
            if self.fault == "cancel":
                row.update(conclusion="cancelled")
            return dict(row, head_branch=self.branch, head_sha=self.old if self.fault == "wrong-run" else self.requested)
        if path.startswith("git/matching-refs/"):
            if self.fault == "interrupted":
                raise subprocess.CalledProcessError(1, args)
            if self.fault == "moved":
                self.refs["refs/heads/" + self.branch] = self.old
            return [dict(ref=key, object=dict(sha=value)) for key, value in self.refs.items()]
        payload = json.loads(kwargs["input"])
        if path == "git/refs":
            self.events.append("create")
            if self.fault == "permission":
                raise subprocess.CalledProcessError(1, args, stderr="HTTP 403")
            self.assertEqual(payload["sha"], self.target)
            self.refs[payload["ref"]] = payload["sha"]
            return payload
        self.assertEqual(path, "actions/workflows/release.yml/dispatches")
        self.assertEqual(payload["inputs"], dict(publish=False, linux_only=True))
        self.branch = payload["ref"]
        self.requested = self.refs["refs/heads/" + self.branch]
        self.events.append(self.requested)
        if self.fault == "dispatch":
            raise subprocess.CalledProcessError(1, args)
        return dict(workflow_run_id=712)

    def run_wsl(self, fault=None, failure=None):
        self.fault = fault
        script = ROOT / "scripts/wsl-follow-release.sh"
        program = script.read_text().split("<<'PY'\n", 1)[1].rsplit("\nPY", 1)[0]
        env = dict(AGENTDESK_ROOT_DIR=str(self.site), AGENTDESK_WSL_HUB_URL="https://hub.invalid",
                   AGENTDESK_WSL_MACS="mac1 mac2", AGENTDESK_WSL_NODE_ID="wsl")
        if fault in ("boot", "cached-boot"):
            env["NOTIFY_SOCKET"] = "/fixture"

        def command(args, **kwargs):
            result = self.wsl_call(args, **kwargs)
            return subprocess.CompletedProcess(args, 0, stdout=json.dumps(result))

        with (mock.patch.dict(os.environ, env, clear=True), mock.patch.object(sys, "argv", ["-", str(script.parent)]),
              mock.patch.object(sys, "path", sys.path.copy()), mock.patch.object(sys, "stderr", io.StringIO()),
              mock.patch("time.sleep", side_effect=[None] * 100), mock.patch.object(subprocess, "run", command)):
            if failure:
                with self.assertRaisesRegex(SystemExit, failure):
                    exec(compile(program, str(script), "exec"), {})
            else:
                exec(compile(program, str(script), "exec"), {})

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_busy_then_idempotent(self):
        self.wsl_fixture()
        self.run_wsl("busy")
        self.assertLess(self.events.index("watch"), self.events.index("download"))
        self.assertLess(self.events.index("card"), self.events.index("restart"))
        self.assertLess(self.events.index("turn"), self.events.index("idle"))
        self.assertLess(self.events.index("idle"), self.events.index("late"))
        self.assertEqual(self.events[self.events.index("restart") - 1], "idle")
        self.assertEqual((self.site / "scripts/_defaults.sh").read_text(), "# defaults\n")
        self.assertEqual((self.site / "defaults.json").read_text(), "operator")
        self.assertNotEqual(self.ledger.read_bytes(), self.prior)
        self.assertFalse(self.refs)
        self.assertEqual(self.restarts, [self.head])
        self.assertEqual(self.installed.read_bytes(), self.binary("linux").read_bytes())
        self.assertEqual(json.loads((self.site / "runtime/release-source.json").read_text())["repo_head"], self.head)
        self.events.clear()
        self.run_wsl()
        self.assertEqual(self.events, [])
        self.assertFalse(self.status.exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_rechecks_target_before_download(self):
        self.wsl_fixture()
        self.target = "c" * 40
        self.run_wsl("twice")
        self.assertIn("c" * 40, self.events)
        self.assertIn("d" * 40, self.events)
        self.assertLess(self.events.index(self.head), self.events.index("download"))
        self.assertFalse(self.refs)
        self.assertEqual(self.events.count("download"), 1)
        self.assertEqual(self.restarts, [self.head])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_resumes_in_progress_run_after_disconnect(self):
        self.wsl_fixture()
        self.run_wsl("disconnected", "watch")
        self.run_wsl()
        self.assertEqual(self.events.count("create"), 1)
        self.assertEqual(self.events.count("watch"), 3)
        self.assertFalse(self.refs)
        self.assertEqual(self.restarts, [self.head])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_retries_hub_and_registration_probes(self):
        self.wsl_fixture()
        self.run_wsl("unstable")
        for event in ("hub-down", "mac-down", "hub-restarting", "refused"):
            self.assertIn(event, self.events)
        self.assertEqual(self.restarts, [self.head])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_cached_offline_boot_with_permanent_card(self):
        self.wsl_fixture()
        self.run_wsl("cached-boot")
        self.assertEqual(self.restarts, [self.head])
        self.assertLess(self.events.index("download"), self.events.index("--ready"))
        self.assertLess(self.events.index("--ready"), self.events.index("start"))
        self.assertNotIn("card", self.events)

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_boot_releases_server_before_build_wait(self):
        self.wsl_fixture()
        self.run_wsl("boot")
        self.assertEqual(self.restarts, [self.head])
        self.assertLess(self.events.index("--ready"), self.events.index("watch"))
        self.assertNotIn("card", self.events)
        self.run_wsl()
        self.assertEqual(self.restarts, [self.head])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_rejects_corruption_and_downgrade(self):
        self.wsl_fixture()
        self.run_wsl("older", "downgrade")
        self.assertFalse(self.events)
        self.archive.write_bytes(self.archive.read_bytes() + b"changed")
        self.run_wsl("reuse", "checksum mismatch")
        self.assertEqual(self.events, ["download", "download"])
        self.assertEqual(json.loads(self.status.read_text())["attempts"], 2)
        self.assertEqual(self.installed.read_bytes(), b"old executable")

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_restores_on_stale_registration(self):
        self.wsl_fixture()
        self.run_wsl("registration", "did not register")
        self.assertEqual(self.restarts, [self.head, self.old] * 2)
        self.assertEqual(self.events.count("rollback-turn"), 2)
        self.assertEqual(self.ledger.read_bytes(), self.prior)
        self.assertEqual((self.site / "scripts/_defaults.sh").read_text(), "prior defaults")
        self.assertEqual((self.site / "defaults.json").read_text(), "operator")
        self.assertEqual(self.installed.read_bytes(), b"old executable")
        self.assertFalse((self.site / "runtime/release-source.json").exists())
        self.assertIn("did not register", json.loads(self.status.read_text())["reason"])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_recovers_interrupted_installation(self):
        self.wsl_fixture()
        self.run_wsl("power-loss", "power loss")
        self.assertFalse(self.restarts)
        self.assertNotEqual(self.ledger.read_bytes(), self.prior)
        (self.site / "routines/queue.js").write_text("operator edit during interruption")
        self.run_wsl("reuse")
        self.assertEqual(self.restarts, [self.old, self.head])
        self.assertEqual((self.site / "routines/queue.js").read_text(), "operator edit during interruption")
        self.assertFalse((self.site / "bin/.wsl-previous").exists())

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_cleanup_on_denial_cancel_and_next_boot(self):
        self.wsl_fixture()
        self.run_wsl("permission", "existing gh login")
        self.assertEqual(self.events, ["create"])
        self.run_wsl("cancel", "watch")
        self.assertFalse(self.refs)
        self.assertEqual(self.events.count("delete"), 2)
        self.run_wsl("dispatch", "dispatches")
        self.assertFalse(self.refs)
        self.run_wsl("wrong-run", "release run mismatch")
        self.assertFalse(self.refs)
        self.assertNotIn("download", self.events)
        self.run_wsl("interrupted", "matching-refs")
        self.assertEqual(len(self.refs), 1)
        self.refs["refs/heads/operator"] = self.head
        self.run_wsl("reuse")
        self.assertEqual(self.refs, {"refs/heads/operator": self.head})
        self.assertEqual(self.restarts, [self.head])

    @unittest.skipUnless(sys.platform == "linux", "WSL")
    def test_wsl_follow_preserves_moved_ref_and_rejects_wrong_archive_commit(self):
        self.wsl_fixture()
        self.target = "c" * 40
        self.run_wsl("moved", "does not match the publishing commit")
        self.assertEqual(self.refs["refs/heads/" + self.branch], self.old)
        self.assertNotIn("delete", self.events)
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
            path.write_text(text, encoding="utf-8")
        for relative in runtime_assets.runtime_assets(ROOT):
            path = cls.seed / relative
            if relative in {"routines", "skills"} or (ROOT / relative).is_dir():
                path = path / "contract-fixture.dat"
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists():
                path.write_text("runtime fixture\n", encoding="utf-8")
        for relative in ("scripts/runtime-assets.txt", "scripts/install_runtime_assets.py"):
            shutil.copyfile(ROOT / relative, cls.seed / relative)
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
