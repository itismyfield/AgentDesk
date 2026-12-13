import hashlib
import re
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DISCORD_ID = re.compile(r"(?<![0-9])[0-9]{17,20}(?![0-9])")
SEPARATED_DISCORD_ID = re.compile(r"(?<![0-9_])[0-9](?:_?[0-9]){16,19}(?![0-9_])")
FORBIDDEN_STARTER_DISCORD_ID_SHA256 = "af5c0ed8868f0b41f4f806c7ce4963b2a8a81875334d6a0762131ff754cc2bcf"
SPECIFIC_USER_HOME = re.compile(
    r"/Users/(?!REPLACE_ME\b|user\b|me\b|example\b)[A-Za-z0-9._-]+"
)


class PortableDocsExamplesTests(unittest.TestCase):
    def read(self, relative_path: str) -> str:
        return (ROOT / relative_path).read_text(encoding="utf-8")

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

    def test_turn_lease_recovery_channel_example_uses_variable(self):
        path = "docs/turn-lease-recovery.md"
        self.assertTrue(
            any(
                line.startswith("agentdesk turn-lease inspect ") and line.endswith(' --channel-id "$CHANNEL_ID"')
                for line in self.read(path).splitlines()
            ),
            path,
        )

    def test_readme_cluster_snippet_uses_starter_node_names(self):
        text = self.read("README.md")

        self.assertNotIn("instance_id: mac-mini-release", text)
        self.assertNotIn("mac-book-release", text)
        self.assertIn("instance_id: example-main-node", text)
        self.assertIn("default_preferred_labels: [example-worker]", text)
        self.assertIn("operator-init-portable.py --root ~/.adk/release", text)

        current = {"Session Hosts", "TUI Output (`tui_o`)", "Routines", "Campaigns"}
        retired = {"Kanban Pipeline", "Kanban System", "Auto-Queue System", "Pipeline"}
        features = text.split("## Features\n", 1)[1].split("\n## ", 1)[0]
        for path, feature_text, level in (
            ("README.md", features, 3),
            ("FEATURES.md", self.read("FEATURES.md"), 2),
        ):
            with self.subTest(path=path):
                headings = set(re.findall(rf"^#{{{level}}} (.+)$", feature_text, re.MULTILINE))
                self.assertEqual(
                    (sorted(current - headings), sorted(retired & headings)),
                    ([], []),
                    "missing current headings, obsolete headings",
                )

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
            discord_ids == {"1234567890123456789"},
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
