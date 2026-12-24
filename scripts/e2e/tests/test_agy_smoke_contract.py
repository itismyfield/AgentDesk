import json
import os
from pathlib import Path
import subprocess
import sys
from unittest import mock

from scripts.e2e.tests import test_agy_cell as fx
from scripts.dev_instance.driver_admission import Admission
from scripts.e2e.agy_cell import driver, instance, scenario
from scripts.e2e.continuous import plan, release_host, runner
from scripts.e2e.continuous.store import read_json


class AgySmokeContract(fx.CellFixture):
    def test_ensure_pipes_credentials_and_refuses_an_unclean_head_before_prepare(self):
        source, health = self.deployed()
        config, calls, pipes = instance.load_config(self.config), [], []
        replies = {"rev-parse": fx.HEAD + "\n", "status": "", "prepare": '{"instance_id": "u1"}',
                   "validate": '{"status": "DECLARATION_VALID"}'}
        def execute(argv, timeout, env=None, cwd=None):
            calls.append([str(part) for part in argv])
            if "prepare" in argv:
                self.assertEqual((Path(env["PATH"].split(os.pathsep)[0]) / "agentdesk").read_bytes(), source.read_bytes())
            return next((value for key, value in replies.items() if key in map(str, argv)), "")
        self.assertEqual(instance.ensure(config, fx.HEAD, execute=execute, pipe=lambda *a: pipes.append(a)), "u1")
        self.assertFalse(any("cargo" in call for call in calls))
        image = self.root / "worktree/target/debug/agentdesk"
        self.assertEqual(image.read_bytes(), source.read_bytes())
        self.assertTrue(os.access(image, os.X_OK))
        self.assertNotEqual(image.stat().st_ino, source.stat().st_ino)
        health.assert_called()
        receipt = read_json(config["state_dir"] / "instance.json", {})
        self.assertEqual(receipt["binary_sha256"], fx.release_source.digest(source))
        self.assertEqual([source for source, _, _ in pipes],
                         [["agent-op", "read", fx.fixture_credential_ref(name)]
                          for name in ("antigravity_bot_token", "command_bot_token", "gemini_api_key", "notify_bot_token")])
        self.assertTrue(all("op://" not in " ".join(call) for call in calls))
        self.assertEqual(pipes[0][2]["PATH"].split(":")[0], str(self.root / "worktree/target/debug"))

        prepares = lambda: sum("prepare" in call for call in calls)
        instance.ensure(config, fx.HEAD, execute=execute, pipe=lambda *a: None)
        self.assertEqual(prepares(), 1)
        for refs in ({**config["credentials"], "gemini_api_key": fx.fixture_credential_ref("replacement-field")},
                     {k: v for k, v in config["credentials"].items() if k != "gemini_api_key"}):
            instance.ensure({**config, "credentials": refs}, fx.HEAD, execute=execute, pipe=lambda *a: None)
        self.assertEqual(prepares(), 3)
        replies["status"] = " M dirty\n"
        (self.root / "state/instance.json").unlink()
        calls.clear()
        with self.assertRaises(instance.InstanceError):
            instance.ensure(config, fx.HEAD, execute=execute, pipe=lambda *a: None)
        self.assertFalse(any("prepare" in call for call in calls))
        with self.assertRaises(instance.InstanceError):
            instance.ensure(config, "HEAD", execute=execute)

    def test_missing_or_mismatched_deployment_skips_without_preparing_even_a_cached_head(self):
        source, health = self.deployed()
        config = instance.load_config(self.config)
        replies = {"rev-parse": fx.HEAD, "status": "", "prepare": '{"instance_id": "u1"}',
                   "validate": '{"status":"DECLARATION_VALID"}'}
        def execute(argv, *args, **kwargs):
            return next(replies[key] for key in replies if key in argv)
        self.assertEqual(instance.ensure(config, fx.HEAD, execute=execute, pipe=lambda *args: None), "u1")
        for label, reason in (("unknown", "DEPLOYED_BINARY_UNVERIFIED"), ("other", "DEPLOYED_HEAD_MISMATCH"),
                              ("corrupt", "DEPLOYED_BINARY_UNVERIFIED"), ("unobserved", "DEPLOYED_HEAD_UNAVAILABLE")):
            with self.subTest(label=label):
                source.write_bytes(b"deployed executable")
                metadata = fx.release_source.sidecar(source)
                if label == "unknown":
                    metadata.unlink()
                else:
                    sha = "b" * 40 if label == "other" else fx.HEAD
                    fx.release_source.write(metadata, fx.release_source.record(source, sha, "test-target"))
                if label == "corrupt":
                    source.write_bytes(b"changed")
                if label == "unobserved":
                    health.return_value = {"release_source": {}}
                request = f"deploy-{label}"
                self.assertEqual(instance.enqueue(self.config, request, fx.HEAD)["status"], "SUBMITTED")
                with (
                    mock.patch.object(instance.subprocess, "run", side_effect=AssertionError("unexpected command")),
                    mock.patch.object(driver.release_host, "tick", return_value={"status": "IDLE"}),
                ):
                    result = driver.tick(self.config)
                    scheduled = driver.run(self.config, fx.HEAD, "r1", inherited=lambda: None)
                stored = read_json(config["state_dir"] / f"results/{request}.json", {})
                self.assertEqual((result["deploy"]["status"], stored["head"], stored["reason"], stored["transmissions"]),
                                 ("SKIPPED", fx.HEAD, reason, 0))
                self.assertEqual((scheduled["status"], scheduled["reason"], scheduled["transmissions"]), ("DEFERRED_DEPLOY", reason, 0))

    def test_changed_release_during_staging_preserves_the_last_verified_image(self):
        source, _ = self.deployed()
        target = self.root / "worktree/target/debug/agentdesk"
        image, digest = instance.deployed_image(instance.load_config(self.config), fx.HEAD)
        target.parent.mkdir(parents=True)
        target.write_bytes(b"previous private image")
        copy = instance.shutil.copyfile
        def replace_then_copy(src, dst):
            source.write_bytes(b"newly deployed image")
            return copy(src, dst)
        with mock.patch.object(instance.shutil, "copyfile", side_effect=replace_then_copy):
            with self.assertRaisesRegex(instance.DeploymentUnavailable, "DEPLOYED_BINARY_CHANGED"):
                instance.stage_image(image, digest, target)
        self.assertEqual(target.read_bytes(), b"previous private image")
        self.assertEqual(list(target.parent.iterdir()), [target])

    def test_declared_cell_rejects_missing_or_mismatched_settings_before_enqueue(self):
        for update, change in (
            ({"channels": []}, {}),
            ({"channels": ["not-a-channel"]}, {}),
            ({}, {"resource": {"guild": "1", "parents": ["900008"], "bot_set": [fx.BOT], "scope": "single-parent"}}),
            ({}, {"cell": "agy-acp"}),
            ({}, {"cell": None}),
            ({}, {"rotation_interval_s": None}),
            ({}, {"rotation_interval_s": 86401}),
            ({}, None),
        ):
            with self.subTest(update=update, change=change):
                self.save(True)
                path = self.root / "profile"
                path.write_text(json.dumps({**fx.cell_profile("agy-headless"), **update}))
                config = json.loads(self.config.read_text())
                if change is None:
                    del config["runner"]
                else:
                    config["runner"].update(change)
                self.config.write_text(json.dumps(config))
                result = instance.enqueue(self.config, "deploy-invalid", fx.HEAD)
                self.assertEqual(result["status"], "REJECTED")
                self.assertFalse((self.root / "state/inbox/deploy-invalid.json").exists())

    def test_changed_channel_after_enqueue_records_failure_before_either_run(self):
        self.assertEqual(instance.enqueue(self.config, "deploy-changed", fx.HEAD)["status"], "SUBMITTED")
        (self.root / "profile").write_text(json.dumps({**fx.cell_profile("agy-headless"), "channels": []}))
        deploy = mock.Mock(side_effect=AssertionError("invalid cell ran E-65"))
        with mock.patch.dict(os.environ, {"HOME": str(self.root)}), mock.patch.object(release_host, "tick") as scheduled:
            result = driver.tick(self.config, run_request=deploy)
        deploy.assert_not_called()
        scheduled.assert_not_called()
        self.assertEqual(result["status"], "REJECTED")
        recorded = read_json(self.root / "state/results/deploy-changed.json", {})
        self.assertEqual((recorded["head"], recorded["verdict"], recorded["transmissions"]), (fx.HEAD, "FAIL(FAIL)", 0))
        self.assertIn("configuration", recorded["reasons"])

    def test_unavailable_test_instance_persists_a_request_scoped_failure_without_input(self):
        request = "deploy-unavailable"
        self.assertEqual(instance.enqueue(self.config, request, fx.HEAD)["status"], "SUBMITTED")
        with (mock.patch.object(instance, "ensure", side_effect=fx.InstanceError("test instance refused")),
              mock.patch.object(instance, "live_run") as live,
              mock.patch.object(release_host, "tick", return_value={"status": "IDLE"})):
            result = driver.tick(self.config)
            self.assertEqual(driver.tick(self.config)["deploy"]["status"], "IDLE")
        live.assert_not_called()
        stored = read_json(self.root / f"state/results/{request}.json", {})
        self.assertEqual((result["deploy"]["request_id"], stored["request_id"], stored["head"]), (request, request, fx.HEAD))
        self.assertEqual((stored["verdict"], stored["reasons"]["instance"], stored["transmissions"]), ("FAIL(INSTANCE_UNAVAILABLE)", ["INSTANCE_UNAVAILABLE"], 0))

    def test_deploy_stage_records_a_missing_declared_cell_without_failing_the_deploy(self):
        (self.root / "logs").mkdir()
        env = {"HOME": str(self.root), "PATH": f"{Path(sys.executable).parent}:/usr/bin:/bin",
               "REPO": str(fx.REPO), "SCRIPT_DIR": str(fx.REPO / "scripts"), "ADK_REL": str(self.root),
               "AGENTDESK_E2E_AGY_CONFIG": str(self.root / "missing.json")}
        subprocess.run(["bash", "-c", '. "$SCRIPT_DIR/e2e/post_deploy_smoke.sh"; '
                        '_run_post_deploy_functional_smoke() { return 0; }; _run_post_deploy_smoke_stage 0'],
                       env=env, check=True, capture_output=True, text=True, timeout=25)
        evidence, = (self.root / "logs").glob("post-deploy-smoke-*.log")
        stamp = evidence.stem.removeprefix("post-deploy-smoke-")
        self.assertIn(f"E-65=FAIL request=deploy-{stamp} head=", evidence.read_text())
        self.assertFalse((self.root / "state").exists())

    def test_daily_rotation_and_deploy_share_the_declared_cells(self):
        for name in ("agy-acp", "agy-headless"):
            with self.subTest(cell=name):
                self.assertIn(name, scenario.load_spec()["cells"])
                self.assertIn(name, scenario.load_spec(driver.SPEC)["cells"])
                config = runner.load_config(self.config)
                state = runner.settings(config)["state_dir"]
                plan.save_cursor(state, {"index": 1, "last_scheduled_at": 100})
                for interval in (43200, 86400):
                    settings = runner.settings({**config, "cell": name, "rotation_interval_s": interval})
                    self.assertIsNone(runner._due(state, settings, 99 + interval))
                    request = runner._due(state, settings, 100 + interval)
                    selection = runner._selection(state, settings, request)[3]
                    self.assertEqual([(r["cell"], r["scenario"]) for r in selection], [(name, "E-66")])
                for interval in (None, 86401):
                    with self.subTest(interval=interval), self.assertRaises(ValueError):
                        runner.settings({**config, "cell": name, "rotation_interval_s": interval})

    def test_deploy_ledger_records_acp_replies_once_or_why_they_failed(self):
        config = json.loads(self.config.read_text())
        config["runner"]["cell"] = "agy-acp"
        self.config.write_text(json.dumps(config))
        (self.root / "profile").write_text(json.dumps(fx.cell_profile("agy-acp")))
        profile = {**fx.MANIFEST["profile"], "name": "agy-acp", "human_user": "42"}
        admitted = Admission({**fx.MANIFEST, "root": str(self.root), "profile": profile},
                             fx.ADMITTED.run, fx.ADMITTED.observed)
        for turn in ("T1", "L", "T2"):
            fx.acp_delivery(self.root, "r1", turn)
        for label, footer, reason in (
            ("recovered", "-# ✅ · Gemini", None),
            ("complete", "-# 완료", None),
            ("missing", fx.FOOTER, "short_body_mismatch"),
            ("duplicate", fx.FOOTER, "duplicate_body"),
            ("running", fx.FOOTER, "no_completion_footer"),
        ):
            with self.subTest(label=label):
                def replies(index, prompt):
                    rows = [(t, msg, content.replace(fx.FOOTER, footer)) for t, msg, content in fx.good(index, prompt)]
                    if index != 2:
                        return rows
                    if label == "missing":
                        return rows[1:]
                    if label == "duplicate":
                        return [*rows, (4, 9, rows[0][2])]
                    return rows[:1] if label == "running" else rows

                server = fx.AcpServer(fx.READY_DETAIL, replies)
                request = f"deploy-{label}"
                self.assertEqual(instance.enqueue(self.config, request, fx.HEAD)["status"], "SUBMITTED")
                instance.drain(instance.load_config(self.config), lambda _: scenario.run_e65(
                    admitted, server, scenario.load_spec(), local=server.local, clock=server.clock,
                    sleep=server.sleep, acp={"agent": "antigravity", "author": "42"}, send=server.deliver, run_id="r1"))
                result = read_json(self.root / f"state/results/{request}.json", {})
                self.assertEqual((result["verdict"], result["head"], result["transmissions"]),
                                 ("FAIL(FAIL)" if reason else "PASS", fx.HEAD, 3))
                if reason:
                    self.assertIn(reason, result["reasons"]["T2"])
