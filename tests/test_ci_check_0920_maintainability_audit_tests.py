import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from tests.test_ci_script_check_shards import REPO_ROOT


class DirectDiscordReactionCandidates(unittest.TestCase):
    def test_only_marker_files_are_stripped_and_split_calls_still_report(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "scripts"))
        import audit_maintainability.common as common
        from audit_maintainability.checks import direct_discord_reactions as check

        sender = "fn send() {\n    let _ = 1;\n    ch.add_reac/* split */tion(&http);\n}\n"
        with tempfile.TemporaryDirectory(prefix="direct-reaction-") as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src/idle.rs").write_text("fn idle() {\n    // quiet\n}\n", encoding="utf-8")
            (root / "src/sender.rs").write_text(sender, encoding="utf-8")
            with mock.patch.object(common, "REPO_ROOT", root), \
                    mock.patch.object(common, "SRC_ROOT", root / "src"), \
                    mock.patch.object(check, "strip_rust_comments",
                                      wraps=common.strip_rust_comments) as strip:
                findings = list(check.CHECK.runner(set()))
        stripped = common.strip_rust_comments(sender)
        offset = stripped.index("add_reaction(")
        key = common.stable_finding_key(
            "direct_discord_reactions", "src/sender.rs",
            check._snippet_context(stripped, offset, "add_reaction("))
        self.assertEqual(strip.call_count, 1)
        self.assertEqual([(f.file, f.line, f.extra["allowlist_key"]) for f in findings],
                         [("src/sender.rs", 3, key)])
