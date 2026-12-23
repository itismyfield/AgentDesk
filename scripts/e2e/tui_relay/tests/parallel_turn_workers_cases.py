"""Parallel deploy smoke turns keep both workers' evidence across a parent signal."""

from __future__ import annotations

import os
import select
import signal
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]


class ParallelTurnWorkersTest(unittest.TestCase):
    def test_parent_signal_keeps_both_workers_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for scenario in ("E-50", "E-51"):
                os.mkfifo(root / f"{scenario}.release")
            script = r"""
set -euo pipefail
. "$1"
POST_DEPLOY_SMOKE_TMP_DIR=$2 POST_DEPLOY_SMOKE_EVIDENCE=$2/evidence
POST_DEPLOY_SMOKE_RELAY_CELL=claude-tui
POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=222
POST_DEPLOY_SMOKE_CODEX_TURNS_CELL=codex-tui
: > "$2/evidence"; echo resolved > "$2/turn.E-51.resolve"
trap 'exit 143' TERM
exec 3>&1
_post_deploy_smoke_capture_turn() {
    printf '%s\n' "$2" >&3
    IFS= read -r release < "$POST_DEPLOY_SMOKE_TMP_DIR/$2.release"
    echo "$2" > "$1.evidence"
}
_post_deploy_smoke_parallel_turns 333
"""
            process = subprocess.Popen(
                ["/bin/bash", "-c", script, "fixture", str(ROOT / "scripts/e2e/post_deploy_smoke.sh"), str(root)],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0, start_new_session=True,
            )
            try:
                ready = []
                for _ in range(2):
                    self.assertTrue(select.select([process.stdout], [], [], 5)[0])
                    ready.append(process.stdout.readline().strip())
                self.assertCountEqual(ready, [b"E-50", b"E-51"])
                process.terminate()
                for scenario in ("E-50", "E-51"):
                    with self.assertRaises(subprocess.TimeoutExpired):
                        process.wait(timeout=0.5)
                    (root / f"{scenario}.release").write_text("finish\n")
                _, stderr = process.communicate(timeout=5)
                self.assertEqual((process.returncode, (root / "evidence").read_text()), (143, "E-50\nresolved\nE-51\n"), stderr)
            finally:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.communicate()
