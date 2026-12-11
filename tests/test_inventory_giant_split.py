"""Unit tests for the #3036 production/test LoC split and giant-file registry.

Covers ``scripts/generate_inventory_docs.py``:
  * ``test_line_count`` only counts lines inside ``#[cfg(test)] mod`` blocks
    (inline ``#[cfg(test)]`` guards on production items stay production);
  * the giant-file flag keys off production LoC;
  * registry planning drift warns while malformed input remains fatal.
"""

from __future__ import annotations

import importlib.util
import io
import re
import subprocess
import sys
import textwrap
import unittest
from contextlib import contextmanager, redirect_stderr, redirect_stdout
from datetime import datetime, timedelta, timezone
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "scripts" / "generate_inventory_docs.py"

_SPEC = importlib.util.spec_from_file_location("generate_inventory_docs", SCRIPT_PATH)
GEN = importlib.util.module_from_spec(_SPEC)
assert _SPEC.loader is not None
sys.modules[_SPEC.name] = GEN
_SPEC.loader.exec_module(GEN)


def _src(body: str) -> str:
    return textwrap.dedent(body).lstrip("\n")


def _write(root: Path, rel: str, body: str) -> None:
    target = root / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(body, encoding="utf-8")


class RoutineStoreSplitTest(unittest.TestCase):
    def test_owned_session_recording_is_defined_once_in_agent_start(self) -> None:
        parent = REPO_ROOT / "src/services/routines/store.rs"
        children = parent.with_suffix("")
        definition = re.compile(r"\bfn\s+set_run_owned_tmux_session\s*\(")
        definitions = [
            path.relative_to(REPO_ROOT)
            for path in (parent, *sorted(children.rglob("*.rs")))
            for _ in definition.finditer(path.read_text(encoding="utf-8"))
        ]
        self.assertEqual(definitions, [Path("src/services/routines/store/agent_start.rs")])

    def test_run_discord_log_sql_lives_in_store_submodule(self) -> None:
        store = REPO_ROOT / "src/services/routines/store.rs"
        methods = {
            "record_discord_log_result",
            "get_run_discord_log_failure",
            "record_run_discord_log_section",
            "record_run_discord_message_id",
        }
        definitions = re.compile(r"\bfn\s+(\w+)\s*\(")
        parent_code, _ = GEN.RustSource.read(store).active_views
        remaining = methods.intersection(definitions.findall(parent_code))
        self.assertFalse(remaining, f"Discord log SQL still in store.rs: {sorted(remaining)}")
        self.assertEqual(len(re.findall(r"(?m)^mod\s+run_discord_log\s*;", parent_code)), 1)

        child = store.with_suffix("") / "run_discord_log.rs"
        child_code, _ = GEN.RustSource.read(child).active_views
        extracted = []
        for impl_block in re.finditer(r"\bimpl\s+RoutineStore\s*\{", child_code):
            body, _ = GEN.scan_balanced(child_code, impl_block.end() - 1, "{", "}")
            extracted.extend(name for name in definitions.findall(body) if name in methods)
        self.assertCountEqual(extracted, methods)


class InventoryTrackingContractTest(unittest.TestCase):
    SNAPSHOTS = (
        "docs/generated/module-inventory.md",
        "docs/generated/giant-file-registry.md",
    )

    def test_routine_definition_reads_live_in_child_module(self) -> None:
        routines = REPO_ROOT / "src/services/routines"
        definition_read = re.compile(r"\bfn\s+(list_routines|get_routine)\s*\(")

        store_code, _ = GEN.RustSource.read(routines / "store.rs").active_views
        self.assertEqual(definition_read.findall(store_code), [])

        child_code, _ = GEN.RustSource.read(routines / "store/definition_reads.rs").active_views
        self.assertCountEqual(definition_read.findall(child_code), ["list_routines", "get_routine"])

    @staticmethod
    def _git(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["git", *args],
            cwd=root,
            check=False,
            capture_output=True,
            text=True,
        )

    @classmethod
    def _git_ok(cls, root: Path, *args: str) -> subprocess.CompletedProcess[str]:
        result = cls._git(root, *args)
        if result.returncode != 0:
            raise AssertionError(
                f"git {' '.join(args)} failed ({result.returncode}): "
                f"{result.stderr or result.stdout}"
            )
        return result

    def test_line_count_snapshots_remain_untracked(self) -> None:
        for snapshot in self.SNAPSHOTS:
            tracked = self._git(REPO_ROOT, "ls-files", "--error-unmatch", snapshot)
            self.assertNotEqual(
                tracked.returncode,
                0,
                f"{snapshot} must stay de-committed to prevent O(N^2) PR conflicts",
            )
            ignored = self._git(REPO_ROOT, "check-ignore", "--quiet", snapshot)
            self.assertEqual(
                ignored.returncode,
                0,
                f"{snapshot} must remain ignored after de-commit",
            )

    def test_source_tree_cli_prints_current_files_without_writing_docs(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            architecture = root / "ARCHITECTURE.md"
            original = "# Architecture decisions\n"
            _write(root, "ARCHITECTURE.md", original)
            _write(root, "src/domain/value.rs", "pub struct Value;\n")
            output = io.StringIO()
            with (
                patch.multiple(GEN, REPO_ROOT=root, SRC_ROOT=root / "src",
                               ARCHITECTURE_DOC=architecture),
                patch.object(sys, "argv", [str(SCRIPT_PATH), "--src-tree"]),
                redirect_stdout(output),
            ):
                self.assertEqual(GEN.main(), 0)

            self.assertIn("value.rs", output.getvalue())
            self.assertEqual(architecture.read_text(encoding="utf-8"), original)
            self.assertFalse((root / "docs").exists())

    def test_top_level_inventory_refresh_keeps_architecture_stable(self) -> None:
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            architecture = root / "ARCHITECTURE.md"
            _write(root, "ARCHITECTURE.md", "# Architecture\n\n"
                   "<!-- BEGIN GENERATED: SRC TREE -->\n<!-- END GENERATED: SRC TREE -->\n"
                   "<!-- BEGIN GENERATED: TOP LEVEL MODULE MAP -->\n"
                   "<!-- END GENERATED: TOP LEVEL MODULE MAP -->\n")
            _write(root, "src/alpha.rs", "pub struct Alpha;\n")
            purposes = {"alpha.rs": "Owns Alpha."}
            stderr = io.StringIO()
            stdout = io.StringIO()
            with (
                patch.multiple(GEN, REPO_ROOT=root, SRC_ROOT=root / "src",
                               ARCHITECTURE_DOC=architecture, GENERATED_DOCS_DIR=root / "docs/generated",
                               GIANT_FILE_REGISTRY_DOC=root / "docs/generated/giants.md",
                               TOP_LEVEL_MODULE_PURPOSES=purposes),
                patch.object(GEN, "collect_modules", return_value=[]),
                patch.object(GEN, "build_giant_registrations", return_value=[]),
                patch.object(GEN, "generated_route_inventory", return_value="Routes\n"),
                patch.object(GEN, "collect_workers", return_value=[]),
                patch.object(sys, "argv", [str(SCRIPT_PATH), "--review-docs-only"]),
                redirect_stderr(stderr), redirect_stdout(stdout),
            ):
                self.assertEqual(GEN.main(), 0)
                original = architecture.read_bytes()
                _write(root, "src/beta.rs", "pub struct Beta;\n")
                self.assertEqual(GEN.main(), 2)
                self.assertIn("missing descriptions for beta.rs", stderr.getvalue())
                purposes["beta.rs"] = "Owns Beta."
                self.assertEqual(GEN.main(), 0)
                self.assertEqual(architecture.read_bytes(), original)
                with patch.object(sys, "argv", [str(SCRIPT_PATH), "--top-level-map"]):
                    self.assertEqual(GEN.main(), 0)

            self.assertIn("| `src/beta.rs` | Owns Beta. |", stdout.getvalue())

    def test_independent_module_branches_rebase_without_snapshot_conflict(self) -> None:
        """Exercise the #4724 failure mode with two real branches and a rebase.

        Both branches independently change production modules and regenerate their
        checkout-local line-count snapshots. Before the snapshots were de-committed,
        those generated edits collided during every rebase. Ignored outputs must not
        enter either commit, and rebasing the second branch onto the first must stay
        conflict-free while preserving both source changes.
        """

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._git_ok(root, "init", "--initial-branch=main")
            self._git_ok(root, "config", "user.name", "Inventory Test")
            self._git_ok(root, "config", "user.email", "inventory@example.invalid")
            _write(
                root,
                ".gitignore",
                "docs/generated/module-inventory.md\n"
                "docs/generated/giant-file-registry.md\n",
            )
            _write(root, "src/alpha.rs", "pub fn alpha() {}\n")
            _write(root, "src/beta.rs", "pub fn beta() {}\n")
            self._git_ok(root, "add", ".")
            self._git_ok(root, "commit", "-m", "baseline")

            self._git_ok(root, "switch", "-c", "alpha-change")
            _write(root, "src/alpha.rs", "pub fn alpha() { println!(\"a\"); }\n")
            for snapshot in self.SNAPSHOTS:
                _write(root, snapshot, "generated after alpha change\n")
            self._git_ok(root, "add", ".")
            self._git_ok(root, "commit", "-m", "change alpha")
            alpha_tip = self._git_ok(root, "rev-parse", "HEAD").stdout.strip()

            self._git_ok(root, "switch", "main")
            self._git_ok(root, "switch", "-c", "beta-change")
            _write(root, "src/beta.rs", "pub fn beta() { println!(\"b\"); }\n")
            for snapshot in self.SNAPSHOTS:
                _write(root, snapshot, "generated after beta change\n")
            self._git_ok(root, "add", ".")
            self._git_ok(root, "commit", "-m", "change beta")

            rebase = self._git(root, "rebase", alpha_tip)
            self.assertEqual(
                rebase.returncode,
                0,
                f"independent module changes must rebase without generated-doc "
                f"conflicts: {rebase.stderr or rebase.stdout}",
            )
            self.assertEqual(self._git_ok(root, "status", "--porcelain").stdout, "")
            tracked = set(self._git_ok(root, "ls-files").stdout.splitlines())
            self.assertTrue(set(self.SNAPSHOTS).isdisjoint(tracked))
            self.assertIn('println!("a")', (root / "src/alpha.rs").read_text())
            self.assertIn('println!("b")', (root / "src/beta.rs").read_text())


class RuntimeSettingsContractTest(unittest.TestCase):
    def test_runtime_modes_are_public_through_config(self) -> None:
        config, _ = GEN._active_views((REPO_ROOT / "src/config.rs").read_text(encoding="utf-8"))
        settings, _ = GEN._active_views(
            (REPO_ROOT / "src/config/runtime_settings.rs").read_text(encoding="utf-8")
        )
        exports = {
            name.strip()
            for use_tree in re.findall(
                r"(?m)^pub\s+use\s+(?:self\s*::\s*)?runtime_settings\s*::\s*([^;]+);", config
            )
            for name in use_tree.strip().removeprefix("{").removesuffix("}").split(",")
        }
        for mode in ("ExecutionIdentityMode", "PublicationPermitMode", "RelayVerdictSource"):
            with self.subTest(mode=mode):
                self.assertTrue(re.search(rf"(?m)^pub\s+enum\s+{mode}\b", settings), mode)
                self.assertIn(mode, exports)


class ProdTestSplitTest(unittest.TestCase):
    def test_routine_runtime_leader_calls_dedicated_module(self) -> None:
        server = REPO_ROOT / "src/server"
        runtime = server / "routine_runtime.rs"
        self.assertTrue(runtime.is_file(), "the routine loop needs a dedicated module")

        parent, _ = GEN._active_views((server / "mod.rs").read_text(encoding="utf-8"))
        self.assertRegex(parent, r"\bmod\s+routine_runtime\s*;")
        self.assertNotRegex(parent, r"\bfn\s+routine_runtime_loop\s*\(")
        child, _ = GEN._active_views(runtime.read_text(encoding="utf-8"))
        self.assertRegex(child, r"\basync\s+fn\s+routine_runtime_loop\s*\(")

        registry = server / "worker_registry/registry.rs"
        code, _ = GEN._active_views(registry.read_text(encoding="utf-8"))
        worker_arm = re.search(r"\bServerWorkerId\s*::\s*RoutineRuntime\s*=>\s*\{", code)
        self.assertIsNotNone(worker_arm, "the routine worker must stay registered")
        arm, _ = GEN.scan_balanced(code, worker_arm.end() - 1, "{", "}")
        leader = re.search(r"\bself\s*\.\s*register_leader_tokio\s*\(", arm)
        self.assertIsNotNone(leader, "the routine worker must still register as a leader")
        registration, _ = GEN.scan_balanced(arm, leader.end() - 1)
        self.assertRegex(registration, r"\broutine_runtime\s*::\s*routine_runtime_loop\s*\(")

    def test_cfg_test_mod_block_counts_as_test(self) -> None:
        text = _src(
            """
            pub fn a() {}
            pub fn b() {}

            #[cfg(test)]
            mod tests {
                #[test]
                fn t() {}
            }
            """
        )
        prod, test = GEN.split_prod_test_lines(text)
        self.assertEqual(test, 5)  # the #[cfg(test)] line through closing brace
        self.assertEqual(prod, GEN.line_count(text) - 5)

    def test_inline_cfg_test_guard_stays_production(self) -> None:
        # Inline #[cfg(test)] guards on struct fields / conditional logic shape
        # the production surface and must NOT be counted as test LoC.
        text = _src(
            """
            pub struct Runtime {
                #[cfg(test)]
                test_hook: bool,
                value: u32,
            }

            impl Runtime {
                pub fn run(&self) {
                    #[cfg(test)]
                    self.note();
                }
            }
            """
        )
        _prod, test = GEN.split_prod_test_lines(text)
        self.assertEqual(test, 0)

    def test_cfg_all_test_feature_module_counts_as_test(self) -> None:
        # Whole test modules gated by a compound cfg expression (common in this
        # tree, e.g. legacy-sqlite-tests) must also count as test LoC.
        text = _src(
            """
            pub fn a() {}

            #[cfg(all(test, feature = "legacy-sqlite-tests"))]
            mod tests {
                #[test]
                fn t() {}
            }
            """
        )
        _prod, test = GEN.split_prod_test_lines(text)
        self.assertEqual(test, 5)

    def test_nested_all_test_not_feature_counts_as_test(self) -> None:
        # Balanced-paren predicate as used in src/server/routes/escalation.rs.
        text = _src(
            """
            pub fn a() {}

            #[cfg(all(test, not(feature = "legacy-sqlite-tests")))]
            mod tests {
                #[test]
                fn t() {}
            }
            """
        )
        _prod, test = GEN.split_prod_test_lines(text)
        self.assertEqual(test, 5)

    def test_quoted_test_feature_is_not_treated_as_test_cfg(self) -> None:
        # A feature literally containing "test" must NOT be mistaken for the
        # `test` cfg flag, and predicates that do not gate the module out of
        # production builds must not count as test.
        for predicate in (
            '#[cfg(feature = "legacy-sqlite-tests")]',
            '#[cfg(feature = "test")]',
            '#[cfg(all(unix, feature = "legacy-sqlite-tests"))]',
            '#[cfg(not(test))]',
            '#[cfg(any(test, feature = "x"))]',
        ):
            text = predicate + "\nmod m {\n    fn f() {}\n}\n"
            _prod, test = GEN.split_prod_test_lines(text)
            self.assertEqual(test, 0, predicate)

    def test_cfg_requires_test_predicate_logic(self) -> None:
        self.assertTrue(GEN.cfg_requires_test("test"))
        self.assertTrue(
            GEN.cfg_requires_test('all(test, feature = "legacy-sqlite-tests")')
        )
        self.assertTrue(
            GEN.cfg_requires_test('all(test, not(feature = "legacy-sqlite-tests"))')
        )
        self.assertTrue(GEN.cfg_requires_test("any(test, all(test, unix))"))
        self.assertFalse(GEN.cfg_requires_test("not(test)"))
        self.assertFalse(GEN.cfg_requires_test('any(test, feature = "x")'))
        self.assertFalse(GEN.cfg_requires_test('feature = "test"'))

    def test_test_support_feature_alias_is_test_only_on_raw_and_blanked_paths(self) -> None:
        from scripts.rust_cfg import find_test_only_cfg_attributes
        from scripts.rust_lex import StripState, strip_line

        table = {
            'any(test, feature = "test-support")': True,
            'all(any(test, feature = "test-support"), unix)': True,
            "all(test, unix)": True,
            'feature = "test-support"': False,
            "not(test)": False,
            'not(any(test, feature = "test-support"))': False,
            "any(test, unix)": False,
            'any(test, feature = "test-support", unix)': False,
            'all(not(test), any(test, feature = "test-support"))': False,
            "/* test-support helpers */ unix": False,
            'any(test, feature = "production" /* "test-support" */)': False,
        }
        for predicate, expected in table.items():
            raw = f"#[cfg({predicate})]\nmod m {{}}\n"
            state = StripState()
            blanked = "\n".join(strip_line(line, state).ljust(len(line)) for line in raw.split("\n"))
            with self.subTest(predicate):
                self.assertEqual(GEN.cfg_requires_test(predicate), expected)
                self.assertEqual(bool(list(find_test_only_cfg_attributes(blanked, raw))), expected)

    def test_giant_flag_uses_production_lines(self) -> None:
        # 1200 raw lines, but 400 of them are inside a #[cfg(test)] mod block,
        # leaving 800 production lines -> below the 1000 threshold -> not giant.
        prod_body = "\n".join(f"fn f{i}() {{}}" for i in range(800))
        test_lines = "\n".join("    // t" for _ in range(398))
        text = prod_body + "\n#[cfg(test)]\nmod tests {\n" + test_lines + "\n}\n"
        prod, test = GEN.split_prod_test_lines(text)
        self.assertLess(prod, GEN.GIANT_FILE_THRESHOLD)
        self.assertGreaterEqual(test, 1)

    def test_openai_and_anthropic_share_rate_limit_header_parsers(self) -> None:
        server = REPO_ROOT / "src" / "server"
        parent = server / "mod.rs"
        sync = server / "rate_limit_sync.rs"
        openai_usage = sync.with_suffix("") / "openai_usage.rs"
        shared = server / "rate_limit_headers.rs"
        _, definitions = GEN.build_function_index([parent, sync, openai_usage, shared])
        header_readers = ("parse_header_i64", "parse_header_reset")
        for parser in (
            *header_readers, "parse_rate_limit_reset_value", "parse_rate_limit_duration_seconds"
        ):
            self.assertEqual([path for path, _ in definitions.get(parser, [])], [shared], parser)

        self.assertRegex(GEN.read_text(parent), r"(?m)^mod\s+rate_limit_headers\s*;")
        openai_source = GEN.read_text(openai_usage)
        openai, _ = GEN.find_function_body(openai_source, "fetch_openai_rate_limits_from")
        anthropic_source = GEN.read_text(sync)
        anthropic, _ = GEN.find_function_body(anthropic_source, "anthropic_rate_limit_response")
        for scope, qualifier, body in (
            (openai_source, r"crate\s*::\s*server", openai),
            (anthropic_source, "super", anthropic),
        ):
            self.assertRegex(
                scope,
                rf"\buse\s+{qualifier}\s*::\s*rate_limit_headers\s*::\s*\{{\s*"
                r"parse_header_i64\s*,\s*parse_header_reset\s*,?\s*\}\s*;",
            )
            for reader in header_readers:
                self.assertRegex(body, rf"\b{reader}\s*\(")


class CharLiteralLengthTest(unittest.TestCase):
    """Regression coverage for #3028 escape handling (PR #3234 review).

    ``char_literal_length`` must recognise *every* Rust char-literal escape
    form and return the full literal length, while still returning ``None``
    for lifetimes. The earlier implementation failed two escapes:
      * ``'\\''`` (escaped single quote) was reported as length 3, because the
        first char after ``\\`` was mistaken for the closing quote;
      * ``'\\\\'`` (escaped backslash) returned ``None``, because the escape
        consumed two chars and overran the closing quote.
    Both must now parse as length 4.
    """

    def test_simple_escapes(self) -> None:
        for literal in ("'\\n'", "'\\t'", "'\\r'", "'\\0'", "'\\\"'"):
            self.assertEqual(
                GEN.char_literal_length(literal, 0), 4, repr(literal)
            )

    def test_escaped_single_quote(self) -> None:
        # '\'' -- the bug: previously returned 3.
        self.assertEqual(GEN.char_literal_length("'\\''", 0), 4)

    def test_escaped_backslash(self) -> None:
        # '\\' -- the bug: previously returned None.
        self.assertEqual(GEN.char_literal_length("'\\\\'", 0), 4)

    def test_hex_escape(self) -> None:
        # '\x41' -> 6 chars.
        self.assertEqual(GEN.char_literal_length("'\\x41'", 0), 6)

    def test_unicode_escape(self) -> None:
        # '\u{1F600}' -> 11 chars.
        self.assertEqual(GEN.char_literal_length("'\\u{1F600}'", 0), 11)

    def test_plain_char(self) -> None:
        self.assertEqual(GEN.char_literal_length("'a'", 0), 3)

    def test_lifetimes_are_not_chars(self) -> None:
        # The original #3234 fix: lifetimes must not be parsed as char literals.
        for lifetime in ("'a", "'static", "'_", "'a,", "'a>"):
            self.assertIsNone(
                GEN.char_literal_length(lifetime, 0), repr(lifetime)
            )

    def test_escape_fix_does_not_break_lifetime_detection(self) -> None:
        # Escapes and lifetimes interleaved in one snippet: the char literals
        # must measure correctly and the lifetimes must still read as None.
        text = "let q = '\\''; fn f<'a>(x: &'a u8) { let b = '\\\\'; }"
        # Locate each interesting quote and assert the classification.
        q1 = text.index("'\\''")
        self.assertEqual(GEN.char_literal_length(text, q1), 4)  # '\''
        b1 = text.index("'\\\\'")
        self.assertEqual(GEN.char_literal_length(text, b1), 4)  # '\\'
        # The lifetimes <'a> and &'a must read as None.
        lt1 = text.index("<'a>") + 1
        self.assertIsNone(GEN.char_literal_length(text, lt1))
        lt2 = text.index("&'a") + 1
        self.assertIsNone(GEN.char_literal_length(text, lt2))


class BraceScannerTokenTest(unittest.TestCase):
    """Regression coverage for #3028.

    The brace scanner that bounds each ``#[cfg(test)] mod`` block must skip
    Rust tokens that contain stray ``{``/``}`` or quotes so the test block does
    not over-extend into the production code that follows it. Each case puts the
    problematic token *inside* an early test mod and then asserts production
    code after the block is still counted as production (i.e. the test block
    closed at its real brace).
    """

    def _split(self, body: str) -> tuple[int, int]:
        return GEN.split_prod_test_lines(_src(body))

    def test_lifetime_not_treated_as_char_literal(self) -> None:
        # `&'a self` and `impl<'a>` must not open a char literal that swallows
        # the closing brace (the original #3028 break inside turn_bridge/mod.rs).
        body = """
        #[cfg(test)]
        mod tests {
            struct W;
            impl<'a> Trait<'a> for W {
                fn make(&'a self) -> u32 {
                    0
                }
            }
        }

        pub fn production_after() -> u32 {
            1
        }
        """
        prod, test = self._split(body)
        self.assertEqual(test, 9)  # cfg(test) line through the mod's closing }
        self.assertEqual(prod, GEN.line_count(_src(body)) - 9)

    def _assert_block_does_not_overrun(self, body: str, block_lines: int) -> None:
        # The cfg(test) mod occupies exactly ``block_lines`` lines; the blank
        # line and ``production_after`` below it must stay production. If the
        # brace scanner over-ran, ``test`` would exceed ``block_lines``.
        text = _src(body)
        prod, test = self._split(body)
        self.assertEqual(test, block_lines)
        self.assertEqual(prod, GEN.line_count(text) - block_lines)

    def test_static_lifetime_not_treated_as_char(self) -> None:
        body = """
        #[cfg(test)]
        mod tests {
            const S: &'static str = "x";
            fn t() {}
        }

        pub fn production_after() {}
        """
        self._assert_block_does_not_overrun(body, 5)

    def test_char_literal_brace_ignored(self) -> None:
        # `'{'` / `'}'` char literals must not change brace depth.
        body = """
        #[cfg(test)]
        mod tests {
            fn t() {
                let open = '{';
                let close = '}';
                assert_ne!(open, close);
            }
        }

        pub fn production_after() {}
        """
        self._assert_block_does_not_overrun(body, 8)

    def test_escaped_char_literal_quote_ignored(self) -> None:
        # `'\''` (escaped single quote) must close correctly.
        body = """
        #[cfg(test)]
        mod tests {
            fn t() {
                let q = '\\'';
                let nl = '\\n';
                let _ = (q, nl);
            }
        }

        pub fn production_after() {}
        """
        self._assert_block_does_not_overrun(body, 8)

    def test_all_escape_forms_and_lifetimes_mixed(self) -> None:
        # Every escape form (escaped quote, escaped backslash, hex, unicode,
        # newline) interleaved with lifetimes inside one test mod. If any
        # escape were mis-measured the brace scanner would over-run into
        # ``production_after`` and ``test`` would exceed the block length.
        body = """
        #[cfg(test)]
        mod tests {
            fn t<'a>(x: &'a str) -> &'a str {
                let q = '\\'';
                let bs = '\\\\';
                let hx = '\\x41';
                let em = '\\u{1F600}';
                let nl = '\\n';
                let _ = (q, bs, hx, em, nl, x);
                x
            }
        }

        pub fn production_after() {}
        """
        self._assert_block_does_not_overrun(body, 12)

    def test_line_comment_brace_ignored(self) -> None:
        body = """
        #[cfg(test)]
        mod tests {
            fn t() {
                // a stray } in a comment must not close the block {
            }
        }

        pub fn production_after() {}
        """
        self._assert_block_does_not_overrun(body, 6)

    def test_raw_string_brace_ignored(self) -> None:
        body = """
        #[cfg(test)]
        mod tests {
            fn t() {
                let sql = r#"SELECT json_object('k', '}}}') WHERE x = '{'"#;
                let _ = sql;
            }
        }

        pub fn production_after() {}
        """
        self._assert_block_does_not_overrun(body, 7)

    def test_byte_literals_ignored(self) -> None:
        body = """
        #[cfg(test)]
        mod tests {
            fn t() {
                let b = b'}';
                let s = b"unbalanced { brace";
                let _ = (b, s);
            }
        }

        pub fn production_after() {}
        """
        self._assert_block_does_not_overrun(body, 8)

    def test_interleaved_test_and_production_blocks(self) -> None:
        # A test mod with a lifetime, followed by production, followed by a
        # second test mod: the first block must not absorb the production code
        # nor the second test block.
        body = """
        #[cfg(test)]
        mod first {
            fn helper<'a>(x: &'a str) -> &'a str { x }
        }

        pub fn middle_production() -> u32 { 42 }

        #[cfg(test)]
        mod second {
            #[test]
            fn t() { assert_eq!(super::middle_production(), 42); }
        }
        """
        text = _src(body)
        prod, test = self._split(body)
        # First block = 4 lines (cfg..closing }), second block = 5 lines: 9
        # test lines total. middle_production and the surrounding blanks stay
        # production (the first block must close at its real brace).
        self.assertEqual(test, 9)
        self.assertEqual(prod, GEN.line_count(text) - 9)
        self.assertGreaterEqual(prod, 1)


class TestOnlySubtreeTest(unittest.TestCase):
    def _with_src(self, files: dict[str, str]):
        from contextlib import contextmanager
        from tempfile import TemporaryDirectory
        from unittest import mock

        @contextmanager
        def ctx():
            with TemporaryDirectory() as tmp:
                root = Path(tmp)
                for rel, body in files.items():
                    target = root / rel
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_text(_src(body), encoding="utf-8")
                src_root = root / "src"
                with mock.patch.object(GEN, "REPO_ROOT", root), mock.patch.object(
                    GEN, "SRC_ROOT", src_root
                ):
                    yield root

        return ctx()

    def test_child_of_cfg_test_parent_mod_is_test_only(self) -> None:
        files = {
            "src/server/routes/mod.rs": (
                """
                pub mod kanban;
                #[cfg(all(test, feature = "legacy-sqlite-tests"))]
                mod routes_tests;
                """
            ),
            "src/server/routes/kanban.rs": "pub fn k() {}\n",
            "src/server/routes/routes_tests/common.rs": "pub fn helper() {}\n",
        }
        with self._with_src(files):
            test_only = {GEN.rel_posix(p) for p in GEN.test_only_module_files()}
        self.assertIn("src/server/routes/routes_tests/common.rs", test_only)
        self.assertNotIn("src/server/routes/kanban.rs", test_only)

    def test_module_declared_in_both_contexts_stays_production(self) -> None:
        # `schema` is declared once unconditionally and once under test; it must
        # remain production (declared in a non-test context wins).
        files = {
            "src/db/mod.rs": (
                """
                pub mod schema;
                #[cfg(all(test, feature = "legacy-sqlite-tests"))]
                mod schema_extra;
                """
            ),
            "src/db/schema.rs": "pub fn s() {}\n",
            "src/db/schema_extra.rs": "pub fn e() {}\n",
        }
        with self._with_src(files):
            test_only = {GEN.rel_posix(p) for p in GEN.test_only_module_files()}
        self.assertNotIn("src/db/schema.rs", test_only)
        self.assertIn("src/db/schema_extra.rs", test_only)

    def test_inline_cfg_test_mod_file_child_uses_inline_module_base(self) -> None:
        # Gap A / #4394: a file module declared inside an inline cfg(test) mod is
        # test-only, and Rust resolves it under <parent-stem>/<inline-mod>/.
        files = {
            "src/services/discord/inflight.rs": (
                """
                pub fn production_surface() {}

                #[cfg(test)]
                mod stall_recovery_tests {
                    mod flake_isolation_4361;
                }
                """
            ),
            "src/services/discord/inflight/stall_recovery_tests/flake_isolation_4361.rs": (
                "pub fn helper() {}\n"
            ),
            "src/services/discord/flake_isolation_4361.rs": (
                "pub fn wrong_old_base_must_stay_prod() {}\n"
            ),
        }
        with self._with_src(files):
            test_only = {GEN.rel_posix(p) for p in GEN.test_only_module_files()}
            modules = {entry.file_path: entry for entry in GEN.collect_modules()}
        self.assertIn(
            "src/services/discord/inflight/stall_recovery_tests/flake_isolation_4361.rs",
            test_only,
        )
        self.assertNotIn("src/services/discord/flake_isolation_4361.rs", test_only)
        child = modules[
            "src/services/discord/inflight/stall_recovery_tests/flake_isolation_4361.rs"
        ]
        self.assertEqual((child.prod_line_count, child.test_line_count), (0, 1))
        self.assertEqual(child.prod_line_count + child.test_line_count, child.line_count)

    def test_test_named_parent_file_declarations_seed_test_only_children(self) -> None:
        # Gap B / #4394: *_tests.rs files are excluded from inventory rows, but
        # their child file modules must still seed the test-only graph.
        files = {
            "src/server/routes/tests/auto_queue_preflight_harness_tests.rs": (
                """
                #[path = "preflight_harness/types.rs"]
                mod types;
                #[path = "preflight_harness/validation.rs"]
                mod validation;
                """
            ),
            "src/server/routes/tests/preflight_harness/types.rs": "pub fn ty() {}\n",
            "src/server/routes/tests/preflight_harness/validation.rs": (
                "pub fn validate() {}\n"
            ),
        }
        with self._with_src(files):
            test_only = {GEN.rel_posix(p) for p in GEN.test_only_module_files()}
            modules = {entry.file_path: entry for entry in GEN.collect_modules()}
        self.assertIn("src/server/routes/tests/preflight_harness/types.rs", test_only)
        self.assertIn("src/server/routes/tests/preflight_harness/validation.rs", test_only)
        self.assertNotIn("src/server/routes/tests/auto_queue_preflight_harness_tests.rs", modules)
        for rel in (
            "src/server/routes/tests/preflight_harness/types.rs",
            "src/server/routes/tests/preflight_harness/validation.rs",
        ):
            row = modules[rel]
            self.assertEqual(row.prod_line_count, 0)
            self.assertEqual(row.test_line_count, row.line_count)

    def test_path_attribute_order_resolves_test_only_targets(self) -> None:
        # Gap C / #4394: #[path] can appear before or after #[cfg(test)].
        # Without parsing the attr blob, these support files fall back to the
        # wrong default module path and remain production.
        files = {
            "src/lib.rs": (
                """
                #[cfg(test)]
                #[path = "support/cfg_then_path.rs"]
                mod cfg_then_path;

                #[path = "support/path_then_cfg.rs"]
                #[cfg(all(test, feature = "fixture"))]
                mod path_then_cfg;
                """
            ),
            "src/support/cfg_then_path.rs": "pub fn a() {}\n",
            "src/support/path_then_cfg.rs": "pub fn b() {}\n",
        }
        with self._with_src(files):
            test_only = {GEN.rel_posix(p) for p in GEN.test_only_module_files()}
        self.assertIn("src/support/cfg_then_path.rs", test_only)
        self.assertIn("src/support/path_then_cfg.rs", test_only)

    def test_inline_cfg_test_path_attr_uses_inline_module_base(self) -> None:
        # Gap A x C / #4394: inside an inline mod, #[path] is relative to the
        # inline module base, not to the parent file directory.
        files = {
            "src/widget.rs": (
                """
                pub fn production_surface() {}

                #[cfg(test)]
                mod tests {
                    #[path = "harness_support.rs"]
                    mod harness_support;
                }
                """
            ),
            "src/widget/tests/harness_support.rs": "pub fn helper() {}\n",
        }
        with self._with_src(files):
            test_only = {GEN.rel_posix(p) for p in GEN.test_only_module_files()}
            modules = {entry.file_path: entry for entry in GEN.collect_modules()}
        self.assertIn("src/widget/tests/harness_support.rs", test_only)
        row = modules["src/widget/tests/harness_support.rs"]
        self.assertEqual((row.prod_line_count, row.test_line_count), (0, 1))

    def test_non_test_path_declaration_keeps_child_production(self) -> None:
        files = {
            "src/lib.rs": (
                """
                #[cfg(test)]
                #[path = "shared.rs"]
                mod shared_for_tests;

                #[path = "shared.rs"]
                mod shared_for_prod;
                """
            ),
            "src/shared.rs": "pub fn shared() {}\n",
        }
        with self._with_src(files):
            test_only = {GEN.rel_posix(p) for p in GEN.test_only_module_files()}
            modules = {entry.file_path: entry for entry in GEN.collect_modules()}
        self.assertNotIn("src/shared.rs", test_only)
        self.assertEqual(modules["src/shared.rs"].prod_line_count, 1)
        self.assertEqual(modules["src/shared.rs"].test_line_count, 0)


class RegistryParseTest(unittest.TestCase):
    def test_strip_comment_keeps_hash_inside_string(self) -> None:
        self.assertEqual(
            GEN._strip_toml_comment('decompose_issue = "#3036"  # note'),
            'decompose_issue = "#3036"',
        )


class GiantFileIssueMetadataTest(unittest.TestCase):
    @staticmethod
    def _snapshot(
        issues: list[dict[str, object]], refreshed_at: str
    ) -> dict[str, object]:
        return {
            "schema_version": 2,
            "refreshed_at": refreshed_at,
            "ratchets": {
                "closed_deadline_entries": 0,
                "transition_list_entries": 0,
            },
            "issues": issues,
        }

    def _load(self, payload: object, *, now: datetime) -> dict[int, dict[str, object]]:
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "issues.json"
            path.write_text(__import__("json").dumps(payload), encoding="utf-8")
            original_path = GEN.GIANT_FILE_ISSUE_METADATA
            original_now = GEN.now_utc
            GEN.GIANT_FILE_ISSUE_METADATA = path
            GEN.now_utc = lambda: now
            try:
                return GEN.load_giant_file_issue_metadata()
            finally:
                GEN.GIANT_FILE_ISSUE_METADATA = original_path
                GEN.now_utc = original_now

    def _run_generator(self, payload: object, *, now: datetime) -> tuple[int, str]:
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "issues.json"
            path.write_text(__import__("json").dumps(payload), encoding="utf-8")
            original_path = GEN.GIANT_FILE_ISSUE_METADATA
            original_now = GEN.now_utc
            original_generated_documents = GEN.generated_documents
            original_argv = sys.argv

            def generated_documents() -> dict[Path, str]:
                GEN.load_giant_file_issue_metadata()
                return {}

            GEN.GIANT_FILE_ISSUE_METADATA = path
            GEN.now_utc = lambda: now
            GEN.generated_documents = generated_documents
            sys.argv = [str(SCRIPT_PATH)]
            stderr = io.StringIO()
            try:
                with redirect_stderr(stderr):
                    rc = GEN.main()
            finally:
                GEN.GIANT_FILE_ISSUE_METADATA = original_path
                GEN.now_utc = original_now
                GEN.generated_documents = original_generated_documents
                sys.argv = original_argv
            return rc, stderr.getvalue()

    @staticmethod
    def _record(number: int, state: str = "open") -> dict[str, object]:
        return {
            "number": number,
            "state": state,
            "title": f"tracker {number}",
            "owners": ["team"],
            "files": [f"src/{number}.rs"],
        }

    def test_fresh_snapshot_accepts_open_and_closed_states(self) -> None:
        now = datetime(2026, 8, 12, 12, tzinfo=timezone.utc)
        issues = self._load(
            self._snapshot(
                [self._record(1), self._record(2, "closed")],
                "2026-08-12T11:00:00Z",
            ),
            now=now,
        )
        self.assertEqual(issues[1]["state"], "open")
        self.assertEqual(issues[2]["state"], "closed")

    def test_invalid_state_still_fails(self) -> None:
        now = datetime(2026, 8, 12, 12, tzinfo=timezone.utc)
        for state in ("merged", ["closed"]):
            with self.subTest(state=state), self.assertRaises(GEN.ParseError):
                self._load(
                    self._snapshot(
                        [{**self._record(1), "state": state}],
                        "2026-08-12T11:00:00Z",
                    ),
                    now=now,
                )

    def test_number_title_and_duplicate_validation_remains_fatal(self) -> None:
        now = datetime(2026, 8, 12, 12, tzinfo=timezone.utc)
        invalid_sets = [
            [{**self._record(1), "number": True}],
            [{**self._record(1), "title": 7}],
            [self._record(1), self._record(1, "closed")],
        ]
        for records in invalid_sets:
            with self.subTest(records=records), self.assertRaises(GEN.ParseError):
                self._load(
                    self._snapshot(records, "2026-08-12T11:00:00Z"),
                    now=now,
                )

    def test_snapshot_at_seven_day_boundary_is_fresh(self) -> None:
        refreshed = datetime(2026, 8, 5, 12, tzinfo=timezone.utc)
        issues = self._load(
            self._snapshot(
                [self._record(1)], refreshed.strftime("%Y-%m-%dT%H:%M:%SZ")
            ),
            now=refreshed + timedelta(days=7),
        )
        self.assertIn(1, issues)

    def test_stale_snapshot_warns_generator(self) -> None:
        """Staleness warns without requiring bookkeeping to generate docs."""
        refreshed = datetime(2026, 7, 13, 12, tzinfo=timezone.utc)
        rc, stderr = self._run_generator(
            self._snapshot(
                [self._record(1)], refreshed.strftime("%Y-%m-%dT%H:%M:%SZ")
            ),
            now=refreshed + timedelta(days=30, seconds=1),
        )
        self.assertEqual(rc, 0)
        self.assertIn("WARNING", stderr)
        self.assertIn("older than 30 days", stderr)
        self.assertIn("2026-08-12T12:00:00Z", stderr)
        self.assertIn("refresh_giant_file_issue_metadata.py", stderr)

    def test_fresh_snapshot_never_warns(self) -> None:
        refreshed = datetime(2026, 8, 5, 12, tzinfo=timezone.utc)
        rc, stderr = self._run_generator(
            self._snapshot(
                [self._record(1)], refreshed.strftime("%Y-%m-%dT%H:%M:%SZ")
            ),
            now=refreshed + timedelta(days=7),
        )
        self.assertEqual(rc, 0)
        self.assertEqual(stderr, "")

    def test_malformed_snapshot_generator_still_fails_closed(self) -> None:
        rc, stderr = self._run_generator([], now=datetime(2026, 8, 12, tzinfo=timezone.utc))
        self.assertEqual(rc, 2)
        self.assertIn("must be a JSON object", stderr)
        self.assertNotIn("WARNING", stderr)

    def test_measurement_exception_is_never_converted_to_warning(self) -> None:
        with patch.object(GEN, "generated_documents", side_effect=RuntimeError("measurement crashed")), \
             patch.object(sys, "argv", [str(SCRIPT_PATH)]), self.assertRaisesRegex(RuntimeError, "measurement crashed"):
            GEN.main()


class MetadataWarningAssertions:
    @contextmanager
    def assertWarning(self):
        stderr = io.StringIO()
        result = SimpleNamespace(exception="")
        with redirect_stderr(stderr):
            yield result
        result.exception = stderr.getvalue()
        self.assertIn("WARNING", result.exception)


class RegistryValidationTest(MetadataWarningAssertions, unittest.TestCase):
    def setUp(self) -> None:
        self._valid_shrink_deadline = (GEN.today_utc() + timedelta(days=1)).isoformat()
        self._original_issue_metadata = GEN.load_giant_file_issue_metadata
        self._original_issue_ratchets = GEN.load_giant_file_issue_ratchets
        self._original_transition_list = GEN.load_giant_file_closed_issue_transition_list
        GEN.load_giant_file_issue_metadata = lambda: {
            number: {
                "number": number,
                "state": "open",
                "title": f"test tracker {number}",
                "owners": ["team"],
                "files": ["src/a.rs", "src/first.rs", "src/tracked.rs"],
            }
            for number in (1, 3036)
        }
        # Default planning counts keep warnings focused on each fixture; drift warns.
        GEN.load_giant_file_closed_issue_transition_list = lambda: set()
        GEN.load_giant_file_issue_ratchets = lambda: {
            "closed_deadline_entries": 0,
            "transition_list_entries": 0,
        }

    def tearDown(self) -> None:
        GEN.load_giant_file_issue_metadata = self._original_issue_metadata
        GEN.load_giant_file_issue_ratchets = self._original_issue_ratchets
        GEN.load_giant_file_closed_issue_transition_list = self._original_transition_list

    def _module(self, path: str, prod: int, *, giant: bool) -> "GEN.ModuleEntry":
        flags = ("giant-file",) if giant else ()
        return GEN.ModuleEntry(
            module_path=path.replace("/", "::"),
            file_path=path,
            line_count=prod,
            prod_line_count=prod,
            test_line_count=0,
            flags=flags,
        )

    def _patch_registry(self, grandfathered, entries, baseline_paths=None):
        if baseline_paths is None:
            baseline_paths = list(grandfathered)
        return (
            lambda: (
                list(grandfathered),
                [dict(e) for e in entries],
                list(baseline_paths) if baseline_paths is not None else None,
            )
        )

    def test_unregistered_giant_warns(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("unregistered giant", str(ctx.exception))

    def test_ghost_registration_warns(self) -> None:
        modules = [self._module("src/a.rs", 200, giant=False)]
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry(["src/a.rs"], [])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("ghost registration", str(ctx.exception))

    def test_entry_missing_deadline_warns(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {"file": "src/a.rs", "owner": "team", "decompose_issue": "#1"}
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("deadline", str(ctx.exception))

    def test_grandfather_swap_in_outside_baseline_warns(self) -> None:
        # Planning and newly measured giant files both warn.
        modules = [
            self._module("src/b.rs", 1500, giant=True),
        ]
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry(
            ["src/b.rs"], [], baseline_paths=["src/a.rs"]
        )
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("frozen", str(ctx.exception))
        self.assertIn("src/b.rs", str(ctx.exception))

    def test_grandfather_shrink_within_baseline_still_requires_backfill(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry(
            ["src/a.rs"], [], baseline_paths=["src/a.rs", "src/retired.rs"]
        )
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("metadata backfill is closed", str(ctx.exception))

    def test_missing_baseline_paths_warns(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = lambda: (["src/a.rs"], [], None)
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("grandfathered_baseline_paths", str(ctx.exception))

    def test_awaiting_backfill_records_are_warned_after_4519(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry(["src/a.rs"], [])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("metadata backfill is closed", str(ctx.exception))

    def test_legacy_decision_omission_normalizes_to_shrink(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "owner": "team",
            "deadline": self._valid_shrink_deadline,
            "decompose_issue": "#1",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            regs = GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertEqual(regs[0].decision, "shrink")

    def test_explicit_valid_shrink_builds_row(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "shrink",
            "owner": "team",
            "deadline": self._valid_shrink_deadline,
            "decompose_issue": "#1",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            regs = GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertEqual(regs[0].decision, "shrink")

    def test_explicit_valid_keep_builds_row(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "keep",
            "owner": "team",
            "keep_reason": "protocol | schema authority",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            regs = GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertEqual(regs[0].keep_reason, "protocol | schema authority")

    def test_shrink_missing_owner_warns(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "shrink",
            "deadline": "2026-08-31",
            "decompose_issue": "#1",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("real owner", str(ctx.exception))

    def test_keep_missing_owner_warns(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "keep",
            "keep_reason": "protocol authority",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("real owner", str(ctx.exception))

    def test_shrink_forbids_keep_reason(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "shrink",
            "owner": "team",
            "deadline": "2026-08-31",
            "decompose_issue": "#1",
            "keep_reason": "not applicable",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("forbids keep_reason", str(ctx.exception))

    def test_markdown_renderer_escapes_metadata_cells(self) -> None:
        rendered = GEN.render_giant_file_registry(
            [
                GEN.GiantFileRegistration(
                    file_path="src/a.rs",
                    decision="keep",
                    owner="team\\ops|primary\r\nline",
                    deadline="",
                    decompose_issue="",
                    keep_reason="protocol | schema authority",
                    prod_line_count=1500,
                )
            ]
        )
        self.assertIn("team\\\\ops\\|primary line", rendered)
        self.assertIn("protocol \\| schema authority", rendered)

    def test_keep_requires_reason_and_forbids_shrink_metadata(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "keep",
            "owner": "team",
            "keep_reason": "TBD",
            "deadline": "2026-08-31",
            "decompose_issue": "#1",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        error = str(ctx.exception)
        self.assertIn("keep_reason", error)
        self.assertIn("forbids deadline", error)
        self.assertIn("forbids decompose_issue", error)

    def test_shrink_warns_for_malformed_calendar_deadline(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "shrink",
            "owner": "team",
            "deadline": "2026-02-30",
            "decompose_issue": "#1",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("calendar-valid", str(ctx.exception))

    def test_shrink_deadline_is_overdue_only_before_fixed_today(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        orig_registry = GEN.load_giant_file_registry
        orig_today = GEN.today_utc
        GEN.today_utc = lambda: __import__("datetime").date(2026, 8, 31)
        try:
            same_day = {
                "file": "src/a.rs",
                "decision": "shrink",
                "owner": "team",
                "deadline": "2026-08-31",
                "decompose_issue": "#1",
            }
            GEN.load_giant_file_registry = self._patch_registry([], [same_day])
            self.assertEqual(len(GEN.build_giant_registrations(modules)), 1)
            overdue = dict(same_day, deadline="2026-08-30")
            GEN.load_giant_file_registry = self._patch_registry([], [overdue])
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig_registry
            GEN.today_utc = orig_today
        self.assertIn("overdue", str(ctx.exception))

    def test_shrink_warns_for_fake_or_self_referential_issues(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        orig = GEN.load_giant_file_registry
        try:
            for issue in ("TBD", "unknown", "none", "umbrella", "4519", "#4519"):
                entry = {
                    "file": "src/a.rs",
                    "decision": "shrink",
                    "owner": "team",
                    "deadline": "2026-08-31",
                    "decompose_issue": issue,
                }
                GEN.load_giant_file_registry = self._patch_registry([], [entry])
                with self.assertWarning() as ctx:
                    GEN.build_giant_registrations(modules)
                self.assertIn("decompose_issue", str(ctx.exception), issue)
        finally:
            GEN.load_giant_file_registry = orig

    def test_shrink_warns_for_issue_absent_from_checked_in_metadata(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "shrink",
            "owner": "team",
            "deadline": "2026-08-31",
            "decompose_issue": "#999",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("absent from checked-in issue metadata", str(ctx.exception))

    def test_shrink_warns_for_issue_outside_owner_scope(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "decision": "shrink",
            "owner": "voice-runtime",
            "deadline": "2026-08-31",
            "decompose_issue": "#1",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("outside decompose_issue #1 owner scope", str(ctx.exception))

    def test_shrink_warns_for_file_absent_from_issue_candidate_scope(self) -> None:
        modules = [self._module("src/not-listed.rs", 1500, giant=True)]
        entry = {
            "file": "src/not-listed.rs",
            "decision": "shrink",
            "owner": "team",
            "deadline": "2026-08-31",
            "decompose_issue": "#1",
        }
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        self.assertIn("not an explicit candidate", str(ctx.exception))

    def test_closed_issue_in_transition_list_warns_and_succeeds(self) -> None:
        """Entries in the transition list are warned but allowed (#5234)."""
        modules = [
            self._module("src/a.rs", 1500, giant=True),
            self._module("src/first.rs", 1500, giant=True),
        ]
        entries = [
            {
                "file": path,
                "owner": "team",
                "deadline": self._valid_shrink_deadline,
                "decompose_issue": "#1",
            }
            for path in ("src/a.rs", "src/first.rs")
        ]
        GEN.load_giant_file_issue_metadata = lambda: {
            1: {
                "number": 1,
                "state": "closed",
                "title": "closed tracker",
                "owners": ["team"],
                "files": ["src/a.rs", "src/first.rs"],
            }
        }
        original_registry = GEN.load_giant_file_registry
        original_transition_list = GEN.load_giant_file_closed_issue_transition_list
        original_ratchets = GEN.load_giant_file_issue_ratchets
        GEN.load_giant_file_registry = self._patch_registry([], entries)
        # Mock the transition list to include these entries
        GEN.load_giant_file_closed_issue_transition_list = lambda: {
            "src/a.rs",
            "src/first.rs",
        }
        # Baselines match the seeded counts, so only the warn-and-pass path runs.
        GEN.load_giant_file_issue_ratchets = lambda: {
            "closed_deadline_entries": 2,
            "transition_list_entries": 2,
        }
        stderr = io.StringIO()
        try:
            with redirect_stderr(stderr):
                registrations = GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = original_registry
            GEN.load_giant_file_closed_issue_transition_list = original_transition_list
            GEN.load_giant_file_issue_ratchets = original_ratchets
        self.assertEqual(len(registrations), 2)
        warning = stderr.getvalue()
        self.assertIn("src/a.rs", warning)
        self.assertIn("src/first.rs", warning)
        self.assertEqual(warning.count("has a dead deadline"), 2)

    def test_closed_deadline_growth_warns(self) -> None:
        """Closed issue debt is reported without rejecting measured code."""
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entry = {
            "file": "src/a.rs",
            "owner": "team",
            "deadline": "2026-08-31",
            "decompose_issue": "#1",
        }
        GEN.load_giant_file_issue_metadata = lambda: {
            1: {
                "number": 1,
                "state": "closed",
                "title": "closed tracker",
                "owners": ["team"],
                "files": ["src/a.rs"],
            }
        }
        original_registry = GEN.load_giant_file_registry
        original_transition_list = GEN.load_giant_file_closed_issue_transition_list
        original_ratchets = GEN.load_giant_file_issue_ratchets
        GEN.load_giant_file_registry = self._patch_registry([], [entry])
        GEN.load_giant_file_closed_issue_transition_list = lambda: {"src/a.rs"}
        GEN.load_giant_file_issue_ratchets = lambda: {
            "closed_deadline_entries": 0,
            "transition_list_entries": 1,
        }
        try:
            with self.assertWarning() as ctx:
                GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = original_registry
            GEN.load_giant_file_closed_issue_transition_list = original_transition_list
            GEN.load_giant_file_issue_ratchets = original_ratchets
        self.assertIn(
            "closed deadline entries grew from snapshot baseline 0 to 1",
            str(ctx.exception),
        )

    def test_missing_planning_issue_warns_and_keeps_the_measured_row(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entries = [{"file": "src/a.rs", "owner": "team", "decision": "shrink"}]
        with patch.object(GEN, "load_giant_file_registry", self._patch_registry([], entries)), \
                patch.object(GEN, "load_giant_file_issue_metadata", return_value={}):
            with self.assertWarning() as warning:
                rows = GEN.build_giant_registrations(modules)
        self.assertEqual([row.file_path for row in rows], ["src/a.rs"])
        self.assertIn("deadline", str(warning.exception))
        self.assertIn("decompose_issue", str(warning.exception))

    def test_closed_issue_warning_keeps_the_measured_row(self) -> None:
        modules = [self._module("src/a.rs", 1500, giant=True)]
        entries = [{"file": "src/a.rs", "owner": "team", "decision": "shrink",
                    "deadline": "2026-01-01", "decompose_issue": "#1"}]
        issues = {1: {"state": "closed", "owners": ["team"], "files": ["src/a.rs"]}}
        with patch.object(GEN, "load_giant_file_registry", self._patch_registry([], entries)), \
                patch.object(GEN, "load_giant_file_issue_metadata", return_value=issues):
            with self.assertWarning() as warning:
                rows = GEN.build_giant_registrations(modules)
        self.assertEqual([row.file_path for row in rows], ["src/a.rs"])
        self.assertIn("has a dead deadline", str(warning.exception))
        self.assertIn("decompose_issue #1 is closed", str(warning.exception))

    def test_valid_registry_builds_rows(self) -> None:
        modules = [
            self._module("src/first.rs", 1200, giant=True),
            self._module("src/tracked.rs", 1500, giant=True),
        ]
        entries = [
            {
                "file": "src/first.rs",
                "decision": "keep",
                "owner": "team",
                "keep_reason": "cohesive generated parser table",
            },
            {
                "file": "src/tracked.rs",
                "owner": "team",
                "deadline": self._valid_shrink_deadline,
                "decompose_issue": "#3036",
            },
        ]
        orig = GEN.load_giant_file_registry
        GEN.load_giant_file_registry = self._patch_registry([], entries)
        try:
            regs = GEN.build_giant_registrations(modules)
        finally:
            GEN.load_giant_file_registry = orig
        by_path = {r.file_path: r for r in regs}
        self.assertEqual(by_path["src/first.rs"].decision, "keep")
        self.assertEqual(by_path["src/tracked.rs"].deadline, entries[1]["deadline"])
        self.assertEqual(by_path["src/tracked.rs"].owner, "team")


class GiantFileClosedIssueTest(MetadataWarningAssertions, unittest.TestCase):
    """Tests for closed-issue ratchet logic (#5234)."""

    def _module(self, path: str, prod: int, *, giant: bool) -> "GEN.ModuleEntry":
        flags = ("giant-file",) if giant else ()
        return GEN.ModuleEntry(
            module_path=path.replace("/", "::"),
            file_path=path,
            line_count=prod,
            prod_line_count=prod,
            test_line_count=0,
            flags=flags,
        )

    def _patch_registry(self, grandfathered, entries, baseline_paths=None):
        if baseline_paths is None:
            baseline_paths = list(grandfathered)
        return (
            lambda: (
                list(grandfathered),
                [dict(e) for e in entries],
                list(baseline_paths) if baseline_paths is not None else None,
            )
        )

    def test_issue_metadata_schema_accepts_open_and_closed_states(self) -> None:
        """Verify that load_giant_file_issue_metadata accepts both open and closed states."""
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            metadata_file = root / "issue_metadata.json"
            # Valid schema with both open and closed issues
            metadata_file.write_text(
                """{
                    "schema_version": 2,
                    "refreshed_at": "2026-08-10T00:00:00Z",
                    "ratchets": {
                        "closed_deadline_entries": 1,
                        "transition_list_entries": 1
                    },
                    "issues": [
                        {
                            "number": 1001,
                            "state": "open",
                            "title": "Open Issue",
                            "owners": ["team-a"],
                            "files": ["src/a.rs"]
                        },
                        {
                            "number": 1002,
                            "state": "closed",
                            "title": "Closed Issue",
                            "owners": ["team-b"],
                            "files": ["src/b.rs"]
                        }
                    ]
                }"""
            )
            # Monkey-patch the path
            orig_path = GEN.GIANT_FILE_ISSUE_METADATA
            orig_now = GEN.now_utc
            try:
                GEN.GIANT_FILE_ISSUE_METADATA = metadata_file
                # Mock now_utc to be within the 7-day freshness window
                GEN.now_utc = lambda: datetime(2026, 8, 12, 12, 0, 0, tzinfo=timezone.utc)
                issues = GEN.load_giant_file_issue_metadata()
                self.assertEqual(len(issues), 2)
                self.assertEqual(issues[1001]["state"], "open")
                self.assertEqual(issues[1002]["state"], "closed")
            finally:
                GEN.GIANT_FILE_ISSUE_METADATA = orig_path
                GEN.now_utc = orig_now

    def test_issue_metadata_rejects_invalid_states(self) -> None:
        """Verify that invalid states are rejected."""
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            metadata_file = root / "issue_metadata.json"
            metadata_file.write_text(
                """{
                    "schema_version": 2,
                    "refreshed_at": "2026-08-10T00:00:00Z",
                    "ratchets": {
                        "closed_deadline_entries": 0,
                        "transition_list_entries": 0
                    },
                    "issues": [
                        {
                            "number": 1001,
                            "state": "invalid_state",
                            "title": "Bad Issue",
                            "owners": ["team"],
                            "files": ["src/a.rs"]
                        }
                    ]
                }"""
            )
            orig_path = GEN.GIANT_FILE_ISSUE_METADATA
            orig_now = GEN.now_utc
            try:
                GEN.GIANT_FILE_ISSUE_METADATA = metadata_file
                GEN.now_utc = lambda: datetime(2026, 8, 12, 12, 0, 0, tzinfo=timezone.utc)
                with self.assertRaises(GEN.ParseError) as cm:
                    GEN.load_giant_file_issue_metadata()
                self.assertIn("invalid", str(cm.exception).lower())
            finally:
                GEN.GIANT_FILE_ISSUE_METADATA = orig_path
                GEN.now_utc = orig_now

    def test_issue_metadata_snapshot_staleness_warns(self) -> None:
        """Verify that stale snapshots (>30 days) remain visible warnings."""
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            metadata_file = root / "issue_metadata.json"
            # Snapshot is 31 days old
            metadata_file.write_text(
                """{
                    "schema_version": 2,
                    "refreshed_at": "2026-07-13T00:00:00Z",
                    "ratchets": {
                        "closed_deadline_entries": 1,
                        "transition_list_entries": 1
                    },
                    "issues": [
                        {
                            "number": 1001,
                            "state": "closed",
                            "title": "Issue",
                            "owners": ["team"],
                            "files": ["src/a.rs"]
                        }
                    ]
                }"""
            )
            orig_path = GEN.GIANT_FILE_ISSUE_METADATA
            orig_now = GEN.now_utc
            try:
                GEN.GIANT_FILE_ISSUE_METADATA = metadata_file
                # Now is 31 days after refreshed_at
                GEN.now_utc = lambda: datetime(2026, 8, 13, 12, 0, 0, tzinfo=timezone.utc)
                with self.assertWarning() as cm:
                    GEN.load_giant_file_issue_metadata()
                self.assertIn("older than 30 days", str(cm.exception))
            finally:
                GEN.GIANT_FILE_ISSUE_METADATA = orig_path
                GEN.now_utc = orig_now

    def test_load_transition_list(self) -> None:
        """Verify that transition list is loaded correctly."""
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            transition_file = root / "transition_list.txt"
            transition_file.write_text(
                """# Header comment
# Total: 3 entries

src/a.rs
src/b.rs
src/c.rs
"""
            )
            orig_path = GEN.GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST
            try:
                GEN.GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST = transition_file
                result = GEN.load_giant_file_closed_issue_transition_list()
                self.assertEqual(result, {"src/a.rs", "src/b.rs", "src/c.rs"})
            finally:
                GEN.GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST = orig_path

    def test_load_transition_list_missing_file_raises(self) -> None:
        """Verify that missing transition list raises ParseError."""
        nonexistent = REPO_ROOT / "scripts" / "nonexistent_transition_list.txt"
        # Ensure file doesn't exist
        if nonexistent.exists():
            nonexistent.unlink()
        orig_path = GEN.GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST
        try:
            GEN.GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST = nonexistent
            with self.assertRaises(GEN.ParseError):
                GEN.load_giant_file_closed_issue_transition_list()
        finally:
            GEN.GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST = orig_path

    def test_planning_counts_describe_growth(self) -> None:
        for key in GEN.GIANT_FILE_ISSUE_RATCHET_KEYS:
            measured = {
                "closed_deadline_entries": 5,
                "transition_list_entries": 5,
            }
            baselines = {
                "closed_deadline_entries": 5,
                "transition_list_entries": 5,
            }
            measured[key] = 6
            with self.subTest(key=key):
                problems = GEN.giant_file_issue_ratchet_problems(
                    **measured, baselines=baselines
                )
                self.assertEqual(len(problems), 1)
                self.assertIn("grew from snapshot baseline 5 to 6", problems[0])
                self.assertIn("advisory count", problems[0])

    def test_planning_counts_suggest_optional_refresh_after_shrink(self) -> None:
        for key in GEN.GIANT_FILE_ISSUE_RATCHET_KEYS:
            measured = {
                "closed_deadline_entries": 5,
                "transition_list_entries": 5,
            }
            baselines = {
                "closed_deadline_entries": 5,
                "transition_list_entries": 5,
            }
            measured[key] = 4
            with self.subTest(key=key):
                problems = GEN.giant_file_issue_ratchet_problems(
                    **measured, baselines=baselines
                )
                self.assertEqual(len(problems), 1)
                self.assertIn("shrank from snapshot baseline 5 to 4", problems[0])
                self.assertIn(
                    "python3 scripts/refresh_giant_file_issue_metadata.py",
                    problems[0],
                )

    def test_orphan_transition_list_entries_warn(self) -> None:
        """Orphan planning rows warn without corrupting measurements."""
        modules = [self._module("src/tracked.rs", 1500, giant=True)]
        entries = [
            {
                "file": "src/tracked.rs",
                "decision": "keep",
                "owner": "team",
                "keep_reason": "cohesive",
            }
        ]

        # Create transition list with orphan entry
        orphan_transition_list = {"src/tracked.rs", "src/orphan_entry.rs"}

        orig_registry = GEN.load_giant_file_registry
        orig_transition_list = GEN.load_giant_file_closed_issue_transition_list
        orig_ratchets = GEN.load_giant_file_issue_ratchets
        GEN.load_giant_file_registry = self._patch_registry([], entries)
        GEN.load_giant_file_closed_issue_transition_list = lambda: orphan_transition_list
        # Baseline matches the seeded list size so the orphan check is the only
        # failure the always-on ratchets leave behind.
        GEN.load_giant_file_issue_ratchets = lambda: {
            "closed_deadline_entries": 0,
            "transition_list_entries": len(orphan_transition_list),
        }

        try:
            with self.assertWarning() as cm:
                GEN.build_giant_registrations(modules)
            self.assertIn("orphan", str(cm.exception).lower())
            self.assertIn("src/orphan_entry.rs", str(cm.exception))
        finally:
            GEN.load_giant_file_registry = orig_registry
            GEN.load_giant_file_closed_issue_transition_list = orig_transition_list
            GEN.load_giant_file_issue_ratchets = orig_ratchets


if __name__ == "__main__":
    unittest.main()
