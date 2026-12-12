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
            path.write_text("echo /Users/Alice/.adk/release\n", encoding="utf-8")

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp, str(path)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bad.sh:1: private-path", result.stderr)

    def test_default_scan_includes_release_scripts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            scripts_dir = Path(tmp) / "scripts"
            scripts_dir.mkdir()
            deploy_release = scripts_dir / "deploy-release.sh"
            deploy_release.write_text("echo portable\n", encoding="utf-8")
            deploy_dashboard = scripts_dir / "deploy-dashboard.sh"
            deploy_dashboard.write_text("echo /Users/Alice/.adk/release\n", encoding="utf-8")

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("scripts/deploy-dashboard.sh", result.stderr)

    def test_default_scan_includes_release_helpers_and_policies(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            scripts_dir = Path(tmp) / "scripts"
            scripts_dir.mkdir()
            bad_script_paths = [
                scripts_dir / "_defaults.sh",
                scripts_dir / "deploy.sh",
                scripts_dir / "ensure-agentdesk-cli.sh",
                scripts_dir / "queue-stability-batch.sh",
            ]
            for path in bad_script_paths:
                path.write_text("echo /Users/Alice/.adk/release\n", encoding="utf-8")

            policies_dir = Path(tmp) / "policies" / "lib"
            policies_dir.mkdir(parents=True)
            policy_path = policies_dir / "portable.js"
            policy_path.write_text("const path = '/Users/itismyfield/.adk/release';\n", encoding="utf-8")

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("scripts/_defaults.sh", result.stderr)
        self.assertIn("scripts/deploy.sh", result.stderr)
        self.assertIn("scripts/ensure-agentdesk-cli.sh", result.stderr)
        self.assertIn("scripts/queue-stability-batch.sh", result.stderr)
        self.assertIn("policies/lib/portable.js", result.stderr)

    def test_default_scan_rejects_private_values_in_src_and_dashboard(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "skills" / "demo").mkdir(parents=True)
            (root / "skills" / "demo" / "SKILL.md").write_text("portable\n", encoding="utf-8")
            (root / "src" / "services").mkdir(parents=True)
            (root / "src" / "services" / "home.rs").write_text(
                'fn home() -> &str { "/Users/operatorname/.adk" }\n', encoding="utf-8"
            )
            (root / "src" / "hosts.rs").write_text(
                'const SIDECAR_MACS: [&str; 2] = ["mac-book", "mac-mini"];\n', encoding="utf-8"
            )
            (root / "scripts").mkdir()
            (root / "scripts" / "peer.sh").write_text("target=192.168.42.17\n", encoding="utf-8")
            terms = root / "terms"
            terms.write_text("private-alias\n", encoding="utf-8")
            (root / "dashboard" / "src").mkdir(parents=True)
            (root / "dashboard" / "src" / "sign.ts").write_text(
                'const host = "PRIVATE-ALIAS";\n'
                'const id = "Developer ID Application: Jane Doe (ABCDE12345)";\n', encoding="utf-8"
            )
            (root / "dashboard" / "src" / "clean.ts").write_text(
                'const home = "/Users/example user/file.rs";\n', encoding="utf-8"
            )

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp, "--private-terms", str(terms)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("src/services/home.rs:1", result.stderr)
        self.assertIn("src/hosts.rs:1: host", result.stderr)
        self.assertIn("scripts/peer.sh:1: private-ip", result.stderr)
        self.assertIn("dashboard/src/sign.ts:1: local-private-term", result.stderr)
        self.assertIn("dashboard/src/sign.ts:2: signing-identity", result.stderr)
        self.assertNotIn("PRIVATE-ALIAS", result.stderr)
        self.assertNotIn("mac-book", result.stderr)
        self.assertNotIn("Jane Doe", result.stderr)
        self.assertNotIn("clean.ts", result.stderr)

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
        for number in range(1, 4):
            self.assertIn(f"bad.md:{number}: private-path", result.stderr)


if __name__ == "__main__":
    unittest.main()
