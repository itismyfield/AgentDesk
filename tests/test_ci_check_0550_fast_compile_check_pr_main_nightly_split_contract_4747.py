import contextlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from tests.test_ci_script_check_shards import REPO_ROOT


class CrossOsConsumerWalkOnce(unittest.TestCase):
    TREE = {
        "src/lib.rs": "pub mod services;\n#[cfg(unix)]\nmod unix_only;\npub mod util;\n",
        "src/util.rs": "#[cfg(windows)]\npub fn shim() {}\n",
        "src/unix_only.rs": "pub fn pty() {}\n",
        "src/orphan.rs": "pub fn lost() {}\n",
        "src/services/mod.rs": "pub mod discord;\n",
        "src/services/discord/mod.rs": "pub mod relay;\npub mod plain;\n",
        "src/services/discord/relay.rs": "pub fn go() { crate::unix_only::pty(); }\n",
        "src/services/discord/plain.rs": "pub fn idle() {}\n",
        "src/services/discord/stray.rs": "#[cfg(unix)]\npub fn stray() {}\n",
    }

    def cli(self, root: Path, output_format: str, scope: str) -> list[str]:
        done = subprocess.run(
            [sys.executable, str(REPO_ROOT / "scripts/cross_os_consumer_paths.py"), "--root", str(root),
             "--format", output_format, "--scope", scope],
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout.split()

    def test_combined_format_walks_module_tree_once(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cross-os-walk-") as tmp:
            root = Path(tmp)
            for rel, text in self.TREE.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text(text, encoding="utf-8")
            relay = "src/services/discord"
            expected = {
                "src_paths": self.cli(root, "paths", "src"),
                "relay_paths": self.cli(root, "paths", relay),
                "relay_globs": self.cli(root, "globs", relay),
                "src_unreachable": self.cli(root, "unreachable", "src"),
            }
            self.assertEqual(expected["src_paths"], ["src/lib.rs", "src/services/discord/relay.rs", "src/util.rs"])
            self.assertEqual(expected["src_unreachable"], ["src/orphan.rs", "src/services/discord/stray.rs"])
            sys.path.insert(0, str(REPO_ROOT / "scripts"))
            try:
                import cross_os_consumer_paths as walk
            finally:
                sys.path.pop(0)
            out = io.StringIO()
            argv = ["cross_os_consumer_paths.py", "--root", str(root), "--format", "combined", "--scope", relay]
            with mock.patch.object(walk, "scan", wraps=walk.scan) as scan, \
                    mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(out):
                self.assertEqual(walk.main(), 0)
        self.assertEqual(scan.call_count, 1)
        self.assertEqual(json.loads(out.getvalue()), expected)
