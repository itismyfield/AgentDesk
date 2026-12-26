from contextlib import closing, contextmanager
import http.client
import json
import os
from pathlib import Path
import select
import shutil
import ssl
import subprocess
import sys
import tempfile
import unittest
import uuid


@unittest.skipUnless(os.name == "posix", "requires a PTY")
class ProviderInputTest(unittest.TestCase):
    @contextmanager
    def provider(self, root, script, hooks):
        provider = root / "bin/claude"
        provider.parent.mkdir()
        template = Path(__file__).parent / "fixtures/herdr_t14_fake_provider.py"
        provider.write_text(template.read_text().replace(
            "__ROOT__", json.dumps(str(root))
        ).replace("__CASE__", json.dumps(str(root))).replace("__PROVIDER__", '"claude"'))
        (root / "script.json").write_text(json.dumps(dict(script, pane_env="HERDR_PANE_ID")))
        config = root / "hooks.json"
        config.write_text(json.dumps({"hooks": hooks}))
        master, slave = os.openpty()
        with os.fdopen(master, "wb", buffering=0) as pane, os.fdopen(slave, "rb") as tty:
            with subprocess.Popen(
                [sys.executable, provider, "--session-id", str(uuid.uuid4()), "--settings", config],
                cwd=root, stdin=tty, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                env={"HERDR_PANE_ID": "w1:p2", "CLAUDE_CONFIG_DIR": str(root)},
            ) as proc:
                try:
                    yield pane, proc
                finally:
                    if proc.poll() is None:
                        proc.kill()

    def screen(self, proc):
        self.assertTrue(select.select([proc.stdout], [], [], 5)[0])
        data = os.read(proc.stdout.fileno(), 4096)
        if not data:
            self.fail(proc.stderr.read().decode())
        return data

    def test_attachment_proxy_keeps_ca_after_unrelated_connect(self):
        proxy = Path(__file__).parent / "e2e/attachment_proxy.py"
        with tempfile.TemporaryDirectory() as tmp, subprocess.Popen(
            [sys.executable, proxy], stdout=subprocess.PIPE, text=True, env=dict(os.environ, TMPDIR=tmp)
        ) as proc:
            try:
                self.assertTrue(select.select([proc.stdout], [], [], 5)[0])
                port, ca = proc.stdout.readline().strip().split(" ", 1)
                with closing(http.client.HTTPConnection("127.0.0.1", int(port), timeout=5)) as other:
                    other.request("CONNECT", "other.invalid:443")
                    self.assertEqual(other.getresponse().status, 403)
                context = ssl.create_default_context(cafile=ca)
                client = http.client.HTTPSConnection("127.0.0.1", int(port), timeout=5, context=context)
                with closing(client) as cdn:
                    cdn.set_tunnel("cdn.discordapp.com", 443)
                    cdn.request("GET", "/attachments/9284/1/one.txt")
                    self.assertEqual(cdn.getresponse().read(), b"one")
                ssl.create_default_context(cafile=ca)
            finally:
                proc.kill()

    def test_native_receipt_replay_answers_without_server_logs(self):
        incident = Path(__file__).parent / "fixtures/e2e_replay/incident_20261220_2343_native_receipt.json"
        script = json.loads(incident.read_text())
        relay = shutil.which("true")
        script.update(agentdesk=str(Path(relay).resolve()), endpoint="offline")
        command = f"{relay} claude-hook-relay --endpoint offline"
        hooks = {name: [{"hooks": [{"command": command}]}]
                 for name in ("SessionStart", "UserPromptSubmit", "Stop")}
        with tempfile.TemporaryDirectory() as tmp, self.provider(Path(tmp).resolve(), script, hooks) as (pane, proc):
            self.assertIn(b"earlier output", self.screen(proc))
            for row in script["inputs"]:
                marker = row["message"]
                pane.write(marker.encode() + b"\r")
                self.assertIn(script["steps"][marker]["answer"].encode(), self.screen(proc))

    def test_pending_pane_close_is_not_early_input(self):
        script = {"steps": {}, "startup": [{"ready": "waiting"}, {"wait": "release", "modal": True}]}
        for payload in (b"", b"x"):
            with self.subTest(payload=payload), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp).resolve()
                with self.provider(root, script, {}) as (pane, proc):
                    self.assertIn(b"waiting", self.screen(proc))
                    if payload:
                        pane.write(payload)
                    else:
                        pane.close()
                    proc.communicate(timeout=5)
                self.assertEqual(proc.returncode == 0, not payload)
                self.assertEqual((root / "early-inputs.jsonl").exists(), bool(payload))
