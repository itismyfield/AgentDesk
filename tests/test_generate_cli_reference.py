from collections import Counter
from pathlib import Path
import re
import sys
import unittest
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts"))

import generate_cli_reference as gen  # noqa: E402


class NamingTests(unittest.TestCase):
    def test_kebab_case_matches_clap_derivation(self) -> None:
        cases = {
            "SendToAgent": "send-to-agent",
            "DiscordSendmessage": "discord-sendmessage",
            "ReleaseMigratePostgres": "release-migrate-postgres",
            "InputMode": "input-mode",
            "report_channel_id": "report-channel-id",
        }
        for name, expected in cases.items():
            self.assertEqual(gen.kebab_case(name), expected, name)


class AttributeParsingTests(unittest.TestCase):
    def test_field_and_doc_lines_scan_each_character_at_most_once(self) -> None:
        scanned = 0

        class Body(str):
            def count(self, sub, start=0, end=None):
                nonlocal scanned
                if sub == "\n":
                    scanned += (len(self) if end is None else end) - start
                return super().count(sub, start, end)

        base_line = 17
        size = 256
        body = Body("\n".join(f"/// 입력 {i}\r\nvalue_{i}: String," for i in range(size)))
        doc_lines: set[int] = set()
        fields = gen.parse_fields(body, base_line, doc_lines)

        self.assertEqual([field.line for field in fields], [base_line + 2 * i + 1 for i in range(size)])
        self.assertEqual(doc_lines, {base_line + 2 * i for i in range(size)})
        self.assertLessEqual(scanned, len(body))

    def test_multiple_derives_preserve_source_lines_without_prefix_copies(self) -> None:
        copied_prefixes = []

        class Source(str):
            def __getitem__(self, key):
                if isinstance(key, slice) and key.start in (None, 0) and self.startswith("#[derive(", key.stop):
                    copied_prefixes.append(key.stop)
                return super().__getitem__(key)

        text = Source(
            "/// 첫 줄\r\n"
            '#[command(name = "one")]\r\n'
            "\r\n"
            "// 건너뛰기\r\n"
            "/// 둘째 줄\r\n"
            "#[allow(dead_code)] #[derive(Parser)]\r\n"
            "#[command(version)]\r\n"
            "pub struct One\r\n"
            "{\r\n"
            "    /// 입력\r\n"
            "    value: String,\r\n"
            "}\u2028"
            "/// 선택\r\n"
            "#[derive(ValueEnum)]\r\n"
            "/// 종류\r\n"
            "enum Choice {\r\n"
            "    /// 시작\r\n"
            "    Start,\r\n"
            "}"
        )
        one, choice = gen.source_items(text, "cli.rs")
        self.assertEqual((one.name, one.line, one.fields[0].line), ("One", 8, 11))
        self.assertEqual(one.docs, ["첫 줄", "둘째 줄"])
        self.assertEqual(
            [attr.raw for attr in one.attrs], ['command(name = "one")', "allow(dead_code)", "command(version)"]
        )
        self.assertEqual((choice.name, choice.line, choice.variants[0].line), ("Choice", 15, 17))
        self.assertEqual((choice.docs, choice.attrs), (["선택"], []))
        self.assertEqual(gen.clap_doc_lines(text, "cli.rs"), {1, 5, 10, 13, 14, 16})
        self.assertEqual(copied_prefixes, [])

    def test_attribute_args(self) -> None:
        parsed = gen.parse_attribute_args(
            'long = "from", value_enum, default_value_t = InputModeArg::Fifo, '
            'help = crate::x::CONTRACT, short = \'c\', alias = "starter-message"'
        )
        self.assertEqual(parsed["long"], "from")
        self.assertIs(parsed["value_enum"], True)
        self.assertEqual(parsed["default_value_t"], "InputModeArg::Fifo")
        self.assertEqual(parsed["help"], "crate::x::CONTRACT")
        self.assertEqual(parsed["short"], "c")
        self.assertEqual(parsed["alias"], "starter-message")


class RepositoryTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.reads: Counter[Path] = Counter()
        read_text = Path.read_text

        def counting_read_text(path: Path, *args, **kwargs) -> str:
            if sys._getframe(1).f_globals.get("__name__") == gen.__name__:
                cls.reads[path] += 1
            return read_text(path, *args, **kwargs)

        with mock.patch.object(Path, "read_text", counting_read_text):
            cls.rendered, cls.commands = gen.generate()
        cls.flat = gen.flatten(cls.commands)

    def test_top_level_commands_match_clap_snapshot_test(self) -> None:
        """The clap unit test in src/cli/args.rs pins the runtime command list.

        Reproducing that snapshot proves the Python name derivation matches what
        clap actually builds, without needing a cargo build here.
        """

        source = (REPO_ROOT / "src" / "cli" / "args.rs").read_text(encoding="utf-8")
        match = re.search(
            r"fn top_level_command_name_snapshot_preserves_public_cli_surface.*?let expected = vec!\[(.*?)\];",
            source,
            re.S,
        )
        self.assertIsNotNone(match, "clap snapshot test missing from src/cli/args.rs")
        expected = [name for name in re.findall(r'"([a-z0-9-]+)"', match.group(1)) if name != "help"]
        self.assertEqual([command.path[0] for command in self.commands], expected)

    def test_required_commands_and_flags_are_rendered(self) -> None:
        paths = {" ".join(command.path) for command in self.flat}
        for required in (
            "send-to-agent",
            "dashboard",
            "discord thread-create",
        ):
            self.assertIn(required, paths, required)
        for retired in ("query", "activity", "machine-compare", "cherry-merge", "monitoring", "ismcptool", "addmcptool"):
            self.assertNotIn(retired, paths)
        by_path = {" ".join(command.path): command for command in self.flat}
        for name in ("send", "send-to-agent"):
            self.assertIn("loopback Full server", by_path[name].summary, name)
        for name in ("dev-instance", "build-info", "emit-launchd-plist", "claude-hook-relay", "codex-hook-relay"):
            self.assertIn("hidden from `--help`", by_path[name].notes)
        self.assertNotIn("deprecated", by_path["discord-sendfile"].notes)
        self.assertNotIn("deprecated", by_path["discord-sendmessage"].notes)
        self.assertIn("server is unavailable", by_path["discord-sendmessage"].summary)
        flavor = next(arg for arg in by_path["emit-launchd-plist"].args if arg.display.startswith("--flavor"))
        self.assertEqual(flavor.value, "`release`")  # no `dev` variant exists
        expect_reply = next(arg for arg in by_path["send-to-agent"].args if arg.display.startswith("--expect-reply"))
        self.assertTrue(expect_reply.required)
        self.assertEqual(expect_reply.value, "`true`, `false`")
        # `help = crate::...::SEND_TARGET_CONTRACT` resolves to the const text.
        self.assertIn("Target must be channel:<id>", self.rendered)
        self.assertNotIn("SEND_TARGET_CONTRACT", self.rendered)
        self.assertEqual(self.reads[REPO_ROOT / "src" / "cli" / "args" / "command_args.rs"], 1)


if __name__ == "__main__":
    unittest.main()
