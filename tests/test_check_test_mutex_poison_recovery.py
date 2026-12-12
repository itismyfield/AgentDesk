"""Hermetic fixtures for the process-global `Mutex<()>` poison gate (#5185).

Every case here is a mutation of a *passing* fixture: the passing shape is
asserted first so that a detector which reports everything, or nothing, fails
these tests rather than sitting green next to a broken scan.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import call, patch

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts/check_test_mutex_poison_recovery.py"


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


gate = load_module("check_test_mutex_poison_recovery", SCRIPT)

RECOVERED = """
static SHARED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    #[test]
    fn case() {
        let _guard = super::SHARED_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
    }
}
"""

IF_LET_OK_DISCARD = """
static SHARED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn case() {
    if let Ok(_g) = super::SHARED_TEST_LOCK
        .lock()
    {
        critical_section();
    }
}
"""

WHILE_LET_OK_DISCARD = """
static SHARED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn case() {
    while let Ok(_g) = crate::SHARED_TEST_LOCK.lock() {
        critical_section();
        break;
    }
}
"""

DIRECT_DISCARD_WITH_PREFIX = """
static SHARED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn case() {
    let _url = URL_LITERAL;
    if let Ok(_g) = SHARED_TEST_LOCK.lock() {
        critical_section();
    }
}
"""

MATCH_DISCARD = """
static SHARED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn case() {
    match SHARED_TEST_LOCK.lock() {
        Ok(_g) => critical_section(),
        Err(_poisoned) => {}
    }
}
"""


class GateCase(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / "src").mkdir()

    def write(self, source: str, name: str = "src/service.rs") -> None:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source, "utf-8")

    def run_gate(self) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = gate.check(self.root, self.root / "src")
        return rc, out.getvalue(), err.getvalue()


class PropagationMutations(GateCase):
    def test_recovered_passes_and_unwrap_fails(self) -> None:
        self.write(RECOVERED)
        self.assertEqual(self.run_gate()[0], 0)
        self.write(
            RECOVERED.replace(".unwrap_or_else(|poison| poison.into_inner())", ".unwrap()")
        )
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("unwrap()", error)
        self.assertIn("src/service.rs", error)

    def test_expect_and_question_mark_are_caught(self) -> None:
        # `expect` is the spelling the first repair round left behind at
        # `shared_test_env_lock` sites; it panics on PoisonError identically.
        for replacement, label in (
            ('.expect("poisoned")', "expect(..)"),
            ("?", "?"),
        ):
            with self.subTest(mutation=replacement):
                self.write(
                    RECOVERED.replace(
                        ".unwrap_or_else(|poison| poison.into_inner())", replacement
                    )
                )
                rc, _, error = self.run_gate()
                self.assertEqual(rc, 1)
                self.assertIn(label, error)

    def test_unwrap_or_else_without_into_inner_is_not_recovery(self) -> None:
        self.write(
            RECOVERED.replace(
                ".unwrap_or_else(|poison| poison.into_inner())",
                '.unwrap_or_else(|_| panic!("poisoned"))',
            )
        )
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("unwrap_or_else(..) without into_inner", error)

    def test_path_form_recovery_is_accepted(self) -> None:
        self.write(
            RECOVERED.replace(
                ".unwrap_or_else(|poison| poison.into_inner())",
                ".unwrap_or_else(std::sync::PoisonError::into_inner)",
            )
        )
        self.assertEqual(self.run_gate()[0], 0)


class DiscardingConsumers(GateCase):
    def test_if_let_ok_binding_is_rejected(self) -> None:
        self.write(IF_LET_OK_DISCARD)
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("if let Ok(..)", error)
        self.assertIn("silently skips the critical section", error)

    def test_while_let_ok_binding_is_rejected(self) -> None:
        self.write(WHILE_LET_OK_DISCARD)
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("while let Ok(..)", error)
        self.assertIn("silently skips the critical section", error)

    def test_accessor_lock_result_is_classified_too(self) -> None:
        self.write(
            """
fn shared_env_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> =
        std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

fn case() {
    if let Ok(_g) = crate::shared_env_lock().lock() {
        critical_section();
    }
}
"""
        )
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("shared_env_lock.lock().if let Ok(..)", error)

    def test_ok_chain_remains_a_declared_hole(self) -> None:
        self.write(
            RECOVERED.replace(
                ".unwrap_or_else(|poison| poison.into_inner())",
                ".ok().and_then(|guard| Some(guard))",
            )
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_let_else_remains_a_declared_hole(self) -> None:
        self.write(
            RECOVERED.replace(
                "let _guard = super::SHARED_TEST_LOCK\n"
                "            .lock()\n"
                "            .unwrap_or_else(|poison| poison.into_inner());",
                "let Ok(_guard) = super::SHARED_TEST_LOCK.lock() else { return; };",
            )
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_parenthesized_receiver_remains_a_declared_hole(self) -> None:
        self.write(
            RECOVERED.replace(
                "let _guard = super::SHARED_TEST_LOCK\n"
                "            .lock()\n"
                "            .unwrap_or_else(|poison| poison.into_inner());",
                "if let Ok(_guard) = (super::SHARED_TEST_LOCK.lock()) {\n"
                "            critical_section();\n"
                "        }",
            )
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_block_wrapped_lock_expression_remains_a_declared_hole(self) -> None:
        self.write(
            RECOVERED.replace(
                "let _guard = super::SHARED_TEST_LOCK\n"
                "            .lock()\n"
                "            .unwrap_or_else(|poison| poison.into_inner());",
                "if let Ok(_guard) = { super::SHARED_TEST_LOCK.lock() } {\n"
                "            critical_section();\n"
                "        }",
            )
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_let_chain_remains_a_declared_hole(self) -> None:
        self.write(IF_LET_OK_DISCARD.replace("if let Ok", "if true && let Ok"))
        self.assertEqual(self.run_gate()[0], 0)

    def test_match_discard_remains_a_declared_hole(self) -> None:
        self.write(MATCH_DISCARD)
        self.assertEqual(self.run_gate()[0], 0)

    def test_match_form_recovery_is_accepted(self) -> None:
        self.write(
            RECOVERED.replace(
                """.lock()
            .unwrap_or_else(|poison| poison.into_inner());""",
                """.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };""",
            ).replace("let _guard = super::SHARED_TEST_LOCK", "let _guard = match super::SHARED_TEST_LOCK")
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_commented_out_propagation_is_not_a_site(self) -> None:
        self.write(
            RECOVERED
            + "\n// Historical shape: SHARED_TEST_LOCK.lock().unwrap();\n"
        )
        self.assertEqual(self.run_gate()[0], 0)


class LexerRegression(GateCase):
    def test_skips_unrelated_source_and_reports_multiline_lock(self) -> None:
        self.write("pub fn unrelated() {}\n", "src/unrelated.rs")
        self.write(
            "pub static SHARED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());\n",
            "src/lib.rs",
        )
        source = """fn case() {
    let _guard = crate::SHARED_TEST_LOCK /**/
        .lock()
        .unwrap_or_else(|p| p.into_inner());
}
"""
        self.write(source)
        with patch.object(Path, "read_text", autospec=True, side_effect=Path.read_text) as reads:
            rc, out, _ = self.run_gate()
        self.assertEqual(rc, 0)
        self.assertIn("3 file(s) scanned", out)
        paths = [read.args[0] for read in reads.call_args_list]
        self.assertEqual(paths.count(self.root / "src/unrelated.rs"), 1)

        unrelated = "pub fn unrelated() { local.lock(); }\n"
        self.write(unrelated, "src/unrelated.rs")
        self.write(source.replace("unwrap_or_else(|p| p.into_inner())", "unwrap()"))
        with patch.object(gate, "_lex_rust_tokens", wraps=gate._lex_rust_tokens) as lexer:
            rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("src/service.rs:2: SHARED_TEST_LOCK.lock().unwrap()", error)
        self.assertNotIn(call(unrelated), lexer.call_args_list)

    def test_urls_and_raw_strings_do_not_desynchronize_discard_detection(self) -> None:
        fixtures = (
            ("d1_no_slashes", '"https:_example.com/docs"'),
            ("d2_url_with_slashes", '"https://example.com/docs"'),
            ("d4_slashes_in_format_string", 'format!("{}//{}", "a", "b")'),
            ("d8_raw_string_hash", 'r#"https://example.com/docs"#'),
        )
        for name, literal in fixtures:
            with self.subTest(fixture=name):
                self.write(
                    DIRECT_DISCARD_WITH_PREFIX.replace("URL_LITERAL", literal)
                )
                rc, _, error = self.run_gate()
                self.assertEqual(rc, 1)
                self.assertIn("if let Ok(..)", error)

    def test_propagating_site_after_url_stays_rejected(self) -> None:
        self.write(
            DIRECT_DISCARD_WITH_PREFIX
            .replace("URL_LITERAL", '"https://example.com/docs"')
            .replace(
                "if let Ok(_g) = SHARED_TEST_LOCK.lock() {\n"
                "        critical_section();\n"
                "    }",
                "let _g = SHARED_TEST_LOCK.lock().unwrap();",
            )
        )
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("unwrap()", error)

    def test_literal_matrix_masks_fake_sites_without_hiding_real_sites(self) -> None:
        literals = (
            r"'\"'", r"'\''", r"'\\'", r"'\x41'", r"'\u{1F_980}'", "'한'",
            r"b'\"'", r"b'\''", r"b'\\'", r"b'\x41'",
            r'"fake SHARED_TEST_LOCK.lock().unwrap() \" tail"',
            r'b"fake SHARED_TEST_LOCK.lock().unwrap() \" tail"',
            r'r#"fake SHARED_TEST_LOCK.lock().unwrap() "#',
            r'br##"fake SHARED_TEST_LOCK.lock().unwrap()"##',
            "'label: loop { break 'label; }", "&'static str",
        )
        declarations = "\n".join(
            f"    let _value_{index} = {literal};"
            for index, literal in enumerate(literals)
        )
        source = RECOVERED.replace("fn case() {", f"fn case() {{\n{declarations}")
        self.write(source)
        self.assertEqual(self.run_gate()[0], 0)
        self.write(source.replace(
            ".unwrap_or_else(|poison| poison.into_inner())", ".unwrap()"
        ))
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertEqual(error.count("SHARED_TEST_LOCK.lock().unwrap()"), 1)

    def test_valid_literal_matrix_compiles_once_with_rust_2024(self) -> None:
        source = r'''
#![allow(dead_code, unused_labels, unused_variables)]
const CHARS: [char; 6] = ['\"', '\'', '\\', '\x41', '\u{1F_980}', '한'];
const BYTES: [u8; 4] = [b'\"', b'\'', b'\\', b'\x41'];
const STRINGS: (&str, &[u8], &str, &[u8]) = ("quote \" slash \\ tail",
    b"quote \" slash \\ tail", r#"raw " // /*"#, br##"raw " // /*"##);
fn lifetime<'a>(value: &'a str) -> &'a str { value }
fn label() { 'outer: loop { break 'outer; } }
fn comments() { /* ordinary */ /* nested /* inner */ tail */ }
'''
        path = self.root / "literal_matrix.rs"
        path.write_text(source, "utf-8")
        result = subprocess.run(
            ["rustc", "--edition=2024", "--crate-type=lib", str(path),
             "-o", str(self.root / "literal_matrix.rlib")],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_comment_width_sweep_preserves_forward_consumers(self) -> None:
        consumers = ((".unwrap_or_else(|p| p.into_inner())", 0), (".unwrap()", 1),
                     ('.unwrap_or_else(|_| panic!("p"))', 1))
        needle = ".lock()\n            .unwrap_or_else(|poison| poison.into_inner())"
        for width in (0, 107, 108, 123, 124, 131, 200):
            for consumer, expected in consumers:
                with self.subTest(width=width, consumer=consumer):
                    self.write(RECOVERED.replace(
                        needle, f".lock()/*{'x' * width}*/{consumer}"
                    ))
                    self.assertEqual(self.run_gate()[0], expected)
        for comment in ("// line\n", "/* block */", "/* outer /* inner */ tail */"):
            self.write(RECOVERED.replace(needle, f".lock(){comment}.unwrap()"))
            self.assertEqual(self.run_gate()[0], 1)

    def test_unmatched_unwrap_or_else_is_untrusted(self) -> None:
        # Intentionally malformed, source-preserving fixtures; not compile-preserving.
        malformed = RECOVERED.replace(
            ".unwrap_or_else(|poison| poison.into_inner());",
            '.unwrap_or_else(|_| panic!("unterminated");',
        )
        suffixes = (
            "",
            "\nfn later(p: std::sync::PoisonError<()>) { let _ = p.into_inner(); }",
        )
        for suffix in suffixes:
            with self.subTest(later_into_inner=bool(suffix)):
                self.write(malformed + suffix)
                rc, _, error = self.run_gate()
                self.assertEqual(rc, 2)
                self.assertIn("file scan is untrusted", error)
                self.assertIn(
                    "unmatched unwrap_or_else opening delimiter at source offset", error
                )

    def test_lexer_mismatch_is_fail_closed(self) -> None:
        self.write(IF_LET_OK_DISCARD)
        path = self.root / "src/service.rs"
        with patch.object(gate, "_lex_rust_tokens", return_value=[]), patch.object(
            gate, "_mask_non_code", return_value=path.read_text("utf-8")
        ):
            with self.assertRaises(gate.UntrustedScan) as raised:
                gate.scan_file(self.root, path, frozenset({"SHARED_TEST_LOCK"}))
        self.assertIn("file scan is untrusted", str(raised.exception))


class InventoryScope(GateCase):
    def test_inventory_lexes_only_possible_mutex_declarations(self) -> None:
        self.write("fn local() { let m: Mutex<()> = Mutex::new(()); }", "src/local.rs")
        self.write("use std::sync::Mutex; static COUNT: u32 = 0;", "src/count.rs")
        lock = "static LOCK: Mutex /* gap */ <()> = Mutex::new(());"
        accessor = "fn shared_env_lock() -> &'static std::sync::Mutex<()> { &crate::LOCK }"
        self.write(lock, "src/lib.rs")
        self.write(accessor, "src/shared.rs")
        files = sorted((self.root / "src").glob("*.rs"))
        with patch.object(gate, "_lex_rust_tokens", wraps=gate._lex_rust_tokens) as lexer:
            inventory = gate.discover_inventory(self.root, files)
        self.assertEqual(
            inventory, {"LOCK": ["src/lib.rs"], "shared_env_lock": ["src/shared.rs"]}
        )
        self.assertCountEqual(lexer.call_args_list, [call(lock), call(accessor)])

    def test_accessor_returning_static_unit_mutex_is_covered(self) -> None:
        self.write(
            """
fn shared_env_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

#[test]
fn case() {
    let _guard = shared_env_lock().lock().unwrap();
}
"""
        )
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("shared_env_lock.lock().unwrap()", error)

    def test_tokio_mutex_is_out_of_scope(self) -> None:
        """`.lock().await` cannot be poisoned; flagging it would be pure noise."""
        self.write(RECOVERED)
        self.write(
            """
fn auto_heal_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

static ASYNC_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

#[tokio::test]
async fn case() {
    let _a = auto_heal_test_lock().lock().await;
    let _b = ASYNC_LOCK.lock().await;
}
""",
            "src/async_lane.rs",
        )
        rc, out, _ = self.run_gate()
        self.assertEqual(rc, 0)
        self.assertNotIn("auto_heal_test_lock", out)
        self.assertNotIn("ASYNC_LOCK", out)

    def test_guarded_state_mutex_is_out_of_scope(self) -> None:
        """`Mutex<HashMap<..>>` recovery is a decision about the value."""
        self.write(RECOVERED)
        self.write(
            """
static STATE: std::sync::Mutex<std::collections::HashMap<String, u64>> =
    std::sync::Mutex::new(std::collections::HashMap::new());

#[test]
fn case() {
    let _guard = STATE.lock().unwrap();
}
""",
            "src/state.rs",
        )
        rc, out, _ = self.run_gate()
        self.assertEqual(rc, 0)
        self.assertNotIn("STATE", out)

    def test_per_key_mutex_map_is_not_a_process_global(self) -> None:
        self.write(RECOVERED)
        self.write(
            """
static SESSION_TURN_LOCKS: std::sync::LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);
""",
            "src/per_key.rs",
        )
        rc, out, _ = self.run_gate()
        self.assertEqual(rc, 0)
        self.assertNotIn("SESSION_TURN_LOCKS", out)

    def test_alias_receiver_remains_unattributed(self) -> None:
        self.write(
            RECOVERED
            + """

fn alias_case() {
    let m = &SHARED_TEST_LOCK;
    if let Ok(_g) = m.lock() {
        critical_section();
    }
}
"""
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_helper_parameter_remains_unattributed(self) -> None:
        self.write(
            RECOVERED
            + """

fn helper_case(lock: &'static std::sync::Mutex<()>) {
    if let Ok(_g) = lock.lock() {
        critical_section();
    }
}
"""
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_type_alias_hides_the_inventory_declaration(self) -> None:
        self.write(
            RECOVERED
            + """

type UnitLock = std::sync::Mutex<()>;
static ALIASED_LOCK: UnitLock = std::sync::Mutex::new(());

fn alias_case() {
    if let Ok(_g) = ALIASED_LOCK.lock() {
        critical_section();
    }
}
"""
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_macro_generated_name_hides_the_inventory_declaration(self) -> None:
        self.write(
            RECOVERED
            + """

macro_rules! make_lock {
    ($name:ident) => {
        static $name: std::sync::Mutex<()> = std::sync::Mutex::new(());
    };
}
make_lock!(MACRO_LOCK);

fn macro_case() {
    if let Ok(_g) = MACRO_LOCK.lock() {
        critical_section();
    }
}
"""
        )
        self.assertEqual(self.run_gate()[0], 0)

    def test_same_named_local_is_fail_closed(self) -> None:
        self.write(
            RECOVERED
            + """

fn shadow_case() {
    let SHARED_TEST_LOCK = std::sync::Mutex::new(());
    if let Ok(_g) = SHARED_TEST_LOCK.lock() {
        critical_section();
    }
}
"""
        )
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("if let Ok(..)", error)

    def test_empty_inventory_is_a_broken_scan_not_a_clean_tree(self) -> None:
        self.write("pub fn nothing() {}\n")
        rc, _, error = self.run_gate()
        self.assertEqual(rc, 2)
        self.assertIn("broken scan", error)

    def test_inventory_is_printed_so_the_covered_set_is_reviewable(self) -> None:
        self.write(RECOVERED)
        rc, out, _ = self.run_gate()
        self.assertEqual(rc, 0)
        self.assertIn("SHARED_TEST_LOCK: src/service.rs", out)


class RealTreeContract(unittest.TestCase):
    def test_repository_inventory_is_non_trivial(self) -> None:
        inventory = gate.discover_inventory(
            REPO_ROOT, sorted((REPO_ROOT / "src").rglob("*.rs"))
        )
        # A detector that silently stopped matching would still report "0
        # propagating or discarding acquisitions". Pin that it is looking at a
        # real inventory, and at the two mutexes whose cascades this gate exists
        # to prevent.
        self.assertGreaterEqual(len(inventory), 20)
        self.assertIn("shared_test_env_lock", inventory)
        self.assertIn("TEST_LOCK", inventory)


if __name__ == "__main__":
    unittest.main()
