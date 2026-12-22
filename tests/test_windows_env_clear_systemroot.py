from __future__ import annotations

from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_windows_env_clear_systemroot.py"

# isolated_cli from 7ef40e388d^: env_clear without SystemRoot, then AGENTDESK_API_URL.
HISTORICAL_ISOLATED_CLI = """
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cli", "--nocapture", "--quiet"])
            .env_clear()
            .env("HOME", root.path())
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env("AGENTDESK_CONFIG", config)
            .env("AGENTDESK_API_URL", base)
            .output()
            .unwrap()
"""

FIXED_ISOLATED_CLI = """
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cli", "--nocapture", "--quiet"])
            .env_clear()
            .envs(std::env::var_os("SystemRoot").map(|value| ("SystemRoot", value)))
            .env("HOME", root.path())
            .env("AGENTDESK_API_URL", base)
            .output()
            .unwrap()
"""


class WindowsEnvClearSystemRootTest(unittest.TestCase):
    def run_guard(self, root: Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--repo-root", str(root)],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_current_tree_passes(self) -> None:
        result = self.run_guard(ROOT)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_historical_isolated_cli_without_systemroot_fails(self) -> None:
        with TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "src" / "cli"
            source.mkdir(parents=True)
            (source / "args.rs").write_text(HISTORICAL_ISOLATED_CLI, encoding="utf-8")
            result = self.run_guard(root)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("must pass SystemRoot", result.stderr)

            (source / "args.rs").write_text(FIXED_ISOLATED_CLI, encoding="utf-8")
            fixed = self.run_guard(root)
            self.assertEqual(fixed.returncode, 0, fixed.stdout + fixed.stderr)


if __name__ == "__main__":
    unittest.main()
