"""Contract + discrimination tests for the completed-turn ledger writer allowlist (#5071 T1 S7').

The tests below are split into two groups on purpose.

SOURCE CONTRACT (against the real tree) pins what the gate cannot check about
itself: the scan root, hand-verified classifier probes, and that CI actually
runs the gate.

DISCRIMINATION (against synthetic fixtures) answers the only question that makes
a green gate worth anything: WHAT BREAKS IT. Every mutation below is applied and
asserted on. The bare-reference and `use .. as` scans close the
alias/function-value holes; name-constructing macros remain a measured lexical
blind spot and are declared in the script's docstring and runtime output. A gate
that hides its holes is worse than no gate.
"""

from __future__ import annotations

import importlib.util
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch
from scripts.ci.script_check_registry import registry_text

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_durable_frontier_writer_call_sites.py"
SPEC = importlib.util.spec_from_file_location("durable_frontier_writer_guard", SCRIPT)
guard = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(guard)
INTAKE_SCRIPT = ROOT / "scripts/check_intake_outbox_done_writer_call_sites.py"
INTAKE_SPEC = importlib.util.spec_from_file_location(
    "intake_outbox_done_writer_guard_for_skip_tests", INTAKE_SCRIPT
)
intake_guard = importlib.util.module_from_spec(INTAKE_SPEC)
INTAKE_SPEC.loader.exec_module(intake_guard)

ZERO_PINNED = {"record_merged_alias", "settle_without_turn"}


# CLASSIFIER PROBES: `(file, symbol, production_count, count_ignoring_cfg_test)`,
# each verified BY HAND against the file's `#[cfg(test)]` boundaries rather than
# taken from the scanner's own output.
#
# Why this table exists. The production/test classifier is an ORACLE the counts
# depend on: if it drifts, `EXPECTED_CALL_SITES` drifts with it and both agree
# with each other while being wrong. The pairs below break that coupling from
# both sides -- the first number moves if the classifier starts hiding
# production code, the second if the stripper or the call regex changes at all.
#
LEDGER = "src/services/discord/outbound/completed_turn_ledger.rs"
MANUAL_CLASSIFICATION = [
    ("src/services/discord/queue_io/turn_admission.rs", "record_merged_alias", 1, 1),
    ("src/services/discord/queue_io.rs", "settle_without_turn", 1, 1),
    ("src/services/discord/router/intake_dispatch/notice.rs", "settle_without_turn", 1, 1),
    (LEDGER, "record_alias_at", 1, 4),
    (LEDGER, "mutate_at", 2, 2),
    (LEDGER, "mutate_at_with_sync", 1, 3),
    (LEDGER, "prune_ledger", 1, 4),
]


def write(root: Path, rel: str, body: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")


class SourceContractTests(unittest.TestCase):
    """Pins the real tree. These are the assertions that go red on a real move."""

    def test_shared_skip_pin_is_the_only_path_and_count_source(self):
        self.assertIs(
            guard.PINNED_TEST_ONLY_MODULE_FILES,
            guard._SKIP_PIN.PINNED_TEST_ONLY_MODULE_FILES,
        )
        self.assertIs(guard.PINNED_TEST_ONLY_MODULE_FILES,
                      guard._SKIP_PIN.PINNED_RESOLVER_TEST_ONLY_FILES)

    def test_scan_root_is_all_of_src(self):
        """Narrowing the scan is the cheapest way to fake a green gate."""
        self.assertEqual(guard.SCAN_ROOT.as_posix(), "src")

    def test_ci_script_checks_runs_this_gate(self):
        """A gate nobody runs is the #5003 shape. Pin the wiring, not the intent."""
        wiring = registry_text(ROOT)
        self.assertIn("scripts/check_durable_frontier_writer_call_sites.py", wiring)

    def test_classifier_matches_hand_verified_cfg_test_boundaries(self):
        """Breaks the oracle coupling: the classifier is checked, not trusted.

        Both numbers are asserted. The production count catches a classifier
        that starts hiding production code (the struct-field bug); the
        ignore-cfg-test count catches a stripper or regex change that would move
        both numbers together and stay self-consistent.
        """
        for rel, symbol, want_prod, want_all in MANUAL_CLASSIFICATION:
            with self.subTest(file=rel, symbol=symbol):
                call = re.compile(rf"\b{symbol}\s*\(")
                defn = re.compile(rf"\bfn\s+{symbol}\s*\(")
                prod = 0
                every = 0
                for _lineno, code, is_production in guard.production_lines(ROOT / rel):
                    if defn.search(code):
                        continue
                    hits = len(call.findall(code))
                    every += hits
                    if is_production:
                        prod += hits
                self.assertEqual(prod, want_prod, f"production count for {symbol} in {rel}")
                self.assertEqual(every, want_all, f"cfg(test)-blind count for {symbol} in {rel}")


class CfgTestNestingTests(unittest.TestCase):
    def classify(self, body: str) -> dict[str, bool]:
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "fixture.rs"
            path.write_text(body, encoding="utf-8")
            return {
                code.strip(): production
                for _line, code, production in guard.production_lines(path)
                if code.strip()
            }

    def test_statement_in_command_scope_keeps_next_function_production(self):
        lines = self.classify(
            "async fn queued() {\n"
            "    crate::services::cluster::channel_home::command_scope(permit, async {\n"
            "        #[cfg(test)]\n"
            '        home_fence::pause("queued").await;\n'
            "        Ok(())\n"
            "    })\n"
            "    .await\n"
            "}\n"
            "async fn cmd_clear() {\n"
            "    ctx.say(SESSION_CLEARED_RESPONSE).await;\n"
            "}\n"
        )
        self.assertFalse(lines["home_fence::pause(        ).await;"])
        self.assertTrue(lines["ctx.say(SESSION_CLEARED_RESPONSE).await;"])
        self.assertTrue(lines["Ok(())"])

    def test_statement_at_zero_group_depth_keeps_following_call(self):
        lines = self.classify(
            "fn command() {\n"
            "    #[cfg(test)]\n"
            "    test_probe();\n"
            "    production_call();\n"
            "}\n"
        )
        self.assertFalse(lines["test_probe();"])
        self.assertTrue(lines["production_call();"])

    def test_nested_tail_expression_disarms_at_enclosing_group_close(self):
        lines = self.classify(
            "fn command() {\n"
            "    outer(async {\n"
            "        inner(\n"
            "            #[cfg(test)]\n"
            "            test_probe()\n"
            "        );\n"
            "        production_call();\n"
            "    });\n"
            "}\n"
            "fn next() {\n"
            "    next_production_call();\n"
            "}\n"
        )
        self.assertFalse(lines["test_probe()"])
        self.assertTrue(lines["production_call();"])
        self.assertTrue(lines["next_production_call();"])

    def test_test_blocks_and_items_still_exclude_their_bodies(self):
        lines = self.classify(
            "fn command() {\n"
            "    outer(async {\n"
            "        #[cfg(test)]\n"
            "        {\n"
            "            test_block_call();\n"
            "        }\n"
            "        production_call();\n"
            "    });\n"
            "}\n"
            "#[cfg(test)]\n"
            "fn test_item() {\n"
            "    test_item_call();\n"
            "}\n"
            "fn next() {\n"
            "    next_production_call();\n"
            "}\n"
        )
        self.assertFalse(lines["test_block_call();"])
        self.assertFalse(lines["test_item_call();"])
        self.assertTrue(lines["production_call();"])
        self.assertTrue(lines["next_production_call();"])

    def test_literal_and_comment_delimiters_do_not_disarm(self):
        for literal in ['";)"', 'r#";)\n;)"#', "';'", "')'"]:
            with self.subTest(literal=literal):
                lines = self.classify(
                    "fn command() {\n"
                    "    outer(async {\n"
                    "        #[cfg(test)]\n"
                    f"        let _ = {literal}.to_string().len() + /* ; ) */\n"
                    "            {\n"
                    "                test_only_call();\n"
                    "                0\n"
                    "            };\n"
                    "        production_call();\n"
                    "    });\n"
                    "}\n"
                )
                self.assertFalse(lines["test_only_call();"])
                self.assertTrue(lines["production_call();"])

    def assert_say_visible(
        self, body: str, test_line: str | None = None,
        production_line: str = "ctx.say(PRODUCTION_RESPONSE).await;",
    ):
        lines = self.classify(body)
        if test_line is not None:
            self.assertFalse(lines[test_line])
        self.assertTrue(lines[production_line])
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "fixture.rs"
            path.write_text(body, encoding="utf-8")
            production = guard._production_text(path)
        self.assertEqual(len(re.findall(r"\.\s*say\s*\(", production)), 1)
        self.assertNotIn("TEST_RESPONSE", production)

    def test_comma_in_enclosing_group_keeps_next_element_writer_production(self):
        cases = {
            "match_arm": (
                "    outer(async {\n"
                "        match state {\n"
                "            #[cfg(test)]\n"
                "            Test => test_sink.say(TEST_RESPONSE).await,\n"
                "            Live => {\n"
                "                ctx.say(PRODUCTION_RESPONSE).await;\n"
                "            }\n"
                "        }\n"
                "    });\n",
                "Test => test_sink.say(TEST_RESPONSE).await,",
            ),
            "struct_literal_field": (
                "    Some(S {\n"
                "        #[cfg(test)]\n"
                "        test_field: test_sink.say(TEST_RESPONSE).await,\n"
                "        live_field: {\n"
                "            ctx.say(PRODUCTION_RESPONSE).await;\n"
                "            value\n"
                "        },\n"
                "    });\n",
                "test_field: test_sink.say(TEST_RESPONSE).await,",
            ),
            "function_pointer_struct_field": (
                "    Some(S {\n"
                "        #[cfg(test)]\n"
                "        callback: Option::<fn(u8, u8)>::None,\n"
                "        live_field: {\n"
                "            ctx.say(PRODUCTION_RESPONSE).await;\n"
                "            value\n"
                "        },\n"
                "    });\n",
                "callback: Option::<fn(u8, u8)>::None,",
            ),
            "array_element": (
                "    outer([\n"
                "        #[cfg(test)]\n"
                "        test_sink.say(TEST_RESPONSE).await,\n"
                "        {\n"
                "            ctx.say(PRODUCTION_RESPONSE).await;\n"
                "            value\n"
                "        },\n"
                "    ]);\n",
                "test_sink.say(TEST_RESPONSE).await,",
            ),
        }
        for shape, (body, test_line) in cases.items():
            with self.subTest(shape=shape):
                self.assert_say_visible("async fn command() {\n" + body + "}\n", test_line)

    def test_last_cfg_closure_parameter_keeps_body_writer_production(self):
        for declaration in (True, False):
            for trailing_comma in (True, False):
                with self.subTest(declaration=declaration, trailing_comma=trailing_comma):
                    parameter = "x: ()" + ("," if trailing_comma else "")
                    body = (
                        "async fn command() {\n"
                        + ("    let f = |\n" if declaration else "    register(\n        |\n")
                        + "        #[cfg(test)]\n"
                        + f"        {parameter}\n"
                        + "    | {\n"
                        + "        ctx.say(PRODUCTION_RESPONSE).await;\n"
                        + ("    };\n" if declaration else "    });\n")
                        + "}\n"
                    )
                    self.assert_say_visible(body, parameter)

    def test_inline_cfg_closure_parameter_keeps_body_writer_in_production_text(self):
        body = (
            "async fn command() {\n"
            "    let f = |#[cfg(test)] x: ()| { ctx.say(PRODUCTION_RESPONSE).await; };\n"
            "}\n"
        )
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "fixture.rs"
            path.write_text(body, encoding="utf-8")
            production = guard._production_text(path)
        self.assertEqual(len(re.findall(r"\.\s*say\s*\(", production)), 1)
        self.assertIn("PRODUCTION_RESPONSE", production)
        self.assertNotIn("x: ()", production)

    def test_whole_cfg_closure_still_excludes_its_body(self):
        self.assert_say_visible(
            "async fn command() {\n"
            "    #[cfg(test)]\n"
            "    let f = |p| {\n"
            "        test_sink.say(TEST_RESPONSE).await;\n"
            "    };\n"
            "    ctx.say(PRODUCTION_RESPONSE).await;\n"
            "}\n",
            "test_sink.say(TEST_RESPONSE).await;",
        )

    def test_unrecognized_closure_prefix_exposes_body_writer(self):
        for braced in (True, False):
            with self.subTest(braced=braced):
                production_line = "ctx.say(PRODUCTION_RESPONSE).await" + (";" if braced else "")
                body = (
                    "async fn command() {\n"
                    "    let f = loop {\n"
                    "        break |\n"
                    "            #[cfg(test)]\n"
                    "            probe: ()\n"
                    + ("        | {\n" if braced else "        |\n")
                    + f"            {production_line}\n"
                    + ("        };\n" if braced else "        ;\n")
                    + "    };\n"
                    "}\n"
                )
                self.assert_say_visible(body, production_line=production_line)

    def test_array_tail_close_keeps_first_following_writer_production(self):
        self.assert_say_visible(
            "async fn command() {\n"
            "    outer([\n"
            "        #[cfg(test)]\n"
            "        test_sink.say(TEST_RESPONSE).await\n"
            "    ], {\n"
            "        ctx.say(PRODUCTION_RESPONSE).await;\n"
            "    });\n"
            "}\n",
            "test_sink.say(TEST_RESPONSE).await",
        )

    def test_block_tail_close_keeps_first_following_writer_production(self):
        self.assert_say_visible(
            "async fn command() {\n"
            "    {\n"
            "        #[cfg(test)]\n"
            "        test_sink.say(TEST_RESPONSE).await\n"
            "    }\n"
            "    ctx.say(PRODUCTION_RESPONSE).await;\n"
            "    production_call();\n"
            "}\n",
            "test_sink.say(TEST_RESPONSE).await",
        )


class DiscriminationTests(unittest.TestCase):
    """Every assertion here is a mutation that was applied and then reverted."""

    def fixture(self) -> Path:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(
            root,
            LEDGER,
            "pub fn record_merged_alias() {}\n"
            "pub fn settle_without_turn() {}\n",
        )
        write(
            root,
            "src/services/discord/queue_io/turn_admission.rs",
            "fn record() {\n"
            "    completed_turn_ledger::record_merged_alias();\n"
            "}\n",
        )
        write(
            root,
            "src/services/discord/queue_io.rs",
            "fn a() { settle_without_turn(); }\n"
            "fn b() { settle_without_turn(); }\n",
        )
        return root

    def expected(self, **overrides: dict[str, int]) -> dict[str, dict[str, int]]:
        base = {symbol: {} for symbol in guard.EXPECTED_CALL_SITES}
        base["record_merged_alias"] = {"src/services/discord/queue_io/turn_admission.rs": 1}
        base["settle_without_turn"] = {"src/services/discord/queue_io.rs": 2}
        base.update(overrides)
        return base

    def run_guard(self, root: Path, expected=None) -> tuple[bool, str]:
        expected = self.expected() if expected is None else expected
        with patch.object(guard, "EXPECTED_CALL_SITES", expected):
            return guard.check(root, pinned_test_only_files=frozenset())

    def run_both_skip_gates(
        self, root: Path, pinned: frozenset[str] | set[str]
    ) -> tuple[tuple[bool, str], tuple[bool, str]]:
        zero = {symbol: {} for symbol in guard.EXPECTED_CALL_SITES}
        with patch.object(guard, "EXPECTED_CALL_SITES", zero):
            return (
                guard.check(root, pinned_test_only_files=pinned),
                intake_guard.check(root, {}, pinned_test_only_files=pinned),
            )

    def rustc(self, root: Path, main: Path, *cfg: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                "rustc",
                "--edition=2021",
                *cfg,
                str(main),
                "-o",
                str(root / "fixture-bin"),
            ],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_pin_mutations_report_both_directions(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(root, "src/main.rs", "#[cfg(test)] mod helper;\nfn main() {}\n")
        removed_path = "src/helper.rs"
        write(root, removed_path, "")
        canonical = frozenset({removed_path})
        mutations = {
            "remove": (
                canonical - {removed_path},
                "scan-only (newly skipped)",
            ),
            "add": (
                canonical | {"src/does_not_exist.rs"},
                "pin-only (no longer skipped)",
            ),
            "case": (
                (canonical - {removed_path}) | {removed_path.swapcase()},
                "scan-only (newly skipped)",
            ),
        }
        for name, (pin, needle) in mutations.items():
            with self.subTest(mutation=name):
                for ok, message in self.run_both_skip_gates(root, pin):
                    self.assertFalse(ok, message)
                    self.assertIn(needle, message)
                    if name == "case":
                        self.assertIn("pin-only (no longer skipped)", message)
                    self.assertIn("scripts/test_only_module_skip_pin.py", message)

    def test_census_survives_pin_comparison_bypass(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", "#[cfg(test)] mod helper;\nfn main() {}\n")
        write(root, "src/helper.rs", "")
        original = guard._SKIP_PIN.skip_pin_drift
        guard._SKIP_PIN.skip_pin_drift = lambda *_args, **_kwargs: None
        try:
            with self.assertRaisesRegex(RuntimeError, "skipped census differs"):
                guard._SKIP_PIN.validated_scan_files(
                    root, guard.SCAN_ROOT, guard.is_test_file, pinned_paths=set()
                )
        finally:
            guard._SKIP_PIN.skip_pin_drift = original

    def test_validated_scan_files_composes_module_graph_once(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/main.rs", "#[cfg(test)] mod helper;\nmod tests;\nfn main() {}\n")
        write(root, "src/helper.rs", "")
        write(root, "src/tests.rs", "")
        pin = guard._SKIP_PIN
        with patch.object(
            pin, "_composed_declarations", wraps=pin._composed_declarations
        ) as composed:
            all_files, skips = pin.validated_scan_files(
                root, guard.SCAN_ROOT, guard.is_test_file, pinned_paths={"src/helper.rs"}
            )
        self.assertEqual(composed.call_count, 1)
        self.assertEqual(
            sorted(path.relative_to(root).as_posix() for path in skips),
            ["src/helper.rs", "src/tests.rs"],
        )
        self.assertEqual(len(all_files), 3)

    def test_empty_production_input_reports_the_resolver_guard_not_a_fallback_path(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        write(root, "src/only_tests.rs", "")
        with self.assertRaisesRegex(
            RuntimeError,
            "production file list is empty.*empty-input fallback",
        ) as raised:
            guard._SKIP_PIN.validated_scan_files(
                root,
                guard.SCAN_ROOT,
                guard.is_test_file,
                pinned_paths={"src/only_tests.rs"},
            )
        self.assertNotIn("outside lexical src/ enumeration", str(raised.exception))

    def test_four_resolver_holes_and_basename_bypass_fail_both_gates(self):
        prelude = (
            "pub fn record_merged_alias() {}\n"
            "pub mod db { pub mod intake_outbox { pub fn mark_done() {} } }\n"
        )
        shared = (
            "pub fn run() { crate::record_merged_alias(); "
            "crate::db::intake_outbox::mark_done(); }\n"
        )
        scenarios = {
            "path_mod_comment": (
                '#[path="shared.rs"]\n// trivia\nmod production_shared;\n'
                '#[cfg(test)]\n#[path="shared.rs"]\nmod test_alias;\n',
                (),
                "src/shared.rs",
            ),
            "macro_generated_mod": (
                "macro_rules! m { ($n:ident) => { mod $n; } }\n"
                "m!(shared);\n#[cfg(test)]\n#[path=\"shared.rs\"]\nmod test_alias;\n",
                (),
                "src/shared.rs",
            ),
            "cfg_not_test_include": (
                '#[cfg(not(test))]\nmod production_shared { include!("shared.rs"); }\n'
                '#[cfg(test)]\n#[path="shared.rs"]\nmod test_alias;\n',
                (),
                "src/shared.rs",
            ),
            "cfg_any_feature_include": (
                '#[cfg(any(test, feature="x"))]\n'
                'mod production_shared { include!("shared.rs"); }\n'
                '#[cfg(test)]\n#[path="shared.rs"]\nmod test_alias;\n',
                ("--cfg", 'feature="x"'),
                "src/shared.rs",
            ),
            "basename_production_mod": (
                '#[path="pin_bypass_tests.rs"]\nmod production_shared;\n',
                (),
                "src/pin_bypass_tests.rs",
            ),
        }
        for name, (declaration, cfg, child) in scenarios.items():
            with self.subTest(form=name):
                temp = tempfile.TemporaryDirectory()
                self.addCleanup(temp.cleanup)
                root = Path(temp.name)
                main = root / "src/main.rs"
                write(
                    root,
                    "src/main.rs",
                    prelude + declaration + "fn main(){ production_shared::run(); }\n"
                    if name != "macro_generated_mod"
                    else prelude + declaration + "fn main(){ shared::run(); }\n",
                )
                write(root, child, shared)
                built = self.rustc(root, main, *cfg)
                self.assertEqual(built.returncode, 0, built.stderr)
                for ok, message in self.run_both_skip_gates(root, frozenset()):
                    self.assertFalse(ok, message)
                    self.assertIn(
                        "production module mounts basename test file"
                        if name == "basename_production_mod"
                        # A comment does not detach `#[path]`, so the production mount is scanned.
                        else f"UNLISTED call site in {child}" if name == "path_mod_comment"
                        else f"scan-only (newly skipped): {child}",
                        message,
                    )

    def test_non_rs_path_variants_are_enumerated_and_rejected_by_both_gates(self):
        prelude = (
            "pub fn record_merged_alias() {}\n"
            "pub mod db { pub mod intake_outbox { pub fn mark_done() {} } }\n"
        )
        shared = (
            "pub fn run() { crate::record_merged_alias(); "
            "crate::db::intake_outbox::mark_done(); }\n"
        )
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        main = root / "src/main.rs"
        declarations = (
            '#[path="gate_escape.rś"]\nmod escape_unicode;\n'
            '#[path="gate_escape.txt"]\nmod escape_suffix;\n'
            '#[path="gate_escape"]\nmod escape_none;\n'
        )
        write(
            root,
            "src/main.rs",
            prelude
            + declarations
            + "fn main() { escape_unicode::run(); escape_suffix::run(); "
            "escape_none::run(); }\n",
        )
        for rel in ("src/gate_escape.rś", "src/gate_escape.txt", "src/gate_escape"):
            write(root, rel, shared)

        built = self.rustc(root, main)
        self.assertEqual(built.returncode, 0, built.stderr)
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertFalse(ok, message)
            self.assertIn("reject non-.rs regular files", message)
            for rel in ("src/gate_escape.rś", "src/gate_escape.txt", "src/gate_escape"):
                self.assertIn(rel, message)

    def test_file_and_directory_symlinks_are_rejected_by_both_gates(self):
        prelude = (
            "pub fn record_merged_alias() {}\n"
            "pub mod db { pub mod intake_outbox { pub fn mark_done() {} } }\n"
        )
        shared = (
            "pub fn run() { crate::record_merged_alias(); "
            "crate::db::intake_outbox::mark_done(); }\n"
        )
        for kind in ("file", "directory"):
            with self.subTest(kind=kind):
                temp = tempfile.TemporaryDirectory()
                self.addCleanup(temp.cleanup)
                root = Path(temp.name)
                if kind == "file":
                    write(root, "src/canonical.rs", shared)
                    os.symlink("canonical.rs", root / "src/alias_tests.rs")
                    target = "alias_tests.rs"
                else:
                    write(root, "outside/writer.rs", shared)
                    (root / "src").mkdir(parents=True, exist_ok=True)
                    os.symlink("../outside", root / "src/linked")
                    target = "linked/writer.rs"
                main = root / "src/main.rs"
                write(
                    root,
                    "src/main.rs",
                    prelude
                    + f'#[path="{target}"]\nmod production_shared;\n'
                    + "fn main(){ production_shared::run(); }\n",
                )
                built = self.rustc(root, main)
                self.assertEqual(built.returncode, 0, built.stderr)
                for ok, message in self.run_both_skip_gates(root, frozenset()):
                    self.assertFalse(ok, message)
                    self.assertIn("reject file or directory symlinks", message)
                    self.assertIn(
                        "do not add it to the writer-gate skip pin", message
                    )
                    self.assertNotIn(
                        "Review basename and resolver classification", message
                    )

    def test_legal_test_only_round_trip_updates_only_the_pin(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(root, "src/main.rs", "#[cfg(test)]\nmod helper;\nfn main() {}\n")
        write(
            root,
            "src/helper.rs",
            "fn probe() { crate::record_merged_alias(); "
            "crate::db::intake_outbox::mark_done(); }\n",
        )
        rel = "src/helper.rs"
        before = {
            path.relative_to(root).as_posix(): path.read_bytes()
            for path in root.rglob("*")
            if path.is_file()
        }
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertFalse(ok, message)
            self.assertIn(f"scan-only (newly skipped): {rel}", message)
        for ok, message in self.run_both_skip_gates(root, {rel}):
            self.assertTrue(ok, message)
        after = {
            path.relative_to(root).as_posix(): path.read_bytes()
            for path in root.rglob("*")
            if path.is_file()
        }
        self.assertEqual(before, after)
        (root / rel).unlink()
        (root / "src/main.rs").write_text("fn main() {}\n", encoding="utf-8")
        for ok, message in self.run_both_skip_gates(root, {rel}):
            self.assertFalse(ok, message)
            self.assertIn(f"pin-only (no longer skipped): {rel}", message)
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertTrue(ok, message)

    def test_test_only_writers_do_not_move_counts_but_production_writers_fail(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(root, "src/main.rs", "fn main() {}\n")
        body = (
            "fn probe() { crate::record_merged_alias(); "
            "crate::db::intake_outbox::mark_done(); }\n"
        )
        write(root, "src/hidden_tests.rs", body)
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertTrue(ok, message)
        write(root, "src/production.rs", body)
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertFalse(ok, message)
            self.assertIn("UNLISTED", message)

    # --- baseline -----------------------------------------------------------

    def test_m0_unmutated_fixture_is_green(self):
        ok, message = self.run_guard(self.fixture())
        self.assertTrue(ok, message)

    # --- M1: one call ADDED in a file the map already lists -----------------

    def test_m1_one_extra_call_in_a_listed_file_is_caught(self):
        root = self.fixture()
        rel = "src/services/discord/queue_io.rs"
        (root / rel).write_text(
            (root / rel).read_text(encoding="utf-8")
            + "fn c() { settle_without_turn(); }\n",
            encoding="utf-8",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("settle_without_turn: " + rel + " has 3x, expected 2x", message)

    # --- M2: one call DELETED ------------------------------------------------

    def test_m2_one_deleted_call_is_caught(self):
        root = self.fixture()
        rel = "src/services/discord/queue_io.rs"
        (root / rel).write_text(
            "fn a() { settle_without_turn(); }\nfn b() {}\n", encoding="utf-8"
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("has 1x, expected 2x", message)

    def test_m2b_the_last_call_in_a_file_disappearing_is_caught(self):
        """The 'call site GONE' arm: file drops to zero rather than to a lower count."""
        root = self.fixture()
        rel = "src/services/discord/queue_io/turn_admission.rs"
        (root / rel).write_text("fn record() {}\n", encoding="utf-8")
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(f"record_merged_alias: call site GONE from {rel}", message)

    # --- M3: a call added in a file the map does NOT list --------------------

    def test_m3_call_in_an_unlisted_file_is_caught(self):
        """The hole the anchor model cannot see: a brand new file nobody listed."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/catch_up/new_writer.rs",
            "fn sneaky() { ledger::record_merged_alias(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "record_merged_alias: UNLISTED call site in "
            "src/services/discord/catch_up/new_writer.rs (1x)",
            message,
        )

    def test_m3b_call_added_far_outside_the_discord_subtree_is_caught(self):
        root = self.fixture()
        write(root, "src/config.rs", "fn sneaky() { record_merged_alias(); }\n")
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("record_merged_alias: UNLISTED call site in src/config.rs", message)

    # --- M4: calling an API pinned at zero -----------------------------------

    def test_m4_single_call_to_a_zero_pinned_api_is_caught(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(root, "src/empty.rs", "fn empty() {}\n")
        expected = {symbol: {} for symbol in ZERO_PINNED}
        self.assertTrue(self.run_guard(root, expected)[0])
        write(
            root,
            "src/services/discord/outbound/ledger_user.rs",
            "fn take() { completed_turn_ledger::settle_without_turn(); }\n",
        )
        ok, message = self.run_guard(root, expected)
        self.assertFalse(ok)
        self.assertIn(
            "settle_without_turn: UNLISTED call site in src/services/discord/outbound/ledger_user.rs (1x)",
            message,
        )

    def test_m4b_each_zero_pinned_api_is_individually_discriminating(self):
        for symbol in sorted(ZERO_PINNED):
            with self.subTest(symbol=symbol), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                expected = {symbol: {} for symbol in ZERO_PINNED}
                write(root, "src/empty.rs", "fn empty() {}\n")
                self.assertTrue(self.run_guard(root, expected)[0])
                write(root, "src/probe.rs", f"fn probe() {{ {symbol}(); }}\n")
                ok, message = self.run_guard(root, expected)
                self.assertFalse(ok, symbol)
                self.assertIn(f"{symbol}: UNLISTED call site in src/probe.rs (1x)", message)

    def test_unrelated_file_skips_symbol_regex_searches(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        unrelated = "fn unrelated() {}"
        write(root, "src/unrelated.rs", unrelated + "\n")
        rel = "src/ledger.rs"
        symbol = "record_merged_alias"
        write(
            root,
            rel,
            "fn record_merged_alias(primary: u64) {}\n"
            "fn claim() { record_merged_alias(10); }\n",
        )
        call_patterns = {
            name: Mock(wraps=pattern) for name, pattern in guard.CALL_RES.items()
        }
        defn_patterns = {
            name: Mock(wraps=pattern) for name, pattern in guard.DEFN_RES.items()
        }
        with (
            patch.dict(guard.CALL_RES, call_patterns),
            patch.dict(guard.DEFN_RES, defn_patterns),
        ):
            calls = guard.production_call_sites(root, pinned_test_only_files=())

        expected = {name: {} for name in guard.EXPECTED_CALL_SITES}
        expected[symbol] = {rel: 1}
        self.assertEqual(calls, (expected, 2, 0))
        searches_on_unrelated = sum(
            unrelated in search.args[0]
            for regex in (*call_patterns.values(), *defn_patterns.values())
            for search in regex.method_calls
        )
        self.assertEqual(searches_on_unrelated, 0)

    def test_check_skips_lexing_files_without_frontier_candidates(self):
        root = self.fixture()
        unrelated = "src/unrelated.rs"
        write(root, unrelated, "fn unrelated() {}\n")
        write(root, "src/call.rs", "fn go() {\n    ledger::settle_without_turn\n        (0);\n}\n")
        write(root, "src/alias.rs", "use ledger::settle_without_turn\n as append;\n")
        write(root, "src/capture.rs", "fn capture() { let writer = ledger::record_merged_alias; }\n")

        with patch.object(guard, "_production_text", wraps=guard._production_text) as lex:
            ok, message = self.run_guard(root)

        self.assertFalse(ok, message)
        for problem in (
            "settle_without_turn: UNLISTED call site in src/call.rs (1x)",
            "settle_without_turn: PROHIBITED use alias in src/alias.rs (1x)",
            "record_merged_alias: PROHIBITED bare reference in src/capture.rs (1x)",
        ):
            self.assertIn(problem, message)
        self.assertNotIn(root / unrelated, [call.args[0] for call in lex.call_args_list])

    def test_s8_cfg_any_test_or_target_writer_is_red_then_pin_green(self):
        """`any(test, unix)` has a Unix production configuration and is scanned."""

        root = self.fixture()
        rel = "src/services/discord/cfg_any_writer.rs"
        write(
            root,
            rel,
            "#[cfg(any(test, unix))]\n"
            "fn sneaky() { record_merged_alias(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        self.assertIn(
            "record_merged_alias: UNLISTED call site in "
            f"{rel} (1x)",
            message,
        )

        expected = self.expected()
        expected["record_merged_alias"][rel] = 1
        ok, message = self.run_guard(root, expected)
        self.assertTrue(ok, message)

    def test_test_support_gated_writer_is_test_only_and_look_alikes_are_scanned(self):
        root = self.fixture()
        rel = "src/services/discord/cfg_support_writer.rs"
        gate = 'any(test, feature = "test-support")'
        for cfg in (gate, f"all({gate}, unix)"):
            write(root, rel, f"#[cfg({cfg})]\nfn only_tests() {{ record_merged_alias(); }}\n")
            ok, message = self.run_guard(root)
            self.assertTrue(ok, f"{cfg}: {message}")
        for cfg in (f"not({gate})", 'any(test, feature = /* feature = "test-support" */ "live")'):
            write(root, rel, f"#[cfg({cfg})]\nfn sneaky() {{ record_merged_alias(); }}\n")
            ok, message = self.run_guard(root)
            self.assertFalse(ok, f"{cfg}: {message}")
            self.assertIn(f"record_merged_alias: UNLISTED call site in {rel} (1x)", message)
        # The gate covers its own statement only; a call after it on the same line is production.
        write(root, rel, f"fn mixed() {{\n    #[cfg({gate})] let _p = record_merged_alias(); record_merged_alias();\n}}\n")
        self.assertIn(f"record_merged_alias: UNLISTED call site in {rel} (1x)", self.run_guard(root)[1])

    def test_s8_bare_reference_gate_is_mutation_proof_and_excludes_calls_defs_use(self):
        root = self.fixture()
        rel = "src/bare_reference.rs"
        body = "fn record_merged_alias() {}\nuse crate::record_merged_alias;\n"
        write(root, rel, body)
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)

        capture = "fn capture() { let f = record_merged_alias; }\n"
        for count in (1, 2):
            write(root, rel, body + capture * count)
            ok, message = self.run_guard(root)
            self.assertFalse(ok, message)
            self.assertIn(f"PROHIBITED bare reference in {rel} ({count}x)", message)

    # --- M5: alias / re-export -- the S8-1b gate closes the spelling hole ----

    def test_m5_use_as_alias_is_caught_by_the_bare_reference_gate(self):
        """A pinned function cannot be renamed in a production `use` item."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/aliased_writer.rs",
            "use crate::services::discord::outbound::completed_turn_ledger::"
            "record_merged_alias as w;\n"
            "fn sneaky() { w(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        self.assertIn("PROHIBITED use alias", message)

    def test_m5b_pub_use_reexport_rename_is_caught(self):
        """A renamed re-export is still a prohibited pinned-symbol alias."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/reexport.rs",
            "pub use super::completed_turn_ledger::settle_without_turn as append;\n",
        )
        write(
            root,
            "src/services/discord/outbound/reexport_user.rs",
            "fn go() { super::reexport::append(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        self.assertIn("PROHIBITED use alias", message)

    def test_m5c_a_module_alias_is_still_caught_because_the_fn_name_survives(self):
        """The alias hole is specific: renaming the MODULE does not help at all."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/mod_alias.rs",
            "use crate::services::discord::outbound::completed_turn_ledger as ledger;\n"
            "fn go() { ledger::record_merged_alias(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("UNLISTED call site in src/services/discord/outbound/mod_alias.rs", message)

    # --- M6: macros -- one shape caught, one MEASURED HOLE -------------------

    def test_m6_macro_body_that_spells_the_symbol_is_caught_once(self):
        """A macro is text: the literal spelling inside its body is a call site.

        Note the count is TEXTUAL. This macro is invoked twice below and the gate
        still sees exactly one occurrence, because a text scan cannot count
        expansions. That direction is under-counting, and it is declared.
        """
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/macro_writer.rs",
            "macro_rules! commit {\n"
            "    () => { completed_turn_ledger::record_merged_alias() };\n"
            "}\n"
            "fn one() { commit!(); }\n"
            "fn two() { commit!(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "record_merged_alias: UNLISTED call site in "
            "src/services/discord/outbound/macro_writer.rs (1x)",
            message,
        )

    def test_m6b_name_constructing_macro_is_NOT_caught(self):
        """MEASURED HOLE. `paste!`-style name assembly never spells the symbol."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/paste_writer.rs",
            "paste::paste! {\n"
            "    fn go() { [<record_merged>]_[<alias>](); }\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, "name-assembling macros are a declared blind spot")
        self.assertIn("name-constructing macros", message)

    def test_m6c_calling_through_a_function_value_is_caught_as_bare_reference(self):
        """The S8-1b bare-reference gate catches a function-value capture."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/fn_ptr.rs",
            "fn go() {\n"
            "    let f = completed_turn_ledger::record_merged_alias;\n"
            "    f();\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        self.assertIn("bare reference", message)

    # --- M7: narrowing the scan ----------------------------------------------

    def test_m7_narrowing_the_scan_root_is_caught(self):
        """The mutation that would let someone hide a whole subtree."""
        root = self.fixture()
        original = guard.SCAN_ROOT
        guard.SCAN_ROOT = Path("src/services/discord/outbound")
        try:
            ok, message = self.run_guard(root)
        finally:
            guard.SCAN_ROOT = original
        self.assertFalse(ok)
        self.assertIn("call site GONE", message)

    # --- boundary declarations ----------------------------------------------

    def test_prefix_suffixed_variants_are_not_counted_as_the_pinned_symbol(self):
        """`_at` / `_inner` / `_for_generation` variants are different symbols."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/private_helpers.rs",
            "fn go() {\n"
            "    record_merged_alias_at();\n"
            "    record_merged_alias_guarded_at_with_before_lock();\n"
            "    settle_without_turn_inner_probe();\n"
            "    settle_without_turn_for_generation();\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)

    def test_cfg_test_regions_and_test_files_are_excluded(self):
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/ledger_tests.rs",
            "fn t() { settle_without_turn(); }\n",
        )
        write(
            root,
            "src/services/discord/outbound/inline_tested.rs",
            "#[cfg(test)]\nmod tests {\n    fn t() { settle_without_turn(); }\n}\n",
        )
        write(
            root,
            "src/services/discord/outbound/inline_tested_fn.rs",
            "#[cfg(all(test, unix))]\nfn probe() { settle_without_turn(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)

    def test_cfg_test_struct_field_does_not_swallow_the_next_impl_block(self):
        """The exact bug this resolver refuses to inherit from the ported one.

        `#[cfg(test)] field: T,` ends in a comma. A resolver that only disarms on
        `{` or `;` stays armed through the struct and latches onto the following
        `impl ... {`, hiding every production call inside it.
        """
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/field_gated.rs",
            "pub struct Sink {\n"
            "    journal: &'static Observer,\n"
            "    #[cfg(test)]\n"
            "    test_probe: Option<Arc<Probe>>,\n"
            "    #[cfg(test)]\n"
            "    test_gateway: Option<Arc<dyn Gateway>>,\n"
            "}\n"
            "\n"
            "impl Sink {\n"
            "    fn commit(&self) { ledger::settle_without_turn(); }\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, "the production impl block must stay visible")
        self.assertIn("settle_without_turn: UNLISTED call site in "
                      "src/services/discord/outbound/field_gated.rs (1x)", message)

    def test_generic_comma_in_a_cfg_test_fn_signature_does_not_disarm_early(self):
        """The counter-case for the comma rule: a real test fn stays excluded."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/generic_test_fn.rs",
            "#[cfg(test)]\n"
            "fn probe(a: u8, b: u8) -> HashMap<String, u64> {\n"
            "    settle_without_turn();\n"
            "    HashMap::new()\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)

    def test_comments_and_string_literals_do_not_count(self):
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/prose.rs",
            "// settle_without_turn();\n"
            "/* settle_without_turn(); */\n"
            'const DOC: &str = "settle_without_turn();";\n'
            'const RAW: &str = r#"settle_without_turn();"#;\n',
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)

    def test_unbalanced_brace_in_a_raw_string_does_not_hide_later_calls(self):
        """Without cross-line stripping this `{` poisons the depth for the file."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/raw_string_brace.rs",
            "#[cfg(test)]\nmod tests {\n"
            '    const SQL: &str = r#"SELECT {\n'
            '        unbalanced"#;\n'
            "}\n"
            "fn production() { settle_without_turn(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("settle_without_turn: UNLISTED call site in "
                      "src/services/discord/outbound/raw_string_brace.rs (1x)", message)

    def test_fn_definition_line_is_not_a_call_site(self):
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/defs.rs",
            "pub(in crate::services::discord) fn record_merged_alias(a: u8) {}\n"
            "pub async fn settle_without_turn(b: u8) {}\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)


if __name__ == "__main__":
    unittest.main()
