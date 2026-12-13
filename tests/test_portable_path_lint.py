from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "check-portable-paths.py"


class PortablePathLintTests(unittest.TestCase):
    def scan_skill_text(self, text: str) -> subprocess.CompletedProcess:
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "skills" / "demo").mkdir(parents=True)
            (Path(tmp) / "skills" / "demo" / "SKILL.md").write_text(text, encoding="utf-8")
            return subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp, "--skills-only"],
                text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
            )

    def test_skills_private_ip_rejected_and_loopback_allowed(self) -> None:
        for addr in ("192.168.42.17", "10.1.2.3", "172.20.0.5", "100.101.102.103"):
            result = self.scan_skill_text(f"API_URL=http://{addr}:8791\n")
            self.assertNotEqual(result.returncode, 0, addr)
            self.assertIn("private-ip", result.stderr)
        result = self.scan_skill_text("API_URL=http://127.0.0.1:8791\nversion 1.10.200.3\n")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_skills_portable_home_paths_allowed(self) -> None:
        result = self.scan_skill_text('RUNTIME_ROOT="$HOME/.adk/release"\ncd ~/.adk/release/logs\n')
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_default_deployable_surfaces_have_no_specific_user_home_literals(self) -> None:
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(REPO_ROOT)],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )

        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_specific_user_home_literal_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "bad.sh"
            path.write_text("echo /Users/itismyfield/.adk/release\n", encoding="utf-8")

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp, str(path)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bad.sh:1: private-home", result.stderr)
        self.assertNotIn("/Users/itismyfield", result.stderr)

    def scan_checkout(self, files: dict[str, str]) -> subprocess.CompletedProcess:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "skills").mkdir()
            (root / "skills/SKILL.md").write_text("# Portable fixture\n", encoding="utf-8")
            for name, data in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(data, encoding="utf-8")
            subprocess.run(["git", "-C", tmp, "init", "-q"], check=True)
            subprocess.run(["git", "-C", tmp, "add", "."], check=True)
            return subprocess.run([sys.executable, str(SCRIPT), "--root", tmp], text=True, capture_output=True)

    def test_default_scan_includes_each_product_tree(self) -> None:
        files = {
            "src/probe.rs": 'const ROOT: &str = "/Users/probe-operator/project";',
            "crates/probe/src/lib.rs": 'const HOME_PATH: &str = r"C:\\Users\\probe-operator\\project";',
            "scripts/deploy-dashboard.sh": 'PG_TUNNEL_SSH_TARGET="mac-mini-probe"',
            "dashboard/src/main.ts": 'const defaultEndpoint = "http://10.92.81.73:8791";',
            "policies/lib/portable.js": 'const root = home.join("ObsidianVault");',
            "routines/sample.js": 'const privateRepo = "itismyfield/AgentDesk-copy";',
        }
        result = self.scan_checkout(files)
        self.assertNotEqual(result.returncode, 0)
        rules = ("private-home", "private-home", "private-host", "private-network-default",
                 "private-vault-fallback", "private-repo-default")
        for name, rule in zip(files, rules):
            self.assertIn(f"{name}:1: {rule}", result.stderr)
        for value in ("probe-operator", "mac-mini-probe", "10.92.81.73", "ObsidianVault", "AgentDesk-copy"):
            self.assertNotIn(value, result.stderr)

    def test_portable_root_links_and_known_fixture_shapes_pass(self) -> None:
        result = self.scan_checkout({
            "src/probe.rs": 'const SRC: &str = "https://github.com/itismyfield/AgentDesk/issues/42";',
            "crates/probe/src/lib.rs": 'const SOCKET: &str = "http://127.0.0.1:8791";',
            "scripts/deploy.sh": 'root="${USERPROFILE}/app"; cache="$HOME/.cache"; api="http://192.0.2.15:8791"',
            "dashboard/src/probe.ts": 'const copy = "cooking_heart"; const endpoint = "http://[::1]:8791";',
            "src/relay_tests.rs": 'const FIXTURE: &str = "/Users/alice/demo";',
        })
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_fixture_source_does_not_excuse_a_new_private_literal(self) -> None:
        result = self.scan_checkout({
            "src/relay_tests.rs": 'const BAD: &str = "/Users/probe-operator/hidden";',
            "dashboard/src/probe.test.ts": 'const URL = "http://10.108.10.1:8791";',
        })
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("src/relay_tests.rs:1: private-home", result.stderr)
        self.assertIn("dashboard/src/probe.test.ts:1: private-network-default", result.stderr)

    def test_explicit_and_index_symlinks_do_not_read_their_targets(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            workspace = Path(tmp)
            checkout = workspace / "repo"
            private = workspace / "outside"
            private.mkdir()
            (private / "anything.txt").write_text("echo /Users/probe-operator/...", encoding="utf-8")
            (checkout / "scripts").mkdir(parents=True)
            (checkout / "skills").mkdir()
            (checkout / "skills/SKILL.md").write_text("# Sample\n", encoding="utf-8")
            try:
                (checkout / "scripts/linked.sh").symlink_to(private / "anything.txt")
                (checkout / "scripts/linked-dir").symlink_to(private, target_is_directory=True)
            except OSError as err:
                self.skipTest(f"symlinks unavailable: {err}")
            subprocess.run(["git", "-C", str(checkout), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(checkout), "add", "."], check=True)
            for paths in ([], [str(checkout / "scripts/linked-dir/anything.txt")],
                          [str(checkout / "scripts/linked.sh")]):
                result = subprocess.run([sys.executable, str(SCRIPT), "--root", str(checkout), *paths],
                                        text=True, capture_output=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertNotIn("probe-operator", result.stderr)

    def test_private_path_is_reported_without_echoing_the_filename(self) -> None:
        result = self.scan_checkout({"scripts/mac-mini-probe.sh": "exit 0\n"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("scripts/<redacted>:1: private-host", result.stderr)
        self.assertNotIn("mac-mini-probe", result.stderr)

    def test_placeholder_home_literals_are_allowed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "example.md"
            path.write_text(
                "\n".join(
                    [
                        "/Users/REPLACE_ME/.adk/release",
                        "/Users/user/.adk/release",
                        "/Users/me/.adk/release",
                        "/Users/example/.adk/release",
                    ]
                ),
                encoding="utf-8",
            )

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp, str(path)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_placeholder_prefix_with_punctuation_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "bad.md"
            path.write_text(
                "\n".join(
                    [
                        "/Users/user-name/.adk/release",
                        "/Users/me.dev/.adk/release",
                        "/Users/example-prod/.adk/release",
                    ]
                ),
                encoding="utf-8",
            )

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp, str(path)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertNotEqual(result.returncode, 0)
        for line in (1, 2, 3):
            self.assertIn(f"bad.md:{line}: private-home", result.stderr)
        self.assertNotIn("/Users/", result.stderr)


if __name__ == "__main__":
    unittest.main()
