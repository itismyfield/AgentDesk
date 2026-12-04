import hashlib
import re
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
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

    def test_portable_docs_do_not_embed_operator_user_home(self):
        for relative_path in (
            "docs/source-of-truth.md",
            "docs/claude-md-load-order.md",
        ):
            with self.subTest(path=relative_path):
                text = self.read(relative_path)
                self.assertIsNone(SPECIFIC_USER_HOME.search(text))


if __name__ == "__main__":
    unittest.main()
