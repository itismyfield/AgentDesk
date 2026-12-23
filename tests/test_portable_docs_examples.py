import ast
import hashlib
import os
import re
import subprocess
import sys
import time
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DISCORD_ID = re.compile(r"(?<![0-9])[0-9]{17,20}(?![0-9])")
SEPARATED_DISCORD_ID = re.compile(r"(?<![0-9])(?<![0-9]_)[0-9](?:_?[0-9]){16,19}(?![0-9]|_[0-9])")
FORBIDDEN_STARTER_DISCORD_ID_SHA256 = "af5c0ed8868f0b41f4f806c7ce4963b2a8a81875334d6a0762131ff754cc2bcf"
SPECIFIC_USER_HOME = re.compile(
    r"/Users/(?!REPLACE_ME\b|user\b|me\b|example\b)[A-Za-z0-9._-]+"
)


def live_declarations():
    declarations = {
        "scripts/dev_instance/driver_admission.py": {"OPERATING_BOT_IDS"},
        "scripts/dev_instance/profile.py": {"TEST_ANTIGRAVITY_APP_ID"},
        "scripts/e2e/tui_relay/assertions.py": {"OUR_BOT_ID", "PROVIDER_BOT_IDS"},
        "scripts/e2e/tui_relay/known_gap.py": {"BOT_ID", "SETUP_BOT_ID"},
    }
    locations = set()
    for path, names in declarations.items():
        if not (ROOT / path).is_file():
            continue
        for statement in ast.parse((ROOT / path).read_text(encoding="utf-8")).body:
            if isinstance(statement, ast.Assign) and any(
                isinstance(target, ast.Name) and target.id in names for target in statement.targets
            ):
                for node in ast.walk(statement.value):
                    if isinstance(node, ast.Constant) and isinstance(node.value, str) and DISCORD_ID.fullmatch(node.value):
                        locations.add((path, node.lineno, node.value))
    for path, name in (
        ("src/services/codex_tui/canary.rs", "CANARY_CHANNEL"),
    ):
        if not (ROOT / path).is_file():
            continue
        constant = re.compile(rf'pub const {name}: (?:u64|&str) = "?([0-9_]+)"?;')
        for number, line in enumerate((ROOT / path).read_text(encoding="utf-8").splitlines(), 1):
            if value := constant.match(line):
                locations.add((path, number, value[1].replace("_", "")))
    return locations


class PortableDocsExamplesTests(unittest.TestCase):
    def read(self, relative_path: str) -> str:
        return (ROOT / relative_path).read_text(encoding="utf-8")

    def test_offline_discord_examples_and_published_replay_are_anonymous(self):
        allowed = live_declarations()
        live_ids = {value for _, _, value in allowed}
        known = {FORBIDDEN_STARTER_DISCORD_ID_SHA256}
        if digest_file := os.environ.get("AGENTDESK_TEST_CHANNEL_ID_HASHES"):
            known.update(Path(digest_file).read_text(encoding="ascii").splitlines())
        horizon = time.time() * 1000 + 7 * 86_400_000
        search = subprocess.run(
            ["git", "grep", "-InzE", "[0-9](_?[0-9]){16,19}", "--", "."],
            cwd=ROOT, stdout=subprocess.PIPE, check=False,
        )
        self.assertIn(search.returncode, (0, 1))
        hits = set()
        for match in search.stdout.split(b"\n"):
            if not match:
                continue
            path, number, content = match.decode("utf-8", "replace").split("\0", 2)
            values = set(DISCORD_ID.findall(content))
            values.update(value.replace("_", "") for value in SEPARATED_DISCORD_ID.findall(content))
            for value in values:
                if (path, int(number), value) in allowed:
                    continue
                era = (int(value) >> 22) + 1_420_070_400_000
                if (value in live_ids or hashlib.sha256(value.encode()).hexdigest() in known
                        or ("000000" not in value and "discord-id-ok" not in content
                            and 1_704_067_200_000 <= era <= horizon)):
                    hits.add(f"{path}:{number}")
        replay = subprocess.run(
            [sys.executable, "scripts/check-portable-paths.py", "docs/e2e-continuous/s0-replay.json",
             "docs/e2e-continuous/s0-replay.md"],
            cwd=ROOT, capture_output=True, text=True,
        )
        if replay.returncode:
            hits.update(line.split(": ", 1)[0] for line in replay.stderr.splitlines())
            self.assertTrue(replay.stderr.strip(), "S0 replay scan failed")
        if hits:
            self.fail("Non-anonymous Discord examples or replay paths:\n" + "\n".join(sorted(hits)))

    def test_starter_example_config_uses_portable_placeholders(self):
        path = "agentdesk.example.yaml"
        text = self.read(path)

        self.assertNotIn("mac-mini-release", text)
        self.assertNotIn("mac-book-release", text)
        self.assertNotIn("itismyfield", text)
        candidates = set(DISCORD_ID.findall(text))
        candidates.update(value.replace("_", "") for value in SEPARATED_DISCORD_ID.findall(text))
        self.assertFalse(
            any(
                hashlib.sha256(value.encode()).hexdigest() == FORBIDDEN_STARTER_DISCORD_ID_SHA256
                for value in candidates
            ),
            path,
        )
        self.assertIn("example-main-node", text)
        self.assertIn("example-worker-node", text)
        self.assertIn("intake_routing:", text)
        self.assertIn('mode: "observe"', text)
        self.assertIn("YOUR_GUILD_ID", text)
        self.assertIn("YOUR_DEV_CATEGORY_ID", text)
        self.assertIn("YOUR_OPERATIONS_CATEGORY_ID", text)
        self.assertEqual(text.count("shared_prompt:"), 1)
        self.assertNotIn("/IDENTITY.md", text)

    def test_readme_cluster_snippet_uses_starter_node_names(self):
        text = self.read("README.md")

        self.assertNotIn("instance_id: mac-mini-release", text)
        self.assertNotIn("mac-book-release", text)
        cluster = re.search(r"(?ms)^```yaml\ncluster:\n(.*?)^```$", text)
        self.assertIsNotNone(cluster, "README cluster YAML example is missing")
        self.assertIn("instance_id: example-main-node", cluster.group(1))
        self.assertNotIn("default_preferred_labels:", cluster.group(1))
        self.assertIn("operator-init-portable.py --root ~/.adk/release", text)

    def test_session_host_guidance_matches_supported_paths(self):
        readme = self.read("README.md")
        current = readme.split("\n## Direction\n", 1)[0]
        current += readme.split("\n## Limitations\n", 1)[1].split("\n## ", 1)[0]
        features = self.read("FEATURES.md").split("\n## Routines\n", 1)[0]
        for path, text in (("README.md", current), ("FEATURES.md", features)):
            with self.subTest(path=path):
                self.assertIsNone(re.search(
                    r"(?i)\b(?:can use|falls back to)\s+`?ProcessBackend\b"
                    r"|\bwithout either,?\s+a backend process mode\b", text
                ), "A missing session host does not enable a process fallback")
                self.assertRegex(text, r"(?i)\bHerdr\b[^.\n]*\bendpoint")
                self.assertRegex(text, r"(?i)\b(?:legacy tmux|tmux[^.\n]*(?:legacy|retir))")
                self.assertRegex(text, r"(?i)\bheadless\b")
                self.assertRegex(text, r"(?i)\breattach\w*\b")
        with self.subTest(path="agentdesk.example.yaml"):
            example = self.read("agentdesk.example.yaml")
            self.assertIsNone(re.search(
                r"(?im)^\s*#\s*(?:for tmux-only use\b|add this worker's channel to session_hosts\.tmux_channels\b)",
                example,
            ), "New TUI channels must not be directed to a tmux-only setup")
            template = example.split("# session_hosts:\n", 1)[1].split("\nsession_hosts:", 1)[0]
            self.assertRegex(template, r"(?m)^# +default_endpoint: +\S+")
            self.assertNotRegex(template, r"(?m)^# +tmux_channels:")

    def test_readme_quick_start_matches_release_install_contract(self):
        quick_start = self.read("README.md").split("## Quick Start\n", 1)[1].split("\n## ", 1)[0]
        with self.subTest("published artifacts"):
            self.assertEqual(
                re.findall(r"^\| ([^|]+) \| `(agentdesk-[^ `]+)` \|$", quick_start, re.MULTILINE),
                [
                    ("macOS (Apple Silicon)", "agentdesk-darwin-aarch64.tar.gz"),
                    ("Windows (x86_64)", "agentdesk-windows-x86_64.zip"),
                    ("Linux (x86_64)", "agentdesk-linux-x86_64.tar.gz"),
                ],
            )
        macos = quick_start.split("### One-Click Install (macOS)", 1)[1].split("\n### ", 1)[0]
        with self.subTest("macOS fallback"):
            self.assertRegex(macos, r"(?i)Intel Macs?.*build from source")
            self.assertRegex(macos, r"(?i)no stable release.*matching archive")
            self.assertRegex(macos, r"(?i)checksum.*stops installation instead of switching")
        with self.subTest("manual verification"):
            self.assertIn("download `checksums.txt` from the same release", quick_start)
            self.assertIn("Get-FileHash", quick_start)
            self.assertIn("sha256sum --strict --check", quick_start)
        with self.subTest("Windows and Linux source alternative"):
            self.assertRegex(quick_start, r"If the matching archive is not available.*Build from Source")
            self.assertRegex(quick_start, r"(?i)Windows:.*agentdesk\.exe init")

    def test_tui_relay_plan_uses_portable_channel_id_examples(self):
        text = self.read("docs/plans/tui-relay-e2e-stabilization.md")
        source = next(line for line in text.splitlines() if "**Channel ID 소스**" in line)

        self.assertIn("`agentdesk.yaml`이 canonical", source)
        self.assertIn("`/api/discord/bindings`", source)
        self.assertIn("검증용", source)
        self.assertIsNone(re.search(r"\b\d{15,}\b", source))

    def test_relay_i20_uses_example_channel_id(self):
        section = self.read("docs/relay-state-contract.md").split("## I20.", 1)[1].split("\n## ", 1)[0]
        observation = next(
            (item for item in section.split("\n- ") if "#5951 (b) shape" in item), ""
        )
        self.assertIsNotNone(
            re.search(r"\bon channel\s+EXAMPLE_CHANNEL_ID\b", observation),
            "The I20 queue-wedge observation must use the example channel ID",
        )

    def test_portable_docs_do_not_embed_operator_user_home(self):
        for relative_path in (
            "docs/source-of-truth.md",
            "docs/claude-md-load-order.md",
        ):
            with self.subTest(path=relative_path):
                text = self.read(relative_path)
                self.assertIsNone(SPECIFIC_USER_HOME.search(text))

    def test_session_naming_probe_uses_synthetic_discord_id(self):
        text = self.read("docs/session-naming.design.md")
        appendix = re.search(r"(?ms)^# 부록 D\.[^\n]*\n(.*?)^# 부록 E\.", text)
        self.assertIsNotNone(appendix, "session naming probe appendix is missing")
        discord_ids = set(DISCORD_ID.findall(appendix.group(1)))
        # The long-label probe uses repeated digits to exercise byte limits.
        discord_ids.difference_update({"1" * 20, "2" * 20})
        self.assertTrue(
            discord_ids == {"1255500000250000000"},
            "the session naming probe must use the synthetic Discord ID throughout",
        )

    def test_health_port_checklist_uses_synthetic_channel(self):
        text = self.read("docs/health-port-unification-checklist.md")
        verification = [
            line for line in text.splitlines() if line.startswith("- `/api/discord/send` on ")
        ]
        self.assertEqual(len(verification), 1)
        self.assertTrue(
            re.search(r"(?<![0-9])[0-9]{17,20}(?![0-9])", verification[0]) is None,
            "the verification example contains a numeric Discord channel ID",
        )
        self.assertTrue(
            "(channel:example-channel)" in verification[0],
            "the verification example must use the synthetic channel marker",
        )


    def test_relay_contract_i19_redrive_observation_names_no_channel_id(self):
        # #8476: the I19 observation keeps its window and count but not a real channel ID.
        section = self.read("docs/relay-state-contract.md").split("## I19.", 1)[1].split("\n## ", 1)[0]
        observation = next(p for p in section.split("\n- ") if "behind the read head" in p)
        self.assertIn("2026-09-16 12:42..13:53: eight such redrives", " ".join(observation.split()))
        self.assertEqual(len(DISCORD_ID.findall(observation)), 0, "I19 observation embeds a Discord ID")

    def test_t5_recovery_evidence_uses_issue_reference(self):
        # #8476: the 2026-09-14 acceptance boundary cites the message by number, not by a channel URL.
        text = self.read("docs/agent-maintenance/t5-t6-removal-inventory.md")
        section = text.split("## 현재 승인·수용 경계 (2026-09-14)", 1)[1].split("\n## ", 1)[0]
        channel_urls = re.findall(r"discord\.com/channels/@me/[0-9]+", section)
        self.assertEqual(len(channel_urls), 0, "acceptance boundary links a numeric Discord channel")
        self.assertIn("[#5833 교정 증거](https://github.com/itismyfield/AgentDesk/issues/5833#issuecomment-", section)

if __name__ == "__main__":
    unittest.main()
