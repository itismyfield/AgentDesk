from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest

from scripts.instruction_eval import observe_reads


class FileReadObserverTests(unittest.TestCase):
    def test_real_open_and_read_are_recorded_after_ready_without_unselected_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            root = directory / "repo"
            root.mkdir()
            (root / "README.md").write_text("a real document\n")
            (root / "code.py").write_text("value = 1\n")
            for excluded in (".git", "__pycache__"):
                (root / excluded).mkdir()
                (root / excluded / "hidden.md").write_text("excluded\n")
            manifest = directory / "manifest.json"
            manifest.write_text(json.dumps({"paths": ["README.md"]}))
            output, ready, stop = (directory / name for name in ("events.jsonl", "ready", "stop"))
            process = subprocess.Popen([sys.executable, str(Path(observe_reads.__file__)),
                                        "--root", str(root), "--output", str(output), "--ready", str(ready),
                                        "--stop", str(stop), "--doc-manifest", str(manifest)],
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                deadline = time.monotonic() + 10
                while not ready.exists():
                    if process.poll() is not None:
                        stdout, stderr = process.communicate(timeout=5)
                        if process.returncode == 77:
                            self.skipTest(stderr.strip())
                        self.fail(f"observer failed before readiness: {process.returncode}: {stdout} {stderr}")
                    if time.monotonic() >= deadline:
                        self.fail("observer did not install watches before its deadline")
                    threading.Event().wait(0.01)
                self.assertFalse(json.loads(ready.read_text())["pid_available"])
                fd = os.open(root / "README.md", os.O_RDONLY)
                try:
                    self.assertEqual(os.read(fd, 100), b"a real document\n")
                finally:
                    os.close(fd)
                (root / "code.py").read_text()
                (root / ".git/hidden.md").read_text()
                (root / "__pycache__/hidden.md").read_text()
                stop.touch()
                stdout, stderr = process.communicate(timeout=10)
                self.assertEqual(process.returncode, 0, stdout + stderr)
                events = [json.loads(line) for line in output.read_text().splitlines()]
                reads = [event for event in events if event["type"] == "file_event"]
                self.assertEqual({(event["path"], event["event"]) for event in reads},
                                 {("README.md", "open"), ("README.md", "access")})
                self.assertTrue(all(event["pid"] is None for event in reads))
                self.assertEqual(events[0]["type"], "observer_ready")
                self.assertEqual(events[-1]["type"], "observer_stopped")
                self.assertTrue(events[-1]["complete"])
            finally:
                if process.poll() is None:
                    process.kill()
                    process.communicate(timeout=5)

    def test_manifest_refuses_paths_outside_the_observation_scope(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "manifest.json"
            for invalid in ("../guide.md", "/guide.md", "a/../guide.md", ".git/guide.md", "a\\guide.md", "a//guide.md"):
                with self.subTest(invalid=invalid):
                    path.write_text(json.dumps([invalid]))
                    with self.assertRaises(ValueError):
                        observe_reads.manifest_paths(path)


if __name__ == "__main__":
    unittest.main()
