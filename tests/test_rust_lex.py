"""Unit tests for scripts.rust_lex cross-line Rust lexical stripper."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock

# Load rust_lex module
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))
import generate_inventory_docs
from generate_inventory_docs import scan_balanced
from rust_lex import StripState, cfg_item_end, strip_line
import audit_maintainability.common as audit_common
from audit_maintainability.checks import legacy_sqlite

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts" / "ci"))
import pg_test_classifier
import rust_test_sources


class CfgItemEndTests(unittest.TestCase):
    def test_rejects_multiple_top_level_match_arms(self):
        for source in (
            'K::T => if c { a } else { TEST } &K::U => PROD, _ => 0',
            "K::T => 'b: loop { break TEST; } &K::U => PROD, _ => 0",
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(ValueError, 'multiple match arms') as raised:
                    cfg_item_end(source, 0, scan_balanced)
                self.assertEqual(type(raised.exception).__name__, 'ParseError')

    def test_rejects_production_cfg_inside_range(self):
        for source in (
            '#[cfg(not(test))] fn f() { PROD; }',
            'let value = { #[ cfg ( not ( test ) ) ] PROD };',
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(ValueError, 'production cfg'):
                    cfg_item_end(source, 0, scan_balanced)

    def test_rejects_unconsumed_continuation_tokens(self):
        for tail in ('else { PROD }', '=> PROD', '.probe(TEST2),', '? ,'):
            with self.subTest(tail=tail):
                with self.assertRaisesRegex(ValueError, 'before continuation'):
                    cfg_item_end('K::T => { TEST } ' + tail, 0, scan_balanced)

    def test_statement_chains_include_arguments_and_try(self):
        for statement in ("'b: { TEST }.probe(TEST2)", "'b: { TEST }?", "'b: { TEST }.probe(TEST2)?"):
            with self.subTest(statement=statement):
                source = statement + '; PROD;'
                end = cfg_item_end(source, 0, scan_balanced)
                self.assertEqual(source[:end], statement + ';')
                self.assertEqual(source[end:], ' PROD;')

    def test_complete_boundaries_preserve_following_code(self):
        for gated, following in (
            ('hook();', ' if live { PROD; }'),
            ('if c { TEST; }', ' if live { PROD; }'),
            ('probe: { TEST },', ' ..PROD'),
            ("'b: { TEST }", '; PROD;'),
            ('K::T => { TEST }', ' &K::U => PROD,'),
        ):
            with self.subTest(gated=gated):
                source = gated + following
                self.assertEqual(source[cfg_item_end(source, 0, scan_balanced):], following)

    def test_nested_match_arrows_do_not_count_at_depth_zero(self):
        source = 'K::T => match value { A => B, B => C }, PROD'
        self.assertEqual(source[cfg_item_end(source, 0, scan_balanced):], ' PROD')


class RustLexStripperTests(unittest.TestCase):
    """Test rust_lex.StripState and strip_line() stripper behavior."""

    def test_strip_line_with_state(self):
        """StripState and strip_line should export correctly."""
        state = StripState()
        self.assertIsNotNone(state)
        # line-comment: rest of line should be blanked
        result = strip_line("let x = 1; // comment", state)
        self.assertTrue(result.startswith("let x = 1;"))
        self.assertTrue(all(c == ' ' for c in result[11:]))

    def test_string_literal_blanked(self):
        """String literals should be blanked."""
        state = StripState()
        result = strip_line('let s = "hello";', state)
        # Quote opens, content blanked
        self.assertEqual(result[8], ' ')  # start of blank
        self.assertEqual(result[-1], ';')  # semicolon preserved

    def test_char_literal_blanked(self):
        """Char literals 'x' should be blanked."""
        state = StripState()
        result = strip_line("let c = 'x';", state)
        # Char literal should be blanked
        self.assertEqual(result[0:8], "let c = ")
        self.assertEqual(result[-1], ';')

    def test_lifetime_preserved(self):
        """Lifetimes like 'a should NOT be blanked."""
        state = StripState()
        result = strip_line("let x: &'a str;", state)
        # Lifetime should be preserved (no closing quote immediately follows)
        self.assertIn("'a", result)

    def test_raw_string_blanked(self):
        """Raw strings r"…" should be blanked."""
        state = StripState()
        result = strip_line('let s = r"raw";', state)
        # Raw string should be blanked
        self.assertEqual(result[0:8], "let s = ")
        self.assertTrue(any(c == ' ' for c in result[8:14]))

    def test_block_comment_blanked(self):
        """Block comments should be blanked."""
        state = StripState()
        result = strip_line("let x = /* comment */ 1;", state)
        # Block comment region should be blanked
        self.assertTrue(any(c == ' ' for c in result[8:22]))
        self.assertTrue(result.endswith("1;"))

    def test_escaped_char_literal(self):
        """Escaped char literals like '\\n' should be blanked (raw string r\"\n\")."""
        state = StripState()
        # Use raw string to ensure backslash is literal
        result = strip_line(r"let c = '\n';", state)
        # Should be blanked
        self.assertEqual(result[0:8], "let c = ")

    def test_multiline_string_state_carry(self):
        """Multi-line strings should track state across lines."""
        state = StripState()
        # First line: quote opens, content blanked
        result1 = strip_line('let s = "start', state)
        # After quote, content is blanked
        self.assertTrue(all(c == ' ' for c in result1[8:]))
        # Inside string, state should be active
        self.assertTrue(state.in_string)
        # Middle line: all blanked
        result2 = strip_line('middle', state)
        self.assertTrue(all(c == ' ' for c in result2))
        # Last line: blanked until close
        result3 = strip_line('end";', state)
        self.assertFalse(state.in_string)

    def test_nested_block_comment(self):
        """Nested block comments should track depth."""
        state = StripState()
        result = strip_line("/* outer /* inner */ still */", state)
        # All should be blanked
        self.assertTrue(all(c == ' ' for c in result))

    def test_byte_string_blanked(self):
        """Byte strings b"…" should be fully blanked."""
        state = StripState()
        result = strip_line('let b = b"test";', state)
        # After b quote should be blanked
        self.assertTrue(any(c == ' ' for c in result[8:]))


class RustSourceInventoryTests(unittest.TestCase):
    def test_library_inventory_reads_each_workspace_manifest_once(self):
        files = {
            "Cargo.toml": '[package]\nname = "z-root"\n[workspace]\n'
                          'members = [".", "crates/*"]\nexclude = ["crates/skip"]\n',
            "src/lib.rs": "#[test]\nfn root_case() {}\n",
            "crates/member/Cargo.toml": '[package]\nname = "a-member"\n[lib]\npath = "../../shared/lib.rs"\n',
            "shared/lib.rs": 'include!(concat!(env!("CARGO_MANIFEST_DIR"), "/cases.rs"));\n',
            "crates/member/cases.rs": "#[test]\nfn member_case() {}\n",
            "crates/member/src/bin/tool.rs": 'fn main() {}\ninclude!("../../tool_cases.rs");\n',
            "crates/member/tool_cases.rs": "#[test]\nfn bin_case() {}\n",
            "crates/skip/Cargo.toml": '[package]\nname = "skip"\n',
            "crates/skip/src/lib.rs": "#[test]\nfn excluded_case() {}\n",
        }
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            for rel, source in files.items():
                path = root / rel
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source, encoding="utf-8")

            manifest_reads = []
            read_text = Path.read_text

            def record_read(path, *args, **kwargs):
                if path.name == "Cargo.toml":
                    manifest_reads.append(path.relative_to(root).as_posix())
                return read_text(path, *args, **kwargs)

            with mock.patch.object(Path, "read_text", record_read):
                libraries = rust_test_sources.lib_tests_by_binary(root)

            self.assertEqual(list(libraries), ["z-root", "a-member"])
            self.assertEqual(
                {binary: set(inv.tests) for binary, (_, inv) in libraries.items()},
                {"z-root": {"root_case"}, "a-member": {"member_case"}},
            )
            self.assertEqual(
                {path.relative_to(root).as_posix() for path in libraries["z-root"][1].reached},
                {"src/lib.rs", "shared/lib.rs", "crates/member/cases.rs", "crates/member/src/bin/tool.rs",
                 "crates/member/tool_cases.rs"},
            )
            self.assertCountEqual(manifest_reads, ["Cargo.toml", "crates/member/Cargo.toml"])


class PgClassifierExternalModuleTests(unittest.TestCase):
    def test_external_scan_lexes_only_files_with_declaration_candidates(self):
        files = {
            "Cargo.toml": '[package]\nname = "x"\n',
            "src/lib.rs": "mod plain;\n#[cfg(test)] /* gap */\nmod /* gap */ ext_tests;\n",
            "src/plain.rs": "pub fn plain() -> u8 { 1 }\n",
            "src/ext_tests.rs": "#[test]\nfn ext() {}\n",
        }
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel, text in files.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text(text)
            inventory = rust_test_sources.lib_inventory(root)
            lexed: list[str] = []
            real = pg_test_classifier.strip_rust

            def recording(source: str) -> str:
                lexed.append(source)
                return real(source)

            with mock.patch.object(pg_test_classifier, "strip_rust", recording):
                found = pg_test_classifier._external_test_files(root, inventory, [0], [])
        self.assertEqual(found, {(root / "src/ext_tests.rs").resolve()})
        self.assertNotIn(files["src/plain.rs"], lexed)
        self.assertNotIn(files["src/ext_tests.rs"], lexed)


class FunctionIndexLineTests(unittest.TestCase):
    def test_function_lines_match_lf_count_without_rescanning(self):
        source = "\n\n  fn alpha() {}\npub\n  async fn\n    beta(x: u8) {}\n\n\nfn alpha() {}\nfn gamma() {}\n"
        spans: list[tuple[int, int]] = []

        class CountingText(str):
            def count(self, sub, start=0, end=sys.maxsize):
                spans.append((start, min(end, len(self))))
                return str.count(self, sub, start, end)

        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "routes.rs"
            path.write_text(source, encoding="utf-8")
            with mock.patch.object(generate_inventory_docs, "read_text", lambda _: CountingText(source)):
                by_file, by_name = generate_inventory_docs.build_function_index([path])

        expected = [
            (m.group(1), source.count("\n", 0, m.start()) + 1)
            for m in generate_inventory_docs.FN_RE.finditer(source)
        ]
        self.assertEqual(expected, [("alpha", 1), ("beta", 4), ("alpha", 7), ("gamma", 10)])
        self.assertEqual(by_file, {path: {"alpha": 7, "beta": 4, "gamma": 10}})
        self.assertEqual(
            [(name, line) for name, entries in by_name.items() for _, line in entries],
            [("alpha", 1), ("alpha", 7), ("beta", 4), ("gamma", 10)],
        )
        self.assertEqual(spans, sorted(spans))
        for (_, previous_end), (start, _) in zip(spans, spans[1:]):
            self.assertLessEqual(previous_end, start)


class LegacySqliteCandidateTests(unittest.TestCase):
    def test_only_candidate_sources_reach_comment_stripper(self):
        files = {
            "src/services/plain.rs": "fn plain() -> u32 {\n    1\n}\n",
            "src/services/split.rs": "fn split() {}\nuse rusq/* fixture */lite::Connection;\n",
        }
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel, body in files.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text(body, encoding="utf-8")
            with mock.patch.object(audit_common, "REPO_ROOT", root), mock.patch.object(
                audit_common, "SRC_ROOT", root / "src"
            ), mock.patch.object(audit_common, "SCRIPTS_ROOT", root / "scripts"), mock.patch.object(
                legacy_sqlite, "strip_rust_comments", wraps=legacy_sqlite.strip_rust_comments
            ) as stripper:
                hits = list(legacy_sqlite.CHECK.runner(set()))
        self.assertEqual(stripper.call_count, 1)
        self.assertEqual(
            [(hit.file, hit.line, hit.message) for hit in hits],
            [("src/services/split.rs", 2, "legacy SQLite reference: `rusqlite`")],
        )


if __name__ == "__main__":
    unittest.main()
