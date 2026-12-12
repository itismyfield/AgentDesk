"""Contract + discrimination tests for the durable frontier writer allowlist (#5071 T1 S7').

The tests below are split into two groups on purpose.

SOURCE CONTRACT (against the real tree) pins what the gate cannot check about
itself: the scan root, hand-verified classifier probes, and that CI actually
runs the gate.

DISCRIMINATION (against synthetic fixtures) answers the only question that makes
a green gate worth anything: WHAT BREAKS IT. Every mutation below is applied and
asserted on. The S8-1b bare-reference and `use .. as` gates close the old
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

ZERO_PINNED = {
    "write_confirmed_delivery",
    "write_proven_gone_equal_range_frontier",
    "upsert_lease",
    "clear_lease",
    "delete_record",
    "shadow_mirror_same_channel_frontier_with_body",
}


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
# Rows 1-4 are the shape that motivated this table. A `#[cfg(test)]` STRUCT
# FIELD in session_relay_sink.rs makes the resolver ported from
# check_inflight_blind_save_ratchet.py swallow the production impl block that
# follows it, which would report the first three of these as 0. Row 5 is the
# opposite direction: tmux.rs's only `write_confirmed_delivery(` really is
# inside `#[cfg(test)]`, so a classifier that stops excluding test regions
# turns that 0 into a 1. Row 7 covers both production and test callers,
# and row 9 pins the file where one spelling covers two functions.
MANUAL_CLASSIFICATION = [
    ("src/services/discord/session_relay_sink.rs", "commit_ordered_jsonl_range", 1, 1),
    # 2026-09-03: the root's inline tests moved to session_relay_sink/tests.rs, so the cfg(test)-blind counts equal the production counts here; delivery_record.rs and tmux.rs rows keep the blind/production divergence this test exists for.
    ("src/services/discord/session_relay_sink.rs", "record_delivered_content_fingerprint", 1, 1),
    ("src/services/discord/session_relay_sink.rs", "advance_watcher_confirmed_end", 1, 1),
    ("src/services/discord/session_relay_sink.rs", "finish_sink_delivery", 3, 3),
    ("src/services/discord/tmux.rs", "write_confirmed_delivery", 0, 1),
    ("src/services/discord/tmux.rs", "advance_watcher_confirmed_end", 1, 1),
    # T6 unrecorded dead-code sweep slice 1: 3 -> 2 production / 12 -> 11 blind.
    # The unwired `shadow_mirror_same_channel_frontier_with_body` entry point
    # (zero production and zero test callers) was deleted with its funnel call.
    # The nonce-provenance helper added one test call before keep-outbound removed two.
    ("src/services/discord/outbound/delivery_record.rs", "shadow_mirror_delivered_frontier", 2, 10),
    ("src/services/discord/outbound/delivery_record.rs", "append_completed_turn", 1, 1),
    ("src/services/discord/outbound/delivery_record.rs", "append_completed_episode", 2, 2),
    # #5071 T1 S7. Hand-verified: the recovery file's `#[cfg(test)] mod tests`
    # opens at the end of the file, and the ONE production spelling of the new
    # funnel entry point sits in `record_durable_frontier`. Both numbers pin the
    # replacement, so a raw writer sneaking back beside it moves neither.
    ("src/services/discord/recovery_engine/terminal_text_idempotency.rs",
     "record_recovery_terminal_delivery", 1, 1),
    ("src/services/discord/tmux_watcher/terminal_long_chunks.rs", "record_watcher_terminal_delivery", 2, 2),
    ("src/services/discord/turn_bridge/terminal_controller_cutover.rs", "record_long_chunk_terminal_delivery", 2, 2),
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
            "src/services/discord/outbound/delivery_record.rs",
            "pub fn write_delivered_frontier() {}\n"
            "pub fn upsert_lease() {}\n"
            "fn funnel() { shadow_mirror_delivered_frontier_inner(); }\n",
        )
        write(
            root,
            "src/services/discord/recovery_engine/terminal_text_idempotency.rs",
            "fn record() {\n"
            "    delivery_record::write_delivered_frontier();\n"
            "    completed_turn_ledger::append_completed_turn();\n"
            "}\n",
        )
        write(
            root,
            "src/services/discord/tmux_watcher/terminal_preflight.rs",
            "fn a() { advance_watcher_confirmed_end(); }\n"
            "fn b() { advance_watcher_confirmed_end(); }\n",
        )
        return root

    def expected(self, **overrides: dict[str, int]) -> dict[str, dict[str, int]]:
        base = {symbol: {} for symbol in guard.EXPECTED_CALL_SITES}
        base["write_delivered_frontier"] = {
            "src/services/discord/recovery_engine/terminal_text_idempotency.rs": 1
        }
        base["append_completed_turn"] = {
            "src/services/discord/recovery_engine/terminal_text_idempotency.rs": 1
        }
        base["shadow_mirror_delivered_frontier_inner"] = {
            "src/services/discord/outbound/delivery_record.rs": 1
        }
        base["advance_watcher_confirmed_end"] = {
            "src/services/discord/tmux_watcher/terminal_preflight.rs": 2
        }
        base.update(overrides)
        return base

    def run_guard(self, root: Path, expected=None) -> tuple[bool, str]:
        originals = (
            guard.EXPECTED_CALL_SITES,
            guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
            guard.EXPECTED_BARE_REFERENCES,
            guard.EXPECTED_PINNED_USE_ALIASES,
            guard.EXPECTED_DEFINITION_FILE_COUNTS,
        )
        guard.EXPECTED_CALL_SITES = expected if expected is not None else self.expected()
        # The fixture is intentionally tiny and pins only the call-site
        # mutations under test; each S8 gate gets its own dedicated fixtures
        # below. Keep unrelated real-tree pins out of this older helper.
        guard.EXPECTED_RAW_ATOMIC_MUTATIONS = {}
        guard.EXPECTED_BARE_REFERENCES = {}
        guard.EXPECTED_PINNED_USE_ALIASES = {}
        guard.EXPECTED_DEFINITION_FILE_COUNTS = {}
        try:
            return guard.check(root, pinned_test_only_files=frozenset())
        finally:
            (
                guard.EXPECTED_CALL_SITES,
                guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
                guard.EXPECTED_BARE_REFERENCES,
                guard.EXPECTED_PINNED_USE_ALIASES,
                guard.EXPECTED_DEFINITION_FILE_COUNTS,
            ) = originals

    def run_both_skip_gates(
        self, root: Path, pinned: frozenset[str] | set[str]
    ) -> tuple[tuple[bool, str], tuple[bool, str]]:
        originals = (
            guard.EXPECTED_CALL_SITES,
            guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
            guard.EXPECTED_BARE_REFERENCES,
            guard.EXPECTED_PINNED_USE_ALIASES,
            guard.EXPECTED_DEFINITION_FILE_COUNTS,
        )
        guard.EXPECTED_CALL_SITES = {
            symbol: {} for symbol in guard.EXPECTED_CALL_SITES
        }
        guard.EXPECTED_RAW_ATOMIC_MUTATIONS = {}
        guard.EXPECTED_BARE_REFERENCES = {}
        guard.EXPECTED_PINNED_USE_ALIASES = {}
        guard.EXPECTED_DEFINITION_FILE_COUNTS = {}
        try:
            durable = guard.check(root, pinned_test_only_files=pinned)
            intake = intake_guard.check(
                root, {}, pinned_test_only_files=pinned
            )
        finally:
            (
                guard.EXPECTED_CALL_SITES,
                guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
                guard.EXPECTED_BARE_REFERENCES,
                guard.EXPECTED_PINNED_USE_ALIASES,
                guard.EXPECTED_DEFINITION_FILE_COUNTS,
            ) = originals
        return durable, intake

    def run_extended_gate(
        self,
        root: Path,
        *,
        raw: dict[str, int] | None = None,
        bare: dict[str, dict[str, int]] | None = None,
        aliases: dict[str, dict[str, int]] | None = None,
        definitions: dict[str, dict[str, int]] | None = None,
        calls: dict[str, dict[str, int]] | None = None,
    ) -> tuple[bool, str]:
        """Run only the S8 pins against a small lexical fixture."""

        originals = (
            guard.EXPECTED_CALL_SITES,
            guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
            guard.EXPECTED_BARE_REFERENCES,
            guard.EXPECTED_PINNED_USE_ALIASES,
            guard.EXPECTED_DEFINITION_FILE_COUNTS,
        )
        guard.EXPECTED_CALL_SITES = self.expected() if calls is None else calls
        guard.EXPECTED_RAW_ATOMIC_MUTATIONS = raw or {}
        guard.EXPECTED_BARE_REFERENCES = bare or {}
        guard.EXPECTED_PINNED_USE_ALIASES = aliases or {}
        guard.EXPECTED_DEFINITION_FILE_COUNTS = definitions or {}
        try:
            return guard.check(root, pinned_test_only_files=frozenset())
        finally:
            (
                guard.EXPECTED_CALL_SITES,
                guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
                guard.EXPECTED_BARE_REFERENCES,
                guard.EXPECTED_PINNED_USE_ALIASES,
                guard.EXPECTED_DEFINITION_FILE_COUNTS,
            ) = originals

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
            "pub fn write_delivered_frontier() {}\n"
            "pub mod db { pub mod intake_outbox { pub fn mark_done() {} } }\n"
        )
        shared = (
            "pub fn run() { crate::write_delivered_frontier(); "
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
            "pub fn write_delivered_frontier() {}\n"
            "pub mod db { pub mod intake_outbox { pub fn mark_done() {} } }\n"
        )
        shared = (
            "pub fn run() { crate::write_delivered_frontier(); "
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
            "pub fn write_delivered_frontier() {}\n"
            "pub mod db { pub mod intake_outbox { pub fn mark_done() {} } }\n"
        )
        shared = (
            "pub fn run() { crate::write_delivered_frontier(); "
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
            "fn probe() { crate::write_delivered_frontier(); "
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
            "fn probe() { crate::write_delivered_frontier(); "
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
        rel = "src/services/discord/tmux_watcher/terminal_preflight.rs"
        (root / rel).write_text(
            (root / rel).read_text(encoding="utf-8")
            + "fn c() { advance_watcher_confirmed_end(); }\n",
            encoding="utf-8",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("advance_watcher_confirmed_end: " + rel + " has 3x, expected 2x", message)

    # --- M2: one call DELETED ------------------------------------------------

    def test_m2_one_deleted_call_is_caught(self):
        root = self.fixture()
        rel = "src/services/discord/tmux_watcher/terminal_preflight.rs"
        (root / rel).write_text(
            "fn a() { advance_watcher_confirmed_end(); }\nfn b() {}\n", encoding="utf-8"
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("has 1x, expected 2x", message)

    def test_m2b_the_last_call_in_a_file_disappearing_is_caught(self):
        """The 'call site GONE' arm: file drops to zero rather than to a lower count."""
        root = self.fixture()
        rel = "src/services/discord/recovery_engine/terminal_text_idempotency.rs"
        (root / rel).write_text("fn record() {}\n", encoding="utf-8")
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(f"write_delivered_frontier: call site GONE from {rel}", message)
        self.assertIn(f"append_completed_turn: call site GONE from {rel}", message)

    # --- M3: a call added in a file the map does NOT list --------------------

    def test_m3_call_in_an_unlisted_file_is_caught(self):
        """The hole the anchor model cannot see: a brand new file nobody listed."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/recovery_paths/controller_cutover.rs",
            "fn sneaky() { dr::write_delivered_frontier(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "write_delivered_frontier: UNLISTED call site in "
            "src/services/discord/recovery_paths/controller_cutover.rs (1x)",
            message,
        )

    def test_m3b_call_added_far_outside_the_discord_subtree_is_caught(self):
        root = self.fixture()
        write(root, "src/config.rs", "fn sneaky() { append_completed_turn(); }\n")
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("append_completed_turn: UNLISTED call site in src/config.rs", message)

    # --- M4: calling an API pinned at zero -----------------------------------

    def test_m4_single_call_to_a_zero_pinned_api_is_caught(self):
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/lease_user.rs",
            "fn take() { delivery_record::upsert_lease(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "upsert_lease: UNLISTED call site in src/services/discord/outbound/lease_user.rs (1x)",
            message,
        )

    def test_m4b_each_zero_pinned_api_is_individually_discriminating(self):
        """One assertion per zero-pinned symbol: none of the five is decorative."""
        for symbol in sorted(ZERO_PINNED):
            with self.subTest(symbol=symbol):
                root = self.fixture()
                write(root, "src/probe.rs", f"fn probe() {{ {symbol}(); }}\n")
                ok, message = self.run_guard(root)
                self.assertFalse(ok, symbol)
                self.assertIn(f"{symbol}: UNLISTED call site in src/probe.rs (1x)", message)

    def test_s8_new_unpinned_spellings_red_then_pin_green(self):
        """All five 1b spellings fail before their per-file pins are updated."""

        root = self.fixture()
        rel = "src/services/discord/turn_bridge/new_pinned_edges.rs"
        write(
            root,
            rel,
            "fn edges(coord: RelayCoord) {\n"
            "    dr::record_current_pinned_delivery();\n"
            "    dr::record_pinned_delivery_metadata();\n"
            "    dr::record_historical_pinned_delivery();\n"
            "    advance_tmux_relay_confirmed_end();\n"
            "    coord.reset_confirmed_frontier();\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        for symbol in (
            "record_current_pinned_delivery",
            "record_pinned_delivery_metadata",
            "record_historical_pinned_delivery",
            "advance_tmux_relay_confirmed_end",
            "TmuxRelayCoord::reset_confirmed_frontier",
        ):
            self.assertIn(symbol, message)

        expected = self.expected()
        expected.update(
            {
                "record_current_pinned_delivery": {rel: 1},
                "record_pinned_delivery_metadata": {rel: 1},
                "record_historical_pinned_delivery": {rel: 1},
                "advance_tmux_relay_confirmed_end": {rel: 1},
                "TmuxRelayCoord::reset_confirmed_frontier": {rel: 1},
            }
        )
        ok, message = self.run_guard(root, expected)
        self.assertTrue(ok, message)

    def test_unrelated_file_skips_symbol_regex_searches(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        unrelated = "fn unrelated() {}"
        write(root, "src/unrelated.rs", unrelated + "\n")
        rel = "src/frontier.rs"
        symbol = "TmuxRelayCoord::reset_confirmed_frontier"
        write(
            root,
            rel,
            "impl TmuxRelayCoord {\n"
            "    fn reset_confirmed_frontier(&self, expected: u64, new: u64) {}\n"
            "    fn reset(&self) { self.reset_confirmed_frontier(10, 0); }\n"
            "}\n",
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
            definitions = guard.production_definition_file_counts(
                root, pinned_test_only_files=()
            )

        expected = {name: {} for name in guard.EXPECTED_CALL_SITES}
        expected[symbol] = {rel: 1}
        self.assertEqual(calls, (expected, 2, 0))
        self.assertEqual(definitions, expected)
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
        write(
            root,
            "src/reset.rs",
            "fn reset() {\n"
            "    coord\n        .reset_confirmed_frontier_with_generation\n"
            "        (0, 1, None);\n}\n",
        )
        write(root, "src/alias.rs", "use ledger::upsert_lease\n as lease;\n")
        write(root, "src/capture.rs", "fn capture() { let writer = ledger::clear_lease; }\n")
        write(
            root,
            "src/atomic.rs",
            "fn raw() {\n    coord\n        .confirmed_end_offset\n        .store(3, order);\n}\n",
        )

        with patch.object(guard, "_production_text", wraps=guard._production_text) as lex:
            ok, message = self.run_guard(root)

        self.assertFalse(ok, message)
        self.assertIn(
            "reset_confirmed_frontier_with_generation: UNLISTED call site in src/reset.rs (1x)",
            message,
        )
        self.assertIn("src/reset.rs: reset requires the captured generation argument", message)
        self.assertIn("upsert_lease: PROHIBITED use alias in src/alias.rs (1x)", message)
        self.assertIn("clear_lease: UNLISTED bare reference in src/capture.rs (1x)", message)
        self.assertIn(
            "raw confirmed_end_offset atomic mutations: UNLISTED mutation in src/atomic.rs (1x)",
            message,
        )
        self.assertNotIn(root / unrelated, [call.args[0] for call in lex.call_args_list])

    def test_s8_ufcs_method_writer_is_red_then_pin_green(self):
        """UFCS is a method call, not a bare function-value reference."""

        root = self.fixture()
        rel = "src/services/discord/ufcs_writer.rs"
        write(
            root,
            rel,
            "fn edges(coord: TmuxRelayCoord) {\n"
            "    TmuxRelayCoord::reset_confirmed_frontier(coord, 10, 0);\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        self.assertIn(
            "TmuxRelayCoord::reset_confirmed_frontier: UNLISTED call site in "
            f"{rel} (1x)",
            message,
        )

        expected = self.expected()
        expected["TmuxRelayCoord::reset_confirmed_frontier"] = {rel: 1}
        ok, message = self.run_guard(root, expected)
        self.assertTrue(ok, message)

    def test_s8_self_ufcs_method_writer_inside_impl_is_red_then_pin_green(self):
        """Natural impl-local UFCS forms resolve to the pinned receiver type."""

        rel = "src/services/discord/impl_ufcs_writer.rs"
        for receiver_type in (
            "Self",
            "<Self>",
            "<crate::services::discord::TmuxRelayCoord>",
        ):
            with self.subTest(receiver_type=receiver_type):
                root = self.fixture()
                write(
                    root,
                    rel,
                    "struct TmuxRelayCoord;\n"
                    "impl TmuxRelayCoord {\n"
                    "    fn reset_confirmed_frontier(&self, _end: u64, _generation: u64) {}\n"
                    "    fn extra_writer(&self) {\n"
                    f"        {receiver_type}::reset_confirmed_frontier(self, 10, 0);\n"
                    "    }\n"
                    "}\n",
                )
                ok, message = self.run_guard(root)
                self.assertFalse(ok, message)
                self.assertIn(
                    "TmuxRelayCoord::reset_confirmed_frontier: UNLISTED call site in "
                    f"{rel} (1x)",
                    message,
                )

                expected = self.expected()
                expected["TmuxRelayCoord::reset_confirmed_frontier"] = {rel: 1}
                ok, message = self.run_guard(root, expected)
                self.assertTrue(ok, message)

    def test_s8_raw_atomic_gate_is_cross_line_and_mutation_proof(self):
        root = self.fixture()
        rel = "src/raw_atomic.rs"
        body = (
            "fn advance(coord: RelayCoord) {\n"
            "    coord\n"
            "        .confirmed_end_offset\n"
            "        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);\n"
            "}\n"
            "#[cfg(test)]\n"
            "fn test_only(coord: RelayCoord) {\n"
            "    coord\n"
            "        .confirmed_end_offset\n"
            "        .store(2, Ordering::Release);\n"
            "}\n"
        )
        write(root, rel, body)
        expected = {rel: 1}
        ok, message = self.run_extended_gate(root, raw=expected)
        self.assertTrue(ok, message)

        write(
            root,
            rel,
            body.replace(
                "}\n#[cfg(test)]",
                "    coord.confirmed_end_offset.store(3, Ordering::Release);\n}\n#[cfg(test)]",
                1,
            ),
        )
        ok, message = self.run_extended_gate(root, raw=expected)
        self.assertFalse(ok, message)
        self.assertIn("raw confirmed_end_offset atomic mutations", message)

        ok, message = self.run_extended_gate(root, raw={rel: 2})
        self.assertTrue(ok, message)
        actual = guard.production_raw_atomic_mutations(
            root, pinned_test_only_files=frozenset()
        )
        self.assertEqual(actual, {rel: 2})

    def test_s8_compare_exchange_weak_raw_writer_is_red_then_pin_green(self):
        """The weak CAS spelling is part of the complete atomic mutator class."""

        root = self.fixture()
        rel = "src/raw_atomic_weak.rs"
        write(
            root,
            rel,
            "fn advance(coord: RelayCoord) {\n"
            "    coord.confirmed_end_offset.compare_exchange_weak(\n"
            "        0, 1, Ordering::AcqRel, Ordering::Acquire\n"
            "    );\n"
            "}\n",
        )
        ok, message = self.run_extended_gate(root)
        self.assertFalse(ok, message)
        self.assertIn("raw confirmed_end_offset atomic mutations", message)

        ok, message = self.run_extended_gate(root, raw={rel: 1})
        self.assertTrue(ok, message)

    def test_s8_cfg_any_test_or_target_writer_is_red_then_pin_green(self):
        """`any(test, unix)` has a Unix production configuration and is scanned."""

        root = self.fixture()
        rel = "src/services/discord/cfg_any_writer.rs"
        write(
            root,
            rel,
            "#[cfg(any(test, unix))]\n"
            "fn sneaky() { write_delivered_frontier(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        self.assertIn(
            "write_delivered_frontier: UNLISTED call site in "
            f"{rel} (1x)",
            message,
        )

        expected = self.expected()
        expected["write_delivered_frontier"][rel] = 1
        ok, message = self.run_guard(root, expected)
        self.assertTrue(ok, message)

    def test_test_support_gated_writer_is_test_only_and_look_alikes_are_scanned(self):
        root = self.fixture()
        rel = "src/services/discord/cfg_support_writer.rs"
        gate = 'any(test, feature = "test-support")'
        for cfg in (gate, f"all({gate}, unix)"):
            write(root, rel, f"#[cfg({cfg})]\nfn only_tests() {{ write_delivered_frontier(); }}\n")
            ok, message = self.run_guard(root)
            self.assertTrue(ok, f"{cfg}: {message}")
        for cfg in (f"not({gate})", 'any(test, feature = /* feature = "test-support" */ "live")'):
            write(root, rel, f"#[cfg({cfg})]\nfn sneaky() {{ write_delivered_frontier(); }}\n")
            ok, message = self.run_guard(root)
            self.assertFalse(ok, f"{cfg}: {message}")
            self.assertIn(f"write_delivered_frontier: UNLISTED call site in {rel} (1x)", message)
        # The gate covers its own statement only; a call after it on the same line is production.
        write(root, rel, f"fn mixed() {{\n    #[cfg({gate})] let _p = write_delivered_frontier(); write_delivered_frontier();\n}}\n")
        self.assertIn(f"write_delivered_frontier: UNLISTED call site in {rel} (1x)", self.run_guard(root)[1])

    def test_s8_bare_reference_gate_is_mutation_proof_and_excludes_calls_defs_use(self):
        root = self.fixture()
        rel = "src/bare_reference.rs"
        write(
            root,
            rel,
            "fn record_historical_pinned_delivery() {}\n"
            "fn capture() { let f = record_historical_pinned_delivery; }\n"
            "use crate::record_historical_pinned_delivery;\n",
        )
        expected = {"record_historical_pinned_delivery": {rel: 1}}
        ok, message = self.run_extended_gate(root, bare=expected)
        self.assertTrue(ok, message)

        write(
            root,
            rel,
            (root / rel).read_text(encoding="utf-8")
            + "fn capture_again() { let g = record_historical_pinned_delivery; }\n",
        )
        ok, message = self.run_extended_gate(root, bare=expected)
        self.assertFalse(ok, message)
        self.assertIn("bare reference", message)
        ok, message = self.run_extended_gate(
            root,
            bare={"record_historical_pinned_delivery": {rel: 2}},
        )
        self.assertTrue(ok, message)

    def test_s8_definition_collision_requires_machine_map_then_pin_green(self):
        root = self.fixture()
        left = "src/leaf.rs"
        right = "src/wrapper.rs"
        write(root, left, "fn record_watcher_terminal_delivery() {}\n")
        write(root, right, "fn record_watcher_terminal_delivery() {}\n")
        ok, message = self.run_extended_gate(root)
        self.assertFalse(ok, message)
        self.assertIn("EXPECTED_DEFINITION_FILE_COUNTS", message)

        expected = {"record_watcher_terminal_delivery": {left: 1, right: 1}}
        ok, message = self.run_extended_gate(root, definitions=expected)
        self.assertTrue(ok, message)

    # --- M5: alias / re-export -- the S8-1b gate closes the spelling hole ----

    def test_m5_use_as_alias_is_caught_by_the_bare_reference_gate(self):
        """A pinned function cannot be renamed in a production `use` item."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/aliased_writer.rs",
            "use crate::services::discord::outbound::delivery_record::"
            "write_delivered_frontier as w;\n"
            "fn sneaky() { w(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, message)
        self.assertIn("PROHIBITED use alias", message)
        self.assertIn("EXPECTED_PINNED_USE_ALIASES", SCRIPT.read_text(encoding="utf-8"))

    def test_m5b_pub_use_reexport_rename_is_caught(self):
        """A renamed re-export is still a prohibited pinned-symbol alias."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/reexport.rs",
            "pub use super::delivery_record::upsert_lease as take_lease;\n",
        )
        write(
            root,
            "src/services/discord/outbound/reexport_user.rs",
            "fn go() { super::reexport::take_lease(); }\n",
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
            "use crate::services::discord::outbound::delivery_record as dr;\n"
            "fn go() { dr::write_delivered_frontier(); }\n",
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
            "    () => { delivery_record::write_delivered_frontier() };\n"
            "}\n"
            "fn one() { commit!(); }\n"
            "fn two() { commit!(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn(
            "write_delivered_frontier: UNLISTED call site in "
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
            "    fn go() { [<write_delivered>]_[<frontier>](); }\n"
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
            "    let f = delivery_record::write_delivered_frontier;\n"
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
            "    write_delivered_frontier_at();\n"
            "    write_delivered_frontier_guarded_at_with_before_lock();\n"
            "    shadow_mirror_delivered_frontier_inner_probe();\n"
            "    record_delivered_content_fingerprint_for_generation();\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)

    def test_cfg_test_regions_and_test_files_are_excluded(self):
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/delivery_record_tests.rs",
            "fn t() { upsert_lease(); }\n",
        )
        write(
            root,
            "src/services/discord/outbound/inline_tested.rs",
            "#[cfg(test)]\nmod tests {\n    fn t() { upsert_lease(); }\n}\n",
        )
        write(
            root,
            "src/services/discord/outbound/inline_tested_fn.rs",
            "#[cfg(all(test, unix))]\nfn probe() { clear_lease(); }\n",
        )
        originals = (
            guard.EXPECTED_CALL_SITES,
            guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
            guard.EXPECTED_BARE_REFERENCES,
            guard.EXPECTED_PINNED_USE_ALIASES,
            guard.EXPECTED_DEFINITION_FILE_COUNTS,
        )
        guard.EXPECTED_CALL_SITES = self.expected()
        guard.EXPECTED_RAW_ATOMIC_MUTATIONS = {}
        guard.EXPECTED_BARE_REFERENCES = {}
        guard.EXPECTED_PINNED_USE_ALIASES = {}
        guard.EXPECTED_DEFINITION_FILE_COUNTS = {}
        try:
            ok, message = guard.check(
                root,
                pinned_test_only_files=frozenset(),
            )
        finally:
            (
                guard.EXPECTED_CALL_SITES,
                guard.EXPECTED_RAW_ATOMIC_MUTATIONS,
                guard.EXPECTED_BARE_REFERENCES,
                guard.EXPECTED_PINNED_USE_ALIASES,
                guard.EXPECTED_DEFINITION_FILE_COUNTS,
            ) = originals
        self.assertTrue(ok, message)

    def test_cfg_test_struct_field_does_not_swallow_the_next_impl_block(self):
        """The exact bug this resolver refuses to inherit from the ported one.

        `#[cfg(test)] field: T,` ends in a comma. A resolver that only disarms on
        `{` or `;` stays armed through the struct and latches onto the following
        `impl ... {`, hiding every production call inside it. Measured on this
        tree, that misclassifies three real call sites in session_relay_sink.rs.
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
            "    fn commit(&self) { dr::upsert_lease(); }\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok, "the production impl block must stay visible")
        self.assertIn("upsert_lease: UNLISTED call site in "
                      "src/services/discord/outbound/field_gated.rs (1x)", message)

    def test_generic_comma_in_a_cfg_test_fn_signature_does_not_disarm_early(self):
        """The counter-case for the comma rule: a real test fn stays excluded."""
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/generic_test_fn.rs",
            "#[cfg(test)]\n"
            "fn probe(a: u8, b: u8) -> HashMap<String, u64> {\n"
            "    upsert_lease();\n"
            "    HashMap::new()\n"
            "}\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)

    def test_comments_and_string_literals_do_not_count(self):
        """Declared boundary; this is where the gate differs from the model gate.

        `check_delivery_journal_raw_writer.py` strips only the `//` suffix, so a
        symbol inside a string or a `/* */` block makes it go red. This one runs
        the cross-line stripper first, so neither does.
        """
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/prose.rs",
            "// upsert_lease();\n"
            "/* upsert_lease(); */\n"
            'const DOC: &str = "upsert_lease();";\n'
            'const RAW: &str = r#"upsert_lease();"#;\n',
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
            "fn production() { delete_record(); }\n",
        )
        ok, message = self.run_guard(root)
        self.assertFalse(ok)
        self.assertIn("delete_record: UNLISTED call site in "
                      "src/services/discord/outbound/raw_string_brace.rs (1x)", message)

    def test_fn_definition_line_is_not_a_call_site(self):
        root = self.fixture()
        write(
            root,
            "src/services/discord/outbound/defs.rs",
            "pub(in crate::services::discord) fn clear_lease(a: u8) {}\n"
            "pub async fn delete_record(b: u8) {}\n",
        )
        ok, message = self.run_guard(root)
        self.assertTrue(ok, message)


    def frontier_fixture(self):
        root = self.fixture()
        upper = "src/services/discord/relay_health/frontier.rs"
        lower = "src/services/discord/health/relay_state.rs"
        write(root, upper, """
impl TmuxRelayCoord {
    fn advance_untyped_frontier(&self, end: u64, generation: Option<i64>) {
        state.advance_untyped_frontier(end, generation,
            &self.confirmed_end_offset, &self.confirmed_end_generation_mtime_ns,
            before_generation);
    }
    fn reset_confirmed_frontier_with_generation(&self, expected: u64,
        new: u64, generation: Option<i64>) {
        state.reset_confirmed_frontier_with_generation(expected, new, generation,
            &self.confirmed_end_offset, &self.confirmed_end_generation_mtime_ns,
            before_generation);
    }
}
""")
        write(root, lower, """
impl FrontierResetState {
    fn advance_untyped_frontier(&mut self) {
        confirmed_end_offset.compare_exchange(old, end, success, failure);
    }
    fn reset_confirmed_frontier_with_generation(&mut self) {
        confirmed_end_offset.store(new, ordering);
    }
}
""")
        calls = self.expected()
        definitions = {}
        for method in ("advance_untyped_frontier", "reset_confirmed_frontier_with_generation"):
            symbol = "TmuxRelayCoord::" + method
            calls[symbol] = {upper: 1}
            definitions[symbol] = {upper: 1, lower: 1}
        return root, upper, lower, dict(calls=calls, definitions=definitions, raw={lower: 2})

    def test_frontier_delegate_receiver_and_canonical_ufcs_green(self):
        for receiver in ("state.", "FrontierResetState::", "<crate::runtime::FrontierResetState>::"):
            with self.subTest(receiver=receiver):
                root, upper, lower, pins = self.frontier_fixture()
                path = root / upper
                if receiver != "state.":
                    path.write_text(path.read_text().replace("state.", receiver).replace(
                        "frontier(end,", "frontier(&mut state, end,"
                    ).replace("generation(expected,", "generation(&mut state, expected,"))
                ok, message = self.run_extended_gate(root, **pins)
                self.assertTrue(ok, message)

    def test_frontier_delegate_generation_and_atomic_positions_are_red(self):
        changes = (
            ("end, generation,", "end, None,"),
            ("new, generation,", "new, None,"),
            ("new, generation,", "new,"),
            ("end, generation,", "end, Some(7),"),
            ("new, generation,", "new, before_generation,"),
            ("&self.confirmed_end_offset", "&other.confirmed_end_offset"),
            ("&self.confirmed_end_generation_mtime_ns", "&self.other_generation"),
            ("&self.confirmed_end_offset, &self.confirmed_end_generation_mtime_ns",
             "&self.confirmed_end_generation_mtime_ns, &self.confirmed_end_offset"),
            ("before_generation);", "generation);"),
            ("state.", "other_state."),
        )
        for receiver in ("state.", "FrontierResetState::"):
            for old, new in changes:
                with self.subTest(receiver=receiver, old=old, new=new):
                    root, upper, lower, pins = self.frontier_fixture()
                    path = root / upper
                    source = path.read_text()
                    self.assertIn(old, source)
                    if receiver != "state.":
                        source = source.replace("state.", receiver).replace(
                            "frontier(end,", "frontier(&mut state, end,"
                        ).replace("generation(expected,", "generation(&mut state, expected,")
                        if old == "state.":
                            old, new = "&mut state", "&mut other_state"
                    source = source.replace(old, new)
                    path.write_text(source)
                    ok, message = self.run_extended_gate(root, **pins)
                    self.assertFalse(ok, message)
                    self.assertIn("delegate must forward", message)

    def test_frontier_extra_definition_raw_mutation_and_call_are_red(self):
        additions = (
            ("lower", "fn advance_untyped_frontier() {}", "definition"),
            ("other", "fn advance_untyped_frontier() {}", "definition"),
            ("lower", "fn extra() { confirmed_end_offset.store(0, ordering); }", "atomic"),
            ("other", "fn extra() { state.advance_untyped_frontier(0, None); }", "UNLISTED"),
        )
        for target, addition, diagnostic in additions:
            with self.subTest(target=target, addition=addition):
                root, upper, lower, pins = self.frontier_fixture()
                path = root / (lower if target == "lower" else "src/extra.rs")
                write(root, str(path.relative_to(root)), (path.read_text() if path.exists() else "") + addition)
                ok, message = self.run_extended_gate(root, **pins)
                self.assertFalse(ok, message)
                self.assertIn(diagnostic, message)
        root, upper, lower, pins = self.frontier_fixture()
        path = root / lower
        path.write_text(path.read_text().replace("confirmed_end_offset.store(new, ordering);", ""))
        ok, message = self.run_extended_gate(root, **pins)
        self.assertFalse(ok, message)
        self.assertIn("atomic", message)

    def test_frontier_canonical_bare_references_and_aliases_are_red(self):
        for statement in (
            "let writer = FrontierResetState::reset_confirmed_frontier_with_generation;",
            "use crate::FrontierResetState::advance_untyped_frontier as writer;",
        ):
            with self.subTest(statement=statement):
                root, upper, lower, pins = self.frontier_fixture()
                write(root, "src/extra.rs", "fn extra() { " + statement + " }")
                ok, message = self.run_extended_gate(root, **pins)
                self.assertFalse(ok, message)

    def test_frontier_external_advance_arity_remains_exact(self):
        for call, valid in (
            ("coord.advance_untyped_frontier(end, generation)", True),
            ("coord.advance_untyped_frontier(end, None)", True),
            ("TmuxRelayCoord::advance_untyped_frontier(coord, end, generation)", True),
            ("Self::advance_untyped_frontier(coord, end, None)", True),
            ("coord.advance_untyped_frontier(end)", False),
            ("coord.advance_untyped_frontier(end, generation, offset, atomic, before_generation)", False),
            ("FrontierResetState::advance_untyped_frontier(&mut state, end, generation, offset, atomic, before_generation)", False),
        ):
            with self.subTest(call=call):
                root = self.fixture()
                path = "src/external.rs"
                write(root, path, "fn external() { " + call + "; }")
                calls = self.expected()
                calls["TmuxRelayCoord::advance_untyped_frontier"] = {path: 1}
                ok, message = self.run_guard(root, calls)
                self.assertEqual(ok, valid, message)

    def test_frontier_external_generation_arity_remains_exact(self):
        for call, valid in (
            ("coord.reset_confirmed_frontier_with_generation(old, new, generation)", True),
            ("TmuxRelayCoord::reset_confirmed_frontier_with_generation(coord, old, new, generation)", True),
            ("Self::reset_confirmed_frontier_with_generation(coord, old, new, generation)", True),
            ("coord.reset_confirmed_frontier_with_generation(old, new, None)", False),
            ("coord.reset_confirmed_frontier_with_generation(old, new)", False),
            ("TmuxRelayCoord::reset_confirmed_frontier_with_generation(coord, old, new, None)", False),
            ("FrontierResetState::reset_confirmed_frontier_with_generation(&mut state, old, new, generation, offset, atomic, before_generation)", False),
        ):
            with self.subTest(call=call):
                root = self.fixture()
                path = "src/external.rs"
                write(root, path, "fn external() { " + call + "; }")
                calls = self.expected()
                calls["TmuxRelayCoord::reset_confirmed_frontier_with_generation"] = {path: 1}
                ok, message = self.run_guard(root, calls)
                self.assertEqual(ok, valid, message)

if __name__ == "__main__":
    unittest.main()
