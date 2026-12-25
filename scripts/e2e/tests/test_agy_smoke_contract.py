from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import uuid
from unittest import mock

from scripts.e2e.tests import test_agy_cell as fx
from scripts.dev_instance import keeper, lease, manifest
from scripts.dev_instance.driver_admission import Admission
from scripts.e2e.agy_cell import driver, instance, scenario
from scripts.e2e.continuous import plan, release_host, runner
from scripts.e2e.continuous.store import read_json, write_json


class AgySmokeContract(fx.CellFixture):
    def cell(self):
        self.deploy_binary()
        config = instance.load_config(self.config)
        pool = self.root / ".adk/dev/instances"
        pool.mkdir(mode=0o700, parents=True)
        agy = self.root / "agy"
        agy.touch(mode=0o700)
        commands, prepared, removed = [], [], []

        def execute(argv, _timeout, **_options):
            commands.append([str(part) for part in argv])
            if "prepare" in argv:
                root = pool / str(uuid.uuid4())
                root.mkdir(mode=0o700)
                for sub in ("postgres", "postgres/data", "postgres/socket", "runtime", "runtime/herdr", "runtime/tmux"):
                    (root / sub).mkdir(mode=0o700)
                login = {"mode": "dedicated_home", "login_home": str(pool.parent / "agy-login"), "cli": str(agy)}
                declaration = manifest.declared_manifest(pool, root.name, config["worktree"], fx.HEAD,
                                                         fx.cell_profile("agy-headless"), 18791, 25432, agy_login=login)
                write_json(root / manifest.MANIFEST_NAME, declaration)
                write_json(root / manifest.RECEIPT_NAME, manifest.receipt_for(declaration))
                prepared.append(root)
                return json.dumps({"instance_id": root.name})
            if "down" in argv:
                self.assertEqual(commands[-1][1:], ["down", "--instance", prepared[-2].name])
                removed.append(prepared[-2].name)
            return fx.HEAD if "rev-parse" in argv else '{"status":"DECLARATION_VALID"}' if "validate" in argv else ""

        return lambda: instance.ensure(config, fx.HEAD, execute=execute, pipe=mock.Mock()), commands, prepared, removed

    def test_a_previous_instance_from_an_older_schema_is_replaced(self):
        ensure, _, prepared, removed = self.cell()
        previous = ensure()
        (prepared[0] / "postgres/data/PG_VERSION").touch()
        for declaration in ('{"schema_version": 0}', "not json"):
            with self.subTest(declaration=declaration):
                (prepared[-1] / manifest.MANIFEST_NAME).write_text(declaration)
                fresh = ensure()
                self.assertNotEqual(fresh, previous)
                self.assertEqual(removed[-1], previous)
                previous = fresh

    def test_a_crashed_keeper_marker_does_not_block_replacement(self):
        ensure, commands, prepared, removed = self.cell()
        previous = ensure()
        (prepared[0] / "postgres/data/PG_VERSION").touch()
        (prepared[0].parent / lease.seat_file(keeper.MARKER_NAME, [fx.CHANNEL])).touch()
        commands.clear()
        selected = instance.load_config(self.config)["profile"]
        declared = selected.read_text()
        selected.write_text(declared.replace(fx.CHANNEL, "900015"))
        with (mock.patch.object(lease.sys, "platform", "linux"), lease.acquire(prepared[0], previous, [fx.CHANNEL]),
              self.assertRaises(instance.Busy)):
            ensure()
        selected.write_text(declared)
        self.assertEqual((commands, removed), ([], []))
        self.assertNotEqual(ensure(), previous)
        self.assertEqual(removed, [previous])

    def test_ensure_runs_the_deployed_binary_and_never_builds(self):
        ensure, commands, prepared, _ = self.cell()
        copied = self.root / "worktree/target/debug/agentdesk"
        copied.parent.mkdir(parents=True)
        copied.write_bytes(b"old build")
        os.link(copied, copied.with_name("linked"))
        ensure()
        self.assertEqual((copied.read_bytes(), os.access(copied, os.X_OK)), (b"deployed", True))
        self.assertEqual(copied.with_name("linked").read_bytes(), b"old build")
        self.assertFalse(any("cargo" in part for call in commands for part in call))
        deployed = self.deploy_binary("b" * 40, b"another head")
        commands.clear()
        with self.assertRaisesRegex(instance.DeployedBuildUnavailable, "DEPLOYED_SHA_MISMATCH"):
            ensure()
        self.deploy_binary()
        deployed.write_bytes(b"tampered")
        with self.assertRaisesRegex(instance.DeployedBuildUnavailable, "DEPLOYED_SHA_UNVERIFIED"):
            ensure()
        deployed.unlink()
        with self.assertRaisesRegex(instance.DeployedBuildUnavailable, "DEPLOYED_SHA_UNVERIFIED"):
            ensure()
        self.assertEqual(commands, [])
        self.assertEqual((copied.read_bytes(), len(prepared)), (b"deployed", 1))

    def test_an_unverified_deployed_build_is_skipped_with_its_reason_and_no_command(self):
        cell = fx.AgyRotation()
        cell.setUp()
        self.addCleanup(cell.doCleanups)
        cell.deploy_binary().unlink()
        config = instance.load_config(cell.config)
        skipped = {"status": "SKIPPED_BUILD", "reason": "DEPLOYED_SHA_UNVERIFIED", "transmissions": 0}
        with mock.patch.object(instance.subprocess, "run", side_effect=AssertionError("command ran")):
            occurrence = driver.run(cell.config, fx.HEAD, "r1", idle=lambda _config: True, inherited=lambda: None)
            instance.enqueue(cell.config, "deploy-1", fx.HEAD)
            outcome = instance.drain(config, lambda request: instance.ensure(config, request["deploy_sha"]),
                                     idle=lambda _config: True)
        self.assertEqual(occurrence, {"schema_version": 2, **skipped})
        self.assertEqual(outcome["status"], "SKIPPED_BUILD")
        recorded = read_json(config["state_dir"] / "results/deploy-1.json", {})
        self.assertEqual({key: recorded[key] for key in skipped}, skipped)
        self.assertEqual(read_json(config["state_dir"] / "requests.json", {}), {"deploy-1": "SKIPPED_BUILD"})
        cell.reply(occurrence)
        self.assertEqual(cell.tick(100)["scheduled"]["status"], "SKIPPED_BUILD")
        cell.reply(fx.REPORT)
        self.assertEqual(cell.tick(400)["scheduled"]["status"], "UNEVALUABLE")

    def test_manual_ensure_does_not_prepare_during_a_cell_run(self):
        state = instance.load_config(self.config)["state_dir"]
        out = io.StringIO()
        with (mock.patch.object(Path, "home", return_value=self.root), redirect_stdout(out),
              instance.input_authority(state, lambda: True), mock.patch.object(instance, "ensure") as prepare):
            self.assertEqual(fx.cell_cli.main(["ensure", "--config", str(self.config), "--head", fx.HEAD]), 0)
            self.assertEqual(json.loads(out.getvalue())["status"], "DEFERRED_BUSY")
            prepare.assert_not_called()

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
