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
import rust_lex
from rust_lex import StripState, cfg_item_end, strip_line
import audit_maintainability.common as audit_common
from audit_maintainability.checks import legacy_sqlite

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts" / "ci"))
import pg_test_classifier
import rust_test_sources


class CfgItemEndTests(unittest.TestCase):
    def test_rejects_multiple_top_level_match_arms(self):
        for arms in (
            'K::T => if c { a } else { TEST } &K::U => PROD, _ => 0',
            "K::T => 'b: loop { break TEST; } &K::U => PROD, _ => 0",
        ):
            source = "match value { " + arms + " }"
            with self.subTest(source=source):
                with self.assertRaisesRegex(rust_lex.ParseError, 'multiple match arms'):
                    cfg_item_end(source, source.index("K::T"))

    def test_rejects_production_cfg_inside_range(self):
        for item in (
            '#[cfg(not(test))] fn f() { PROD; }',
            'let value = { #[ cfg ( not ( test ) ) ] PROD };',
        ):
            with self.subTest(item=item):
                with self.assertRaisesRegex(rust_lex.ParseError, 'production cfg'):
                    cfg_item_end("fn run() { " + item + " }", len("fn run() { "))

    def test_rejects_unconsumed_continuation_tokens(self):
        for tail in ('else { PROD }', '=> PROD', '.probe(TEST2),', '? ,'):
            with self.subTest(tail=tail):
                with self.assertRaisesRegex(rust_lex.ParseError, 'before continuation'):
                    cfg_item_end('match k { K::T => { TEST } ' + tail + ' }', len('match k { '))

    def test_statement_chains_include_arguments_and_try(self):
        for statement in ("'b: { TEST }.probe(TEST2)", "'b: { TEST }?", "'b: { TEST }.probe(TEST2)?"):
            with self.subTest(statement=statement):
                source = 'fn f() { ' + statement + '; PROD; }'
                end = cfg_item_end(source, source.index("'b"))
                self.assertEqual(source[:end], 'fn f() { ' + statement + ';')
                self.assertEqual(source[end:], ' PROD; }')

    def test_complete_boundaries_preserve_following_code(self):
        for prefix, gated, following in (
            ('fn f() { ', 'hook();', ' if live { PROD; } }'),
            ('fn f() { ', 'if c { TEST; }', ' if live { PROD; } }'),
            ('fn f() { ', 'if c { TEST; }', ' { PROD; } }'),
            ('fn f() { ', 'if { cond() } { TEST; }', ' { PROD; } }'),
            ('fn f() { ', 'if let Foo { x } = v { TEST; }', ' { PROD; } }'),
            ('fn f() { ', 'if c { TEST; }', ' ..prod; }'),
            ('Values { ', 'probe: { TEST },', ' ..PROD }'),
            ('fn f() { ', "'b: { TEST }", '; PROD; }'),
            ('match k { ', 'K::T => { TEST }', ' &K::U => PROD, }'),
            ('struct Record { ', 'pub(crate) field: Pair<A,B>,', ' keep: bool }'),
            ('struct S<T = u8> { ', 'x: Pair<T, B>,', ' keep: bool }'),
            ('struct S<const N: usize = {8 >> 1}> { ', 'x: Pair<A,B>,', ' keep: bool }'),
            ('fn f() { ', 'for Pattern { a } in list { use_it(a) }', ' keep(); }'),
            ('struct Record(', 'pub Pair<A, Outer<fn(A,B) -> C>>,', ' usize);'),
            ('fn f<T, U>(', 'field: Wrapper<Pair<T, U>, {1 < 2}>,', ' prod: P) { live(); }'),
            ('enum E { V { ', 'field: Pair<A,B>,', ' live: P } }'),
            ('enum E { U { v: T }, V(', 'Pair<A,B>,', ' P) }'),
            ('enum E { ', 'Test = if 0 < 1 { 2 } else { 3 },', ' Production = 4 }'),
            ('let xs = [', 'a < b,', ' keep::<A,B>()];'),
            ('sink(', 'x < y,', ' prod > 0);'),
            ('sink(', 'move |a, b| a < b,', ' prod());'),
            ('sink(', '|x: Pair<A,B>, y| x.test(y),', ' prod());'),
            ('sink(', 'x as Map<A,B>,', ' prod());'),
            ('sink(', '<Pair<A,B> as T<C,D>>::make()', ');'),
            ('Values { ', 'test: 0 < 1,', ' live: read::<A,B>() > 0 }'),
            ('match k { ', 'K::T { n } if n < 1 => do_it::<A,B>(),', ' _ => PROD }'),
            ('match k { ', '<A as T<B,C>>::ITEM => false,', ' _ => true }'),
            ('thread_local! { ', 'static A: Cell<u8> = const { Cell::new(0) };', ' static B: T = B; }'),
            ('fn f() { ', 'let val = r##"a, }\r\n// hi"## /* , > */;', ' PROD(); }'),
            ('mod m { ', 'const V: Pair<A,B> = Pair { a: 0, b: 1 };', ' fn prod() {} }'),
            ('mod m { ', 'fn f<const N: usize>() -> Pair<A, B> { todo!() }', ' fn prod() {} }'),
        ):
            with self.subTest(gated=gated):
                source = prefix + "#[cfg(test)] " + gated + following
                for start in (len(prefix), len(prefix + "#[cfg(test)]")):
                    self.assertEqual(source[cfg_item_end(source, start):], following)

    def test_cast_comparisons_preserve_following_fields_and_blocks(self):
        for expr in (
            'flag as u8 & 1 < 2', 'n as usize * 2 < 10', 'ok as bool && a < b', 'x as u8 ^ 1 < 2',
            'ok as bool && a < b && c < d', 'n as usize > 1 && a < b',
        ):
            for prefix, gated, following in (
                ('Values { ', f'test_only: {expr},',
                 ' production: row.try_get::<i32, _>("count").unwrap_or(0) > 0 }'),
                ('fn f() { ', f'if {expr} {{ probe(); }}', ' if live { PROD; } }'),
            ):
                with self.subTest(gated=gated):
                    source = prefix + '#[cfg(test)] ' + gated + following
                    self.assertEqual(source[cfg_item_end(source, len(prefix)):], following)

    def test_adjacent_less_equal_after_cast_preserves_product_field(self):
        prefix = 'Values { #[cfg(test)] test_only: bytes.len() as u64 '
        following = ' production: row.try_get::<i32, _>("count").unwrap_or(0) > 0 }'
        source = prefix + '<= cap,' + following
        start = source.index('#[')
        self.assertEqual(source[cfg_item_end(source, start):], following)
        for split in ('< =', '</* gap */='):
            with self.subTest(split=split), self.assertRaisesRegex(rust_lex.ParseError, 'unclosed Rust type arguments'):
                cfg_item_end(prefix + split + ' cap, production: keep() }', start)

    def test_expression_blocks_end_cast_type_context(self):
        for gated, following in (
            ('if x as bool { test_only(); } else if a < b { test_only_2(); }', ' if live > 0 { prod(); } }'),
            ('let x = match x as u8 { 0 => 1, _ => 2 } < 3;', ' prod(); }'),
        ):
            with self.subTest(gated=gated):
                source = 'fn f() { #[cfg(test)] ' + gated + following
                self.assertEqual(source[cfg_item_end(source, source.index('#[')):], following)

    def test_labeled_loop_initializer_stays_in_expression_context(self):
        source = "fn f() { #[cfg(test)] let x = 'a: while a < b { break; }; prod(); }"
        self.assertEqual(source[cfg_item_end(source, source.index('#[')):], ' prod(); }')

    def test_casts_keep_pointer_reference_and_function_type_arguments(self):
        for cast in (
            'value as *const *mut Pair<A, B>', 'value as &&Pair<A, B>', "value as &'a &'b Pair<A, B>",
            "value as *const &'a mut &Pair<A, B>",
            'value as unsafe extern "C" fn(&T) -> Option<*const Pair<A, B>>',
            'value as fn() -> *const Pair<A, B> as usize & mask < limit',
            'value as *const Pair<A, B> as usize & mask < limit',
            'value as IntAlias<A, B> & mask < limit',
        ):
            with self.subTest(cast=cast):
                source = f'sink(#[cfg(test)] {cast}, keep());'
                self.assertEqual(source[cfg_item_end(source, len('sink(')):], ' keep());')

    def test_extern_item_preserves_following_product_function(self):
        for item in ('unsafe extern "C" { fn mock(); }', 'extern "C" { fn mock(); }',
                     'unsafe extern "C" fn mock() {}', 'extern "C" fn mock() {}'):
            with self.subTest(item=item):
                source = f'#[cfg(test)] {item} fn prod() {{}}'
                self.assertEqual(source[cfg_item_end(source, 0):], ' fn prod() {}')

    def test_raw_identifiers_preserve_cfg_context(self):
        for prefix, gated, following in (
            ('enum E { r#type(', 'Pair<A, B>,', ' P), U }'),
            ('fn r#match<T, U>(', 'value: Pair<T, U>,', ' prod: P) {}'),
            ('r#thread_local! { ', 'static X: Cell<u8> = const { Cell::new(0) };', ' static Y: T = T; }'),
        ):
            with self.subTest(prefix=prefix):
                source = prefix + '#[cfg(test)] ' + gated + following
                self.assertEqual(source[cfg_item_end(source, len(prefix)):], following)
        source = 'r#opaque!(#[cfg(test)] x: Pair<A, B>, keep);'
        with self.assertRaisesRegex(rust_lex.ParseError, 'cfg boundary in macro fragment'):
            cfg_item_end(source, source.index('#['))

    def test_nested_match_arrows_do_not_count_at_depth_zero(self):
        source = 'match k { K::T => match value { A => B, B => C }, _ => PROD }'
        self.assertEqual(source[cfg_item_end(source, source.index('K::T')):], ' _ => PROD }')

    def test_rejects_uncertain_macro_fragment_and_unclosed_generic(self):
        for source in ('unknown!(#[cfg(test)] secret: Pair<A,B>, keep)',
                       'struct S { #[cfg(test)] x: Pair<A,B, live: bool }',
                       'fn f() { #[cfg(test)] fail::<Foo<{8 >> 1}>(); live(); }'):
            with self.subTest(source=source), self.assertRaises(rust_lex.ParseError):
                cfg_item_end(source, source.index("#"))

    def test_full_fidelity_tokens_keep_raw_offsets_and_values(self):
        from audit_maintainability import rust_accessor_scan

        source = 'r#try_get /* x */ ("A\\n",\r\nr##"a,\r\nb"##)'
        ts = rust_lex.tokens(source)
        self.assertIs(rust_accessor_scan.tokens, rust_lex.tokens)
        self.assertEqual([(t.value, t.start, t.line, t.kind) for t in ts], [
            ('try_get', 0, 1, 'code'), ('(', source.index('('), 1, 'code'),
            ('"A\\n"', source.index('"'), 1, 'literal'), (',', source.index(','), 1, 'code'),
            ('r##"a,\r\nb"##', source.index('r##'), 2, 'literal'),
            (')', len(source) - 1, 3, 'code'),
        ])
        self.assertEqual(rust_accessor_scan.pairs(ts), {1: 5})


class RustLexStripperTests(unittest.TestCase):
    """Test rust_lex.StripState and strip_line() stripper behavior."""

    def test_blank_segments_substitutes_only_requested_runs_once(self):
        source = 'let x = "a\nb"; /* c\nd */ f(); // e\n'
        comments_removed = 'let x = "a\nb";     \n     f();     \n'
        code = 'let x =   \n  ;     \n     f();     \n'
        comments = ["/* c\n", "d */", "// e\n"]
        literals = ['"a\n', 'b"']
        comment_only = {rust_lex.COMMENT}
        both = {rust_lex.COMMENT, rust_lex.LITERAL}
        newlines = [i for i, char in enumerate(source) if char == "\n"]
        for kinds, expected, runs in (
            ((comment_only,), (comments_removed,), comments),
            ((both, comment_only), (code, comments_removed), literals + comments),
        ):
            with (
                self.subTest(kinds=kinds),
                mock.patch.object(rust_lex, "re", wraps=rust_lex.re) as regex,
                mock.patch.object(rust_lex, "_NON_NEWLINE", wraps=rust_lex._NON_NEWLINE) as pattern,
            ):
                views = rust_lex.blank_segments(source, *kinds)
                self.assertEqual(views, expected)
                for view in views:
                    self.assertEqual(len(view), len(source))
                    self.assertEqual([i for i, char in enumerate(view) if char == "\n"], newlines)
                calls = regex.sub.call_args_list + pattern.sub.call_args_list
                self.assertCountEqual([call.args[-1] for call in calls], runs)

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

    def test_trailing_backslash_in_strings(self):
        state = StripState()
        self.assertEqual(strip_line('let s = "abc\\', state), "let s =      ")
        self.assertTrue(state.in_string)
        self.assertEqual(strip_line('\\"still\\\\" + 1;', state), "           + 1;")
        self.assertFalse(state.in_string)

        seg_state = StripState()
        self.assertEqual(rust_lex.lex_segments('"abc\\\n', seg_state), [(rust_lex.LITERAL, '"abc\\\n')])
        self.assertTrue(seg_state.in_string)
        self.assertEqual(
            rust_lex.lex_segments('def"\n', seg_state),
            [(rust_lex.LITERAL, 'def"'), (rust_lex.SPACE, "\n")],
        )
        self.assertFalse(seg_state.in_string)

    def test_nested_block_comments_and_adjacent_delimiters(self):
        state = StripState()
        self.assertEqual(strip_line("let a = /* outer /*", state), "let a =            ")
        self.assertEqual(state.block_depth, 2)
        self.assertEqual(strip_line("/* deep */ still */ /*/ still", state), " " * 29)
        self.assertEqual(state.block_depth, 2)
        self.assertEqual(strip_line("done */ */ + 1;", state), "           + 1;")
        self.assertEqual(state.block_depth, 0)
        self.assertEqual(strip_line("/* a */x/* b */", state), "       x       ")
        self.assertEqual(
            rust_lex.lex_segments("/* /*/ */ */x", StripState()),
            [(rust_lex.COMMENT, "/* /*/ */ */"), (rust_lex.CODE, "x")],
        )

    def test_raw_string_closers_and_hash_counts(self):
        state = StripState()
        self.assertEqual(strip_line('let s = r##"line1', state), "let s =          ")
        self.assertEqual(state.raw_hashes, 2)
        self.assertEqual(strip_line('"# still raw', state), " " * 12)
        self.assertEqual(state.raw_hashes, 2)
        self.assertEqual(strip_line('end"## + 1;', state), "       + 1;")
        self.assertIsNone(state.raw_hashes)
        self.assertEqual(
            rust_lex.lex_segments('br##"a"#b"##;\n', StripState()),
            [(rust_lex.LITERAL, 'br##"a"#b"##'), (rust_lex.CODE, ";"), (rust_lex.SPACE, "\n")],
        )

    def test_byte_string_and_char_boundaries(self):
        for line, expected in (
            ('let x = rb"hi";', "let x = r     ;"),
            ('let x = ab"hi";', "let x = a     ;"),
            ('let x = bbr"hi";', "let x = b      ;"),
            ("let x = b'c';", "let x = b   ;"),
        ):
            with self.subTest(line=line):
                state = StripState()
                self.assertEqual(strip_line(line, state), expected)
                self.assertFalse(state.in_string)
                self.assertIsNone(state.raw_hashes)
        self.assertEqual(
            rust_lex.lex_segments("    let x = 1;\n", StripState()),
            [
                (rust_lex.SPACE, "    "),
                (rust_lex.CODE, "let"),
                (rust_lex.SPACE, " "),
                (rust_lex.CODE, "x"),
                (rust_lex.SPACE, " "),
                (rust_lex.CODE, "="),
                (rust_lex.SPACE, " "),
                (rust_lex.CODE, "1;"),
                (rust_lex.SPACE, "\n"),
            ],
        )
        self.assertEqual(
            rust_lex.lex_segments("b\"hi\" + b'c'", StripState()),
            [
                (rust_lex.LITERAL, 'b"hi"'),
                (rust_lex.SPACE, " "),
                (rust_lex.CODE, "+"),
                (rust_lex.SPACE, " "),
                (rust_lex.LITERAL, "b'c'"),
            ],
        )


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
