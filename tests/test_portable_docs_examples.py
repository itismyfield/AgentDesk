import hashlib
import re
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
FORBIDDEN_STARTER_DISCORD_ID_SHA256 = "af5c0ed8868f0b41f4f806c7ce4963b2a8a81875334d6a0762131ff754cc2bcf"
SPECIFIC_USER_HOME = re.compile(
    r"/Users/(?!REPLACE_ME\b|user\b|me\b|example\b)[A-Za-z0-9._-]+"
)
DISCORD_ID = re.compile(
    r"(?<![0-9])[0-9]{17,20}(?![0-9])|(?<![0-9_])[0-9](?:_?[0-9]){16,19}(?![0-9_])"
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
        candidates = set(re.findall(r"(?<![0-9])[0-9]{17,20}(?![0-9])", text))
        candidates.update(
            value.replace("_", "")
            for value in re.findall(r"(?<![0-9_])[0-9](?:_?[0-9]){16,19}(?![0-9_])", text)
        )
        self.assertFalse(
            any(hashlib.sha256(value.encode()).hexdigest() == FORBIDDEN_STARTER_DISCORD_ID_SHA256
                for value in candidates),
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
            any(line.startswith("agentdesk turn-lease inspect ")
                and line.endswith(' --channel-id "$CHANNEL_ID"')
                for line in self.read(path).splitlines()),
            path,
        )

    def test_readme_cluster_snippet_uses_starter_node_names(self):
        text = self.read("README.md")

        self.assertNotIn("instance_id: mac-mini-release", text)
        self.assertNotIn("mac-book-release", text)
        self.assertIn("instance_id: example-main-node", text)
        self.assertIn("default_preferred_labels: [example-worker]", text)
        self.assertIn("operator-init-portable.py --root ~/.adk/release", text)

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

    def test_codex_herdr_bootstrap_report_names_canary_without_numeric_id(self):
        text = self.read("docs/statecharts/session-lifecycle/codex-herdr-bootstrap.report.md")
        line = next((line for line in text.splitlines() if "The Codex canary channel" in line), "")
        self.assertTrue(
            DISCORD_ID.search(line) is None,
            "The example must omit numeric Discord IDs",
        )
        self.assertTrue(
            "`codex_tui::canary::CANARY_CHANNEL`" in line,
            "The canary report must reference the channel constant",
        )

    def test_herdr_handoff_observation_uses_channel_name(self):
        text = self.read("docs/statecharts/session-lifecycle/herdr-handoff-nonce.report.md")
        line = next((line for line in text.splitlines() if "Observed 11-15 16:2x" in line), "")
        self.assertTrue(
            DISCORD_ID.search(line) is None,
            "The example must omit numeric Discord IDs",
        )
        self.assertTrue(
            "`claude-tui-2-e2e`" in line,
            "The handoff observation must identify the channel by name",
        )

    def test_relay_continuity_waiver_uses_approved_channel_variable(self):
        text = self.read("docs/runbooks/post-deploy-relay-continuity-smoke.md")
        line = next(
            (line for line in text.splitlines() if "For a coordinator-approved degraded cause" in line),
            "",
        )
        self.assertTrue(
            DISCORD_ID.search(line) is None,
            "The example must omit numeric Discord IDs",
        )
        self.assertTrue(
            'AGENTDESK_DEPLOY_ALLOW_DEGRADED="tui_o:schema_blocked:${APPROVED_CHANNEL_ID}"' in line,
            "The waiver example must expand the approved channel variable in double quotes",
        )


if __name__ == "__main__":
    unittest.main()
