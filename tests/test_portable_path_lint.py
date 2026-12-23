from pathlib import Path, PureWindowsPath
import os
import subprocess
import sys
import tempfile
import unittest


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "check-portable-paths.py"

HOME_ROOT = "/Users"
BAD_HOME = f"{HOME_ROOT}/fixture-account"
WINDOWS_BAD_HOME = str(PureWindowsPath("C:/Users") / "fixture-account")
REJECTED_MACHINE = "mac-mini-fixture"
ULA = "fd12::1"
MAPPED = "::ffff:10.0.0.5"
LOCAL_FQDN = "node.fixture.ts.net."
VAULT_LEAF = "Obsidian" + "Vault"
SIGNER = "Developer ID Application: " + "Example Signer (EXAMPL1234)"
UNLISTED_ADDR = "10.108.10.1"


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
            path.write_text(f"echo {BAD_HOME}/.adk/release\n", encoding="utf-8")

            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--root", tmp, str(path)],
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bad.sh:1: private-home", result.stderr)
        self.assertNotIn("fixture-account", result.stderr)

    def scan_checkout(self, files, private_terms=(), symlink=False):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "repo"
            (root / "skills").mkdir(parents=True)
            (root / "skills/SKILL.md").write_text("# Portable fixture\n", encoding="utf-8")
            for name, text in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                if isinstance(text, bytes):
                    path.write_bytes(text)
                else:
                    path.write_text(text, encoding="utf-8")
            if symlink:
                outside = Path(temp) / "outside"
                outside.write_text(f"echo {BAD_HOME}/.adk\n")
                (root / "scripts").mkdir()
                try:
                    (root / "scripts/linked.sh").symlink_to(outside)
                except OSError:
                    self.skipTest("symlinks are unavailable")
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            subprocess.run(["git", "-C", str(root), "add", "--", "."], check=True)
            ignored = root / "scripts" / "untracked.sh"
            ignored.parent.mkdir(parents=True, exist_ok=True)
            ignored.write_text(f"echo {BAD_HOME}/value\n")
            command = [sys.executable, str(SCRIPT), "--root", str(root)]
            if private_terms:
                terms = Path(temp) / "private-terms"
                terms.write_text("\n".join(private_terms), encoding="utf-8")
                command.extend(["--private-terms", os.fspath(terms)])
            return subprocess.run(command, capture_output=True, text=True, check=False)

    def test_default_scan_includes_release_scripts(self) -> None:
        result = self.scan_checkout({
            "scripts/_defaults.sh": "echo portable\n",
            "docs/guide.md": f"cwd={BAD_HOME}\n",
            "tests/sample.txt": f"cwd={BAD_HOME}\n",
            "scripts/deploy.sh": f"echo {BAD_HOME}/.adk\n",
            "scripts/deploy-dashboard.sh": f"PG_TUNNEL_SSH_TARGET={REJECTED_MACHINE}\n",
        })
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("scripts/deploy.sh:1: private-home", result.stderr)
        self.assertIn("scripts/deploy-dashboard.sh:1: private-host", result.stderr)
        self.assertIn("docs/guide.md:1: private-home", result.stderr)
        self.assertIn("tests/sample.txt:1: private-home", result.stderr)
        self.assertNotIn("fixture-account", result.stderr)
        self.assertNotIn("mac-mini-fixture", result.stderr)
        self.assertNotIn("untracked.sh", result.stderr)

    def test_malformed_capture_fixtures_still_report_private_text(self) -> None:
        captured = "tests/fixtures/relay_obligation/partial_line_multibyte.jsonl"
        ordinary = "tests/other.jsonl"
        data = b"\xff\n" + BAD_HOME.encode()
        result = self.scan_checkout({captured: data, ordinary: data})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"{captured}:2: private-home", result.stderr)
        self.assertIn(f"{ordinary}:1: cannot scan as UTF-8 text", result.stderr)

    def test_pinned_ledger_link_does_not_exempt_a_host_on_the_same_line(self) -> None:
        ref = "1" * 40
        pin = "/".join(("scripts", "test_only_module_skip_pin.d", "mac-mini-7353-sample.txt"))
        link = f"https://github.com/itismyfield/AgentDesk/blob/{ref}/{pin}"
        result = self.scan_checkout({"docs/pins.md": f"{link}\n{link} ssh {REJECTED_MACHINE}\n"})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertNotIn("docs/pins.md:1:", result.stderr)
        self.assertIn("docs/pins.md:2: private-host", result.stderr)

    def test_operator_agent_branch_in_product_code_is_rejected(self) -> None:
        branch = 'const label = agentId === "personal-sample" ? "Sample" : agentId;\n'
        result = self.scan_checkout({"dashboard/src/board.ts": branch, "dashboard/src/board.test.ts": branch})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("dashboard/src/board.ts:1: private-agent-default", result.stderr)
        self.assertNotIn("board.test.ts", result.stderr)

    def test_default_scan_includes_release_helpers(self) -> None:
        cases = {
            "src/probe.rs": (f'const ROOT: &str = "{BAD_HOME}/app";', "private-home"),
            "crates/probe/src/lib.rs": (fr'const PATH: &str = r"{WINDOWS_BAD_HOME}\app";', "private-home"),
            "scripts/ensure-agentdesk-cli.sh": (f'PG_TUNNEL_SSH_TARGET="{REJECTED_MACHINE}"', "private-host"),
            "dashboard/src/main.ts": (f'const endpoint = "https://[{ULA}]:8791";', "private-network-default"),
            "dashboard/src/local.ts": ('let host = "10.0.0.5";', "private-network-default"),
            "dashboard/src/mapped.ts": (f'const endpoint = "https://[{MAPPED}]:8791";', "private-network-default"),
            "scripts/probe_pg.sh": (f'PGHOST={ULA}', "private-network-default"),
            "scripts/fqdn.sh": (f'SERVER_URL="https://{LOCAL_FQDN}:8791"', "private-network-default"),
            "routines/probe.js": (f'const prompt = home.join("{VAULT_LEAF}");', "private-vault-fallback"),
            "Makefile": (f"IDENTITY = {SIGNER}", "private-signing"),
        }
        result = self.scan_checkout({f: data for f, (data, _) in cases.items()})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for path, (_, label) in cases.items():
            self.assertIn(f"{path}:1: {label}", result.stderr)
        for value in ("fixture-account", "mac-mini-fixture", "fd12::1", "ObsidianVault", "Example Signer"):
            self.assertNotIn(value, result.stderr)

    def test_only_known_fixtures_and_public_origins_are_exempted(self) -> None:
        fixtures = {
            "src/probe.rs": 'const DOCS: &str = "https://github.com/itismyfield/AgentDesk/issues/42";',
            "src/fixture_tests.rs": 'const HOME: &str = "/Users/alice/app";',
            "dashboard/src/probe.test.ts": 'const fixture = "http://100.64.0.7:8791";',
            "scripts/default.sh": 'root="$HOME/app"; url="http://127.0.0.1:8791"',
        }
        clean = self.scan_checkout(fixtures)
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
        fixtures["src/fixture_tests.rs"] += f'\nconst SURPRISE: &str = "{BAD_HOME}/app";'
        fixtures["dashboard/src/probe.test.ts"] += f'\nconst surprise = "http://{UNLISTED_ADDR}:8791";'
        bad = self.scan_checkout(fixtures)
        self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
        self.assertIn("src/fixture_tests.rs:2: private-home", bad.stderr)
        self.assertIn("dashboard/src/probe.test.ts:2: private-network-default", bad.stderr)

    def test_path_name_and_local_term_diagnostics_never_print_private_values(self) -> None:
        result = self.scan_checkout(
            {"scripts/mac-mini-fixture.sh": "exit 0\n",
             "src/fixture-alias.rs": 'const NODE: &str = "fixture-alias";',
             "dashboard/src/probe.ts": 'const label = "fixture-alias";'},
            ("fixture-alias",),
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("scripts/<redacted>:1: private-host", result.stderr)
        self.assertIn("src/<redacted>:1: local-private-term", result.stderr)
        self.assertIn("dashboard/src/probe.ts:1: local-private-term", result.stderr)
        self.assertNotIn("fixture-alias", result.stderr)
        self.assertNotIn("mac-mini-fixture", result.stderr)

    def test_tracked_symlink_is_reported_without_opening_its_target(self) -> None:
        result = self.scan_checkout({}, symlink=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("scripts/linked.sh:1: linked or unsafe path", result.stderr)
        self.assertNotIn("fixture-account", result.stderr)
        self.assertNotIn("private-home", result.stderr)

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
                        f"{HOME_ROOT}/user-name/.adk/release",
                        f"{HOME_ROOT}/me.dev/.adk/release",
                        f"{HOME_ROOT}/example-prod/.adk/release",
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
        for number in (1, 2, 3):
            self.assertIn(f"bad.md:{number}: private-home", result.stderr)
        self.assertNotIn("/Users/", result.stderr)


if __name__ == "__main__":
    unittest.main()
