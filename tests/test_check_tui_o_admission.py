import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

from check_tui_o_admission import (
    ADOPTION,
    CLAIMS,
    IDLE_INPUTS,
    IDLE_RELAY_SOURCES,
    source_problems,
)
from rust_production import _production_text


class AdmissionTest(unittest.TestCase):
    def errors(self, path, source):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp) / Path(path).name
            fixture.write_text(source, encoding="utf-8")
            return list(source_problems(path, _production_text(fixture)))

    def test_direct_claim_bypassing_transport_is_rejected(self):
        for path, call in (
            ("src/services/discord/example.rs", "cutover::o_owns_tui_output_for_channel_reserving(ch, kind)"),
            ("src/services/tui_o/example.rs", "boot.output_candidate(ch).unwrap().claim_body(ch)"),
            ("src/services/tui_o/example.rs", "Candidate::claim_body"),
        ):
            with self.subTest(call=call):
                self.assertEqual(self.errors(path, "fn ok() { claim_then_send(ch, send); }"), [])
                errors = self.errors(path, f"fn bypass() {{ {call}; }}")
                self.assertEqual(len(errors), 1)
                self.assertIn("raw claim:", errors[0])
                self.assertIn("claims in bypass", errors[0])

    def test_production_claim_reexport_is_rejected_but_inline_test_is_not(self):
        path = "src/services/tui_o/example.rs"
        self.assertEqual(self.errors(path, '#[cfg(test)]\nfn test() { local.claim_body(ch); }'), [])
        errors = self.errors(path, "pub use Candidate::claim_body;")
        self.assertEqual(len(errors), 1)
        self.assertIn("claims in <module>", errors[0])

    def test_idle_relays_read_fresh_inputs_without_restarting_output_recovery(self):
        self.assertFalse((ROOT / "src/services/discord/tui_prompt_relay/claude_idle_bridge.rs").exists())
        for path in IDLE_RELAY_SOURCES:
            with self.subTest(path=path):
                source = (ROOT / path).read_text(encoding="utf-8")
                self.assertEqual(self.errors(path, source), [])
                for producer in ("run_codex_idle_response_tail", "spawn_claude_idle_response_tail_once",
                                 "recover_idle_partial_response"):
                    restored = source + f"\nfn retired() {{ {producer}(); }}\n"
                    self.assertIn("retired idle producer", "\n".join(self.errors(path, restored)))
                if path in IDLE_INPUTS:
                    _, reader = IDLE_INPUTS[path]
                    missing = source.replace(reader, "missing_input_reader")
                    self.assertIn(f"expected one {reader}", "\n".join(self.errors(path, missing)))

    def test_the_live_transport_stays_inside_its_claim(self):
        source = (ROOT / CLAIMS).read_text(encoding="utf-8")
        self.assertEqual(self.errors(CLAIMS, source), [])
        without_claim = source.replace("_send: claimed.send,", "_send: None,", 1)
        self.assertIn("full inline transport", "\n".join(self.errors(CLAIMS, without_claim)))
        adoption = (ROOT / ADOPTION).read_text(encoding="utf-8")
        self.assertEqual(self.errors(ADOPTION, adoption), [])
        unlocked = adoption.replace("let reason = state.claim_reason();", "let reason = ClaimReason::NoClaim;", 1)
        self.assertIn("same adoption lock", "\n".join(self.errors(ADOPTION, unlocked)))
