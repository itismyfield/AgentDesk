import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import unittest
import uuid


@unittest.skipUnless(os.name == "posix", "requires a PTY")
class ProviderInputTest(unittest.TestCase):
    def test_pending_pane_close_is_not_early_input(self):
        for payload in (b"", b"x"):
            with self.subTest(payload=payload), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp).resolve()
                provider = root / "bin/claude"
                provider.parent.mkdir()
                template = Path(__file__).parent / "fixtures/herdr_t14_fake_provider.py"
                provider.write_text(template.read_text().replace(
                    "__ROOT__", json.dumps(str(root))
                ).replace("__CASE__", json.dumps(str(root))).replace("__PROVIDER__", '"claude"'))
                (root / "script.json").write_text(json.dumps({
                    "pane_env": "HERDR_PANE_ID", "steps": {},
                    "startup": [{"ready": "waiting"}, {"wait": "release", "modal": True}],
                }))
                hooks = root / "hooks.json"
                hooks.write_text(json.dumps({"hooks": {}}))
                master, slave = os.openpty()
                with os.fdopen(master, "wb", buffering=0) as pane, os.fdopen(slave, "rb") as tty:
                    with subprocess.Popen(
                        [sys.executable, provider, "--session-id", str(uuid.uuid4()), "--settings", hooks],
                        cwd=root, stdin=tty, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                        env={"HERDR_PANE_ID": "w1:p2", "CLAUDE_CONFIG_DIR": str(root)},
                    ) as proc:
                        try:
                            self.assertTrue(select.select([proc.stdout], [], [], 5)[0])
                            self.assertIn(b"waiting", os.read(proc.stdout.fileno(), 4096))
                            if payload:
                                pane.write(payload)
                            else:
                                pane.close()
                            proc.communicate(timeout=5)
                        finally:
                            if proc.poll() is None:
                                proc.kill()
                self.assertEqual(proc.returncode == 0, not payload)
                self.assertEqual((root / "early-inputs.jsonl").exists(), bool(payload))
