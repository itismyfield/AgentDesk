import hashlib
import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
MIGRATION = ROOT / "scripts/portable-operator-migration-dry-run.py"
REPLAY = ROOT / "scripts/e2e/smoke_replay.py"


class PortableOperatorMigrationTests(unittest.TestCase):
    def plan(self, *args, env=None):
        return subprocess.run([sys.executable, str(MIGRATION), *args], env=env,
                              check=False, capture_output=True, text=True)

    def test_dry_run_emits_only_explicit_migration_inputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = Path(temporary)
            root = fixture / "release"
            routine_root = fixture / "operator routines"
            agents = fixture / "literal $(command) 'quoted'"
            result = self.plan("--root", str(root), "--routine-root", str(routine_root),
                               "--routine", "maintenance/weekly.js", "--obsidian-agents-src", str(agents))
            self.assertEqual(result.returncode, 0, result.stderr)
            plan = json.loads(result.stdout)
            self.assertTrue(plan["dry_run"])
            self.assertEqual(plan["env_overrides"], {
                "AGENTDESK_ROOT_DIR": root.as_posix(), "AGENTDESK_OBSIDIAN_AGENTS_SRC": agents.as_posix(),
            })
            self.assertEqual(plan["additional_dirs"], [routine_root.as_posix()])
            self.assertEqual(plan["routine_overrides"], {
                "maintenance/weekly.js": {"script": (routine_root / "maintenance/weekly.js").as_posix()},
            })
            self.assertIn(["export", f"AGENTDESK_OBSIDIAN_AGENTS_SRC={agents.as_posix()}"],
                          [shlex.split(line) for line in plan["launchd_env_lines"]])
            self.assertEqual(list(fixture.iterdir()), [])

    def test_legacy_env_cannot_select_a_layout_without_an_explicit_argument(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = Path(temporary)
            vault = fixture / "previous"
            env = {**os.environ, "OBSIDIAN_VAULT_ROOT": str(vault),
                   "AGENTDESK_OBSIDIAN_AGENTS_SRC": str(vault / "prompts")}
            plain = self.plan("--root", str(fixture), env=env)
            self.assertEqual(plain.returncode, 0, plain.stderr)
            self.assertEqual(json.loads(plain.stdout)["env_overrides"], {"AGENTDESK_ROOT_DIR": fixture.as_posix()})
            explicit = self.plan("--root", str(fixture), "--obsidian-remote-root", str(vault), env=env)
            self.assertEqual(explicit.returncode, 0, explicit.stderr)
            self.assertEqual(json.loads(explicit.stdout)["env_overrides"]["AGENTDESK_OBSIDIAN_SKILL_ROOT"],
                             (vault / "99_Skills").as_posix())
            self.assertFalse(vault.exists())

    def test_routine_escape_is_rejected_without_writing(self):
        with tempfile.TemporaryDirectory() as temporary:
            result = self.plan("--root", temporary, "--routine-root", temporary, "--routine", "../outside.js")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(list(Path(temporary).iterdir()), [])

    def test_smoke_replay_uses_only_the_explicit_snapshot_hosts_and_hashes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            snapshot = root / "capture.log"
            snapshot.write_text("post-deploy-smoke-turns-20261106T090000Z-42\n"
                                "relay E-50 cell=fixture result=PASS\n"
                                "turn scenarios: E-50=PASS E-51=SKIPPED\n")
            entry = {"copy": snapshot.name, "sha256": hashlib.sha256(snapshot.read_bytes()).hexdigest(),
                     "mtime": 0, "bytes": snapshot.stat().st_size}
            inventory = root / "inventory.json"
            inventory.write_text(json.dumps({"snapshot_at": "2026-11-08T09:00:00Z", "files": [entry]}))
            manifest = root / "manifest.json"
            manifest.write_text(json.dumps({"cutoff_utc": "20261106T000000Z",
                                           "hosts": [{"id": "worker-z", "inventory": inventory.name}]}))
            output = root / "out.json"
            args = [sys.executable, str(REPLAY), "--snapshot", str(root), "--manifest", str(manifest),
                    "--json", str(output), "--markdown", str(root / "out.md")]
            result = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(output.read_text())
            self.assertEqual(report["counts"], {"replay-node-1/E-50/PASS": 1, "replay-node-1/E-51/SKIPPED": 1})
            self.assertEqual(sum(row["attempted"] for row in report["records"]), 1)
            snapshot.write_text("changed")
            bad = subprocess.run(args, capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("changed source snapshot", bad.stderr)


if __name__ == "__main__":
    unittest.main()
