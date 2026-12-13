"""Discrimination tests for the TUI O writer census gate.

Each negative applies one realistic regression to a synthetic tree whose maps
match it, and asserts the specific failure reason, so a green run means the
gate still sees that regression.
"""

from __future__ import annotations

import importlib.util
import json
import re
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_tui_o_writer_census.py"
SPEC = importlib.util.spec_from_file_location("tui_o_writer_census", SCRIPT)
census = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(census)

SEND = 'send_channel_message(ch, "body")'
CUT_FILE = f"""pub fn deliver(ch: u64) {{
    cutover::claim_then_send(Some(claim), || {SEND});
}}
"""
EVID_FILE = """pub fn read_receipt() -> bool { lookup_receipt() }
"""
CUTOVER_FILE = """pub const O_TUI_WRITER: bool = false;
pub fn o_owns_tui_output(kind: Kind) -> bool { O_TUI_WRITER && kind.is_tui() }
pub fn admit_codex_first() {
    token.with_live_admission(|| {
        test_override::with_channels(|boot| boot.output_candidate(ch).admit_first(ch, read_seq))
    })
}
"""
TURN_START_FILE = """pub async fn log_session_strategy_diagnostic() {
    tokio::task::spawn_blocking(probe);
}
"""
INTAKE_FILE = """pub async fn handle_text_message() {
    log_session_strategy_diagnostic().await;
    let first_admission = cutover::admit_codex_first(ch, provider, session);
    tokio::task::spawn_blocking(move || {
        let mut first_admission = first_admission;
        provider_dispatch::execute(turn);
    });
    spawn_turn_bridge(turn);
}
"""
TURN_START = "src/services/discord/router/turn_start.rs"
INTAKE = "src/services/discord/router/message_handler/intake_turn.rs"
ORIGINAL_INGRESS = "src/services/discord/queue_io/input_owner/ingress.rs"
MAPS = {
    "EXPECTED_PRIMITIVES": {"sink.rs": {"send_channel_message*": 1}},
    "CENSUS": {"sink.rs": ("W20", "CUT_D")},
    "EXPECTED_GATES": {
        "src/services/discord/sink.rs": ("deliver:claim",),
    },
    "R_EVID": ("src/services/discord/outbound/delivery_record.rs",),
    "RAW_CLAIM_SITES": {},
    "TURN_MARK_SITES": census.TURN_MARK_SITES,
    "TURN_ADMISSION_ORDER": census.TURN_ADMISSION_ORDER,
}


class CensusGateTests(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.write("src/services/discord/sink.rs", CUT_FILE)
        self.write("src/services/discord/outbound/delivery_record.rs", EVID_FILE)
        self.write("src/services/tui_o/cutover.rs", CUTOVER_FILE)
        self.write(TURN_START, TURN_START_FILE)
        self.write(INTAKE, INTAKE_FILE)
        self.write(ORIGINAL_INGRESS, "fn admit_raw() { original.admit_first(handle); }\n")
        self.maps = {key: _copy(value) for key, value in MAPS.items()}

    def write(self, rel: str, text: str) -> None:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def run_gate(self) -> tuple[bool, str]:
        # Synthetic pin trees omit the manifest, which has its own parser fixtures.
        with mock.patch.multiple(census, **self.maps), mock.patch.object(
            census, "body_probe_snapshot", return_value={"error": None}
        ):
            return census.check(self.root, pinned_test_only_files=[])

    def assert_fails_with(self, reason: str) -> None:
        ok, message = self.run_gate()
        self.assertFalse(ok, message)
        self.assertIn(reason, message)

    def test_matching_fixture_passes(self) -> None:
        ok, message = self.run_gate()
        self.assertTrue(ok, message)

    def test_measure_analyzes_nested_gates_and_raw_reexport_once(self) -> None:
        rel = "src/services/discord/sink.rs"
        self.write(rel, f"""pub use cutover::o_owns_tui_output_for_channel;
pub fn deliver(ch: u64) {{
    cutover::peek_o_owns_tui_output_for_channel(ch, None);
    fn nested(ch: u64) {{
        candidate.claim(ch);
    }}
    cutover::claim_then_send(Some(claim), || {SEND});
    cutover::o_owns_tui_output_for_channel(ch, None);
}}
""")
        text = census._load_classifier()._production_text(self.root / rel)
        with mock.patch.object(census, "_fn_bodies", wraps=census._fn_bodies) as analyze:
            _, gates, _, raw, _, _ = census.measure(self.root, pinned_test_only_files=[])

        self.assertEqual(gates[rel], ["deliver:peek", "nested:claim", "deliver:claim", "deliver:claim"])
        self.assertEqual(raw[rel], ["<module>", "nested", "deliver"])
        self.assertEqual(analyze.call_args_list.count(mock.call(text)), 1)

    def test_added_send_fails(self) -> None:
        self.write("src/services/discord/sink.rs", CUT_FILE + "fn more() { edit_channel_message(1); }\n")
        self.assert_fails_with("primitive edit_channel_message*: sink.rs has 1x, expected 0x")

    def test_send_in_new_file_needs_a_census_row(self) -> None:
        self.write("src/services/discord/new_path.rs", "fn f() { ctx.say(\"hi\"); }\n")
        self.maps["EXPECTED_PRIMITIVES"]["new_path.rs"] = {".say": 1}
        self.assert_fails_with("census: new_path.rs sends but has no CENSUS row")

    def test_removing_the_gate_from_a_cut_file_fails_even_with_updated_counts(self) -> None:
        self.write("src/services/discord/sink.rs", CUT_FILE.replace(
            f"cutover::claim_then_send(Some(claim), || {SEND})", SEND
        ))
        self.maps["EXPECTED_GATES"] = {}
        self.assert_fails_with("census: CUT_D row W20 has no claim gate in src/services/discord/sink.rs")

    def test_a_body_gate_swapped_for_a_peek_fails_with_or_without_updated_counts(self) -> None:
        self.write("src/services/discord/sink.rs", CUT_FILE.replace(
            f"cutover::claim_then_send(Some(claim), || {SEND})",
            f"if cutover::peek_o_owns_tui_output_for_tmux_session(&s) {{ return; }} {SEND}",
        ))
        self.assert_fails_with(
            "gate sites: src/services/discord/sink.rs has ['deliver:peek'], expected ['deliver:claim']"
        )
        self.maps["EXPECTED_GATES"]["src/services/discord/sink.rs"] = ("deliver:peek",)
        self.assert_fails_with("census: CUT_D row W20 has no claim gate in src/services/discord/sink.rs")

    def test_a_peek_turned_into_a_claim_fails_the_pins(self) -> None:
        self.write("src/services/discord/sink.rs", CUT_FILE + "fn probe() -> bool { peek_o_owns_tui_output_for_channel(k, None) }\n")
        self.maps["EXPECTED_GATES"]["src/services/discord/sink.rs"] = ("deliver:claim", "probe:peek")
        ok, message = self.run_gate()
        self.assertTrue(ok, message)
        self.write("src/services/discord/sink.rs", CUT_FILE + "fn probe() -> bool { o_owns_tui_output_for_channel(k, None) }\n")
        self.assert_fails_with("has ['deliver:claim', 'probe:claim'], expected ['deliver:claim', 'probe:peek']")

    def test_quiet_and_scoped_peeks_keep_the_same_gate_pin(self) -> None:
        self.maps["EXPECTED_GATES"]["src/services/discord/sink.rs"] = ("deliver:claim", "probe:peek")
        for peek in (
            "peek_o_owns_tui_output_for_channel_quiet(k, None)",
            "claim.peek_o_owns_tui_output_for_channel()",
        ):
            with self.subTest(peek=peek):
                self.write("src/services/discord/sink.rs", CUT_FILE + f"fn probe() -> bool {{ {peek} }}\n")
                ok, message = self.run_gate()
                self.assertTrue(ok, message)
        self.write("src/services/discord/sink.rs", CUT_FILE + "fn probe() -> bool { false }\n")
        self.assert_fails_with("has ['deliver:claim'], expected ['deliver:claim', 'probe:peek']")

    def test_a_cfg_gated_quiet_reexport_is_not_an_executable_probe(self) -> None:
        text = "#[cfg(unix)]\npub(crate) use channel_gate::peek_o_owns_tui_output_for_channel_quiet;"
        self.assertEqual(census._gate_sites(text, census._fn_bodies(text)), [])

    def test_gates_trading_roles_within_a_file_fail_with_unchanged_counts(self) -> None:
        paired = (
            "pub fn deliver(ch: u64, body: bool) {\n"
            "    let owns = if body { NO_BODY } else { BODY };\n"
            "    if owns(ch).unwrap_or(true) { return; }\n"
            "    send_channel_message(ch, \"body\");\n"
            "}\n"
            "fn probe(ch: u64) -> bool { CHECK(ch) }\n"
        )
        def tree(no_body, body, check):
            return paired.replace("NO_BODY", no_body).replace("BODY", body).replace("CHECK", check)
        claim, peek = "o_owns_tui_output_for_channel", "peek_o_owns_tui_output_for_channel"
        self.maps["RAW_CLAIM_SITES"] = {"src/services/discord/sink.rs": ("deliver",)}
        self.maps["EXPECTED_GATES"]["src/services/discord/sink.rs"] = (
            "deliver:peek", "deliver:claim", "probe:peek"
        )
        self.write("src/services/discord/sink.rs", tree(peek, claim, peek))
        ok, message = self.run_gate()
        self.assertTrue(ok, message)
        swaps = {
            "branches swapped": tree(claim, peek, peek),
            "claim moved to another fn": tree(peek, peek, claim),
        }
        for label, text in swaps.items():
            with self.subTest(swap=label):
                self.write("src/services/discord/sink.rs", text)
                self.assert_fails_with("gate sites: src/services/discord/sink.rs has")

    def test_a_raw_claim_outside_the_helper_fails_even_with_updated_pins(self) -> None:
        early = (
            "fn early(ch: u64) -> bool {\n"
            "    if cutover::o_owns_tui_output_for_channel(ch, None).unwrap_or(true) { return false; }\n"
            "    true\n"
            "}\n"
        )
        self.write("src/services/discord/sink.rs", CUT_FILE + early)
        self.maps["EXPECTED_GATES"]["src/services/discord/sink.rs"] = ("deliver:claim", "early:claim")
        self.assert_fails_with(
            "raw claim: src/services/discord/sink.rs claims in early outside claim_then_send"
        )
        self.write("src/services/discord/sink.rs", CUT_FILE + "fn early(ch: u64) { candidate.claim(ch); }\n")
        self.assert_fails_with("claims in early outside claim_then_send")
        self.maps["RAW_CLAIM_SITES"] = {"src/services/discord/sink.rs": ("early",)}
        ok, message = self.run_gate()
        self.assertTrue(ok, message)

    def test_a_tui_o_claim_is_seen_whatever_its_receiver_chain_or_path(self) -> None:
        for raw in (
            "adoption.claim(ch);",
            "snapshot.candidate(ch).unwrap().claim(ch);",
            "Candidate::claim(&adoption, ch);",
            "let invoke = Candidate::claim; invoke(&adoption, ch);",
            "channels.map(Candidate::claim);",
        ):
            with self.subTest(raw=raw):
                self.write("src/services/tui_o/early.rs", f"fn early(ch: u64) {{ {raw} }}\n")
                self.assert_fails_with(
                    "raw claim: src/services/tui_o/early.rs claims in early outside claim_then_send"
                )

    def test_reserving_claims_count_as_claims_and_stay_inside_their_sites(self) -> None:
        held = f"pub fn deliver(ch: u64) {{\n    cutover::claim_then_send_held(Some(claim), || {SEND});\n}}\n"
        self.write("src/services/discord/sink.rs", held)
        ok, message = self.run_gate()
        self.assertTrue(ok, message)
        early = "fn early(ch: u64) { let _send = cutover::o_owns_tui_output_for_channel_reserving(ch, None); }\n"
        self.write("src/services/discord/sink.rs", held + early)
        self.maps["EXPECTED_GATES"]["src/services/discord/sink.rs"] = ("deliver:claim", "early:claim")
        self.assert_fails_with("raw claim: src/services/discord/sink.rs claims in early outside")
        for raw in (
            "adoption.claim_body(ch);", "channels.map(Candidate::claim_body);",
            "adoption.claim_body_from(ch, origin);", "channels.map(Candidate::claim_body_from);",
        ):
            with self.subTest(raw=raw):
                self.write("src/services/tui_o/early.rs", f"fn early(ch: u64) {{ {raw} }}\n")
                self.assert_fails_with("raw claim: src/services/tui_o/early.rs claims in early outside")

    def test_a_stale_raw_claim_exception_fails(self) -> None:
        self.maps["RAW_CLAIM_SITES"] = {"src/services/discord/sink.rs": ("early",)}
        self.assert_fails_with("raw claim: stale RAW_CLAIM_SITES entry src/services/discord/sink.rs early")

    def test_undecided_target_fails(self) -> None:
        for target in ("TBD", "?", "COV:TBD"):
            with self.subTest(target=target):
                self.maps["CENSUS"]["sink.rs"] = ("W20", target)
                self.assert_fails_with(f"census: sink.rs has undecided target {target!r}")

    def test_helper_in_r_evid_file_fails_even_with_updated_counts(self) -> None:
        for kind, helper in (("claim", "o_owns_tui_output"), ("peek", "peek_o_owns_tui_output")):
            with self.subTest(kind=kind):
                self.write("src/services/discord/outbound/delivery_record.rs",
                           f"pub fn read_receipt() -> bool {{ {helper}(kind) || lookup_receipt() }}\n")
                self.maps["EXPECTED_GATES"]["src/services/discord/outbound/delivery_record.rs"] = (
                    f"read_receipt:{kind}",
                )
                self.assert_fails_with("gate: cutover helper in R-EVID file src/services/discord/outbound/delivery_record.rs")

    def test_helper_in_r_evid_child_file_fails_even_with_updated_counts(self) -> None:
        self.maps.pop("R_EVID")
        rel = "src/services/discord/outbound/delivery_record/frontier.rs"
        for kind, helper in (("claim", "o_owns_tui_output"), ("peek", "peek_o_owns_tui_output")):
            with self.subTest(kind=kind):
                self.write(rel, f"pub fn read_receipt() -> bool {{ {helper}(kind) || lookup_receipt() }}\n")
                self.maps["EXPECTED_GATES"][rel] = (f"read_receipt:{kind}",)
                self.assert_fails_with(
                    "gate: cutover helper in R-EVID file src/services/discord/outbound/delivery_record/frontier.rs"
                )

    def test_gate_count_change_needs_the_map_in_the_same_change(self) -> None:
        self.write("src/services/discord/sink.rs", CUT_FILE + "fn g() { claim_then_send(c, s); }\n")
        self.assert_fails_with("has ['deliver:claim', 'g:claim'], expected ['deliver:claim']")
        self.maps["EXPECTED_GATES"]["src/services/discord/sink.rs"] = ("deliver:claim", "g:claim")
        ok, message = self.run_gate()
        self.assertTrue(ok, message)

    def test_turn_mark_cannot_move_to_a_different_production_function(self) -> None:
        call = "    let first_admission = cutover::admit_codex_first(ch, provider, session);\n"
        self.write(INTAKE, INTAKE_FILE.replace(call, "") + "fn other() {\n" + call + "}\n")
        self.assert_fails_with(
            f"turn mark sites: {INTAKE} has ['other:admit'], expected ['handle_text_message:admit']"
        )

    def test_admission_call_moved_after_submit_or_spawn_fails_with_unchanged_sites(self) -> None:
        call = "    let first_admission = cutover::admit_codex_first(ch, provider, session);\n"
        for boundary in ("provider_dispatch::execute(turn);", "spawn_turn_bridge(turn);",
                         "let mut first_admission = first_admission;"):
            with self.subTest(boundary=boundary):
                moved = INTAKE_FILE.replace(call, "").replace(boundary, boundary + "\n" + call)
                self.write(INTAKE, moved)
                self.assert_fails_with(
                    f"turn admission: {INTAKE} handle_text_message must order "
                    "log_session_strategy_diagnostic -> admit_codex_first -> provider_spawn -> "
                    "provider_dispatch::execute -> spawn_turn_bridge"
                )

    def test_mark_moved_before_live_admission_guard_fails_with_unchanged_sites(self) -> None:
        self.write("src/services/tui_o/cutover.rs", CUTOVER_FILE.replace(
            "token.with_live_admission(|| {", "candidate.admit_first(ch, read_seq); token.with_live_admission(|| {"
        ).replace("boot.output_candidate(ch).admit_first(ch, read_seq)", "boot.output_candidate(ch)"))
        self.assert_fails_with(
            "turn admission: src/services/tui_o/cutover.rs admit_codex_first must order "
            "with_live_admission -> with_channels -> output_candidate -> admit_first"
        )

    def test_missing_or_duplicate_first_admission_fails(self) -> None:
        call = "    let first_admission = cutover::admit_codex_first(ch, provider, session);\n"
        for copies in (0, 2):
            with self.subTest(copies=copies):
                self.write(INTAKE, INTAKE_FILE.replace(call, call * copies))
                self.assert_fails_with(
                    f"turn admission: {INTAKE} handle_text_message has {copies}x admit_codex_first, expected 1x"
                )

    def test_missing_live_admission_guard_fails(self) -> None:
        self.write("src/services/tui_o/cutover.rs", CUTOVER_FILE.replace("with_live_admission", "without_guard"))
        self.assert_fails_with("admit_codex_first has 0x with_live_admission, expected 1x")

    def test_admission_inside_provider_closure_fails(self) -> None:
        call = "    let first_admission = cutover::admit_codex_first(ch, provider, session);\n"
        moved = INTAKE_FILE.replace(call, "").replace(
            "let mut first_admission = first_admission;",
            "let mut first_admission = first_admission;\n" + call,
        )
        self.write(INTAKE, moved)
        self.assert_fails_with(f"turn admission: {INTAKE} handle_text_message must order")

    def test_readiness_probe_before_admission_is_not_provider_start(self) -> None:
        call = "    let first_admission = cutover::admit_codex_first(ch, provider, session);\n"
        self.write(INTAKE, INTAKE_FILE.replace(call, "    tokio::task::spawn_blocking(readiness);\n" + call))
        ok, message = self.run_gate()
        self.assertTrue(ok, message)

    def test_legacy_mark_reintroduced_in_production_fails(self) -> None:
        self.write(TURN_START, TURN_START_FILE.replace(
            "tokio::task::spawn_blocking(probe);", "cutover::mark_codex_turn_admitted(ch); tokio::task::spawn_blocking(probe);"
        ))
        self.assert_fails_with(f"turn mark sites: {TURN_START} has ['log_session_strategy_diagnostic:admit'], expected []")

    def test_missing_or_duplicate_admission_tokens_fail(self) -> None:
        call = "    log_session_strategy_diagnostic().await;\n"
        for copies in (0, 2):
            with self.subTest(copies=copies):
                self.write(INTAKE, INTAKE_FILE.replace(call, call * copies))
                self.assert_fails_with(
                    f"turn admission: {INTAKE} handle_text_message has {copies}x "
                    "log_session_strategy_diagnostic, expected 1x"
                )

    def test_admission_order_missing_function_or_file_fails(self) -> None:
        self.write(INTAKE, "fn other() {}\n")
        self.assert_fails_with(f"turn admission: {INTAKE} needs one production fn handle_text_message")
        (self.root / INTAKE).unlink()
        self.assert_fails_with(f"turn admission: missing production file {INTAKE}")

    def test_turn_mark_in_a_new_file_needs_a_site_pin(self) -> None:
        rel = "src/services/tui_o/new_mark.rs"
        self.write(rel, "fn early() { candidate.mark_turn_admitted(ch, read_seq); }\n")
        self.assert_fails_with(f"turn mark sites: {rel} has ['early:mark'], expected []")

    def test_turn_mark_prose_and_test_code_do_not_satisfy_production_pins(self) -> None:
        call = "    let first_admission = cutover::admit_codex_first(ch, provider, session);"
        self.write(INTAKE, INTAKE_FILE.replace(call, "    // " + call))
        self.write("src/services/tui_o/mark_test.rs",
                   "#[cfg(test)]\nfn test() { candidate.mark_turn_admitted(ch, read_seq); }\n")
        self.assert_fails_with(
            f"turn mark sites: {INTAKE} has [], expected ['handle_text_message:admit']"
        )

    def test_flag_token_outside_cutover_fails(self) -> None:
        self.write("src/services/discord/other.rs", "fn f() -> bool { cutover::O_TUI_WRITER }\n")
        self.assert_fails_with("flag: O_TUI_WRITER outside")

    def test_cfg_test_sends_and_helper_definitions_are_not_counted(self) -> None:
        self.write("src/services/discord/sink.rs", CUT_FILE + (
            "#[cfg(test)]\nmod tests { fn t() { send_channel_message(1); } }\n"
        ))
        self.write("src/services/tui_o/cutover.rs", CUTOVER_FILE + "pub fn bridge_o_body_cut_decision() {}\n")
        ok, message = self.run_gate()
        self.assertTrue(ok, message)

    def test_deferred_row_still_passes_the_census(self) -> None:
        self.maps["CENSUS"]["sink.rs"] = ("W20", "DEFER_A1_4B")
        ok, message = self.run_gate()
        self.assertTrue(ok, message)
        self.assertIn("1 rows deferred", message)

    def test_watcher_source_omits_retired_yield_wrapper(self) -> None:
        classifier = census._load_classifier()
        state = classifier.StripState()
        source = ROOT / "src/services/discord/tmux.rs"
        wrapper_lines = [
            number
            for number, line in enumerate(source.read_text(encoding="utf-8").splitlines(), 1)
            if re.search(r"\brestored_watcher_should_yield\b", classifier.strip_line(line, state))
        ]
        self.assertEqual(wrapper_lines, [], f"Retired yield wrapper in {source}")

    def test_tpr1_retains_recovery_without_relaying_fresh_claude_poll_bodies(self) -> None:
        manifest = json.loads((ROOT / "scripts/tui_o_body_probes.json").read_bytes())
        self.assertEqual(manifest["codex_idle_producers"], {
            "recover_idle_partial_response": "retained_terminal_recovery",
            "run_codex_idle_response_tail": "ownerless_inflight_recovery",
        })
        self.assertEqual(manifest["claude_idle_producers"], {
            "spawn_claude_idle_response_tail_once": "retained_unpublished_recovery",
            "recover_idle_partial_response": "retained_terminal_recovery",
        })
        classifier = census._load_classifier()
        for source in (census.CLAUDE_IDLE_RUNTIME, census.CODEX_IDLE_ROLLOUT):
            with self.subTest(source=source):
                text = classifier._production_text(ROOT / source)
                self.assertEqual(census._idle_producer_problems(source, text, census._fn_bodies(text)), [])
        text = classifier._production_text(ROOT / census.CLAUDE_IDLE_RUNTIME)
        for retained in manifest["claude_idle_producers"]:
            with self.subTest(retained=retained):
                self.assertRegex(text, rf"\b{retained}\s*\(")
                missing = re.sub(rf"\b{retained}(?=\s*\()", "dropped", text)
                self.assertTrue(census._idle_producer_problems(
                    census.CLAUDE_IDLE_RUNTIME, missing, census._fn_bodies(missing),
                ))


class FlipReadinessTests(unittest.TestCase):
    """Census PASS must not read as flip readiness: each gap keeps flip_ready false."""

    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        tests = self.root / "src/services/discord/funnel_tests.rs"
        tests.parent.mkdir(parents=True)
        tests.write_text("#[test]\nfn o_delegated_funnel_cut() {}\n", encoding="utf-8")
        child = self.root / "src/services/tui_o/child_funnel_tests.rs"
        child.parent.mkdir(parents=True)
        child.write_text("#[test]\nfn child_funnel_cut() {}\n", encoding="utf-8")

    def readiness(self, **overrides) -> tuple[bool, str]:
        maps = {
            "CENSUS": {"sink.rs": ("W20", "CUT_D")},
            "FLIP_READY_TESTS": {"W20": ("o_delegated_funnel_cut",)},
            "CHILD_FLIP_READY_TESTS": {"W20": ("child_funnel_cut",)},
            **overrides,
        }
        with mock.patch.multiple(census, **maps):
            return census.flip_readiness(self.root)

    def test_complete_funnels_are_flip_ready(self) -> None:
        self.assertEqual(
            self.readiness(),
            (True, "flip_ready=true: 1 funnel tests over 1 rows, 1 child tests"),
        )

    def test_each_gap_keeps_flip_ready_false(self) -> None:
        gaps = {
            "deferred census rows: sink.rs": ("CENSUS", {"sink.rs": ("W30", "DEFER_A1_4B")}),
            "FLIP_READY_TESTS is empty": ("FLIP_READY_TESTS", {}),
            "funnel tests missing from src/: o_delegated_gone": (
                "FLIP_READY_TESTS", {"W20": ("o_delegated_funnel_cut", "o_delegated_gone")}
            ),
            "funnels without a child test: W20": ("CHILD_FLIP_READY_TESTS", {}),
            "funnel tests missing from src/: child_gone": (
                "CHILD_FLIP_READY_TESTS", {"W20": ("child_gone",)}
            ),
            "child rows name funnel tests: o_delegated_funnel_cut": (
                "CHILD_FLIP_READY_TESTS", {"W20": ("o_delegated_funnel_cut",)}
            ),
            "child tests for unknown funnels: W99": (
                "CHILD_FLIP_READY_TESTS", {"W20": ("child_funnel_cut",), "W99": ("child_funnel_cut",)}
            ),
        }
        for reason, (key, value) in gaps.items():
            with self.subTest(reason=reason):
                ready, verdict = self.readiness(**{key: value})
                self.assertFalse(ready, verdict)
                self.assertIn(reason, verdict)

    def test_one_child_test_cannot_vouch_for_two_funnels(self) -> None:
        ready, verdict = self.readiness(
            FLIP_READY_TESTS={"W20": ("o_delegated_funnel_cut",), "W33": ("o_delegated_funnel_cut",)},
            CHILD_FLIP_READY_TESTS={"W20": ("child_funnel_cut",), "W33": ("child_funnel_cut",)},
        )
        self.assertFalse(ready, verdict)
        self.assertIn("child tests repeated across rows: child_funnel_cut", verdict)

    def test_empty_funnel_blocks_readiness_with_another_funnel_present(self) -> None:
        ready, verdict = self.readiness(FLIP_READY_TESTS={
            "W20": ("o_delegated_funnel_cut",), "W33": (),
        })
        self.assertFalse(ready, verdict)
        self.assertIn("funnel test lists empty: W33", verdict)

    def test_funnel_names_require_attached_test_attributes_outside_prose(self) -> None:
        source = self.root / "src/services/discord/funnel_tests.rs"
        cases = {
            "line comment": ("// #[test]\n// fn required() {}\n", False),
            "nested block comment": ("/* outer /* #[test] */ fn required() {} */", False),
            "string": ('const TEXT: &str = "#[test] fn required() {}";', False),
            "raw string": ('const TEXT: &str = r#"\n#[tokio::test]\nasync fn required() {}\n"#;', False),
            "ordinary function": ("fn required() {}", False),
            "commented attribute": ("// #[test]\nfn required() {}", False),
            "attribute on preceding function": ("#[test]\nfn other() {}\nfn required() {}", False),
            "ignored test": ("#[test]\n#[ignore]\nfn required() {}", False),
            "ignore before async test": (
                '#[ignore = "slow"]\n#[tokio::test]\nasync fn required() {}', False,
            ),
            "synchronous test": ("#[test]\nfn required() {}", True),
            "async test": ("#[tokio::test]\nasync fn required() {}", True),
            "async test options and attributes": (
                '#[tokio::test(flavor = "multi_thread", worker_threads = 2)]\n'
                '#[cfg(test)]\n/* note */ async fn required() {}', True,
            ),
        }
        for label, (text, expected) in cases.items():
            with self.subTest(case=label):
                source.write_text(text, encoding="utf-8")
                ready, verdict = self.readiness(FLIP_READY_TESTS={"W20": ("required",)})
                self.assertEqual(ready, expected, verdict)
                if not expected:
                    self.assertIn("funnel tests missing from src/: required", verdict)

    def test_require_flip_ready_turns_a_false_verdict_into_rc_1(self) -> None:
        passing = (True, "OK")
        for ready, args, rc in ((False, [], 0), (False, ["--require-flip-ready"], 1),
                                (True, ["--require-flip-ready"], 0)):
            with self.subTest(ready=ready, args=args):
                with mock.patch.object(census, "check", return_value=passing), \
                        mock.patch.object(census, "flip_readiness", return_value=(ready, "v")), \
                        mock.patch.object(census, "body_probe_snapshot", return_value={
                            "coverage": True, "pending": 0, "census_hash": "0" * 64,
                        }), \
                        mock.patch("sys.stdout"):
                    self.assertEqual(census.main(args), rc)

    def test_require_flip_ready_also_requires_body_probe_coverage(self) -> None:
        for coverage, args, rc in ((False, [], 0), (False, ["--require-flip-ready"], 1),
                                   (True, ["--require-flip-ready"], 0)):
            with self.subTest(coverage=coverage, args=args):
                with mock.patch.object(census, "check", return_value=(True, "OK")), \
                        mock.patch.object(census, "flip_readiness", return_value=(True, "v")), \
                        mock.patch.object(census, "body_probe_snapshot", return_value={
                            "coverage": coverage, "pending": int(not coverage),
                            "census_hash": "0" * 64,
                        }), \
                        mock.patch("sys.stdout"):
                    self.assertEqual(census.main(args), rc)


def _copy(value):
    if isinstance(value, dict):
        return {key: _copy(inner) for key, inner in value.items()}
    return value


if __name__ == "__main__":
    unittest.main()
