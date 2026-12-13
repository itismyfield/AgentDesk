import re
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

from check_tui_o_admission import CUTOVER, INTAKE, source_problems
from rust_production import _production_text


class AdmissionTest(unittest.TestCase):
    def errors(self, path, source):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp) / Path(path).name
            fixture.write_text(source, encoding="utf-8")
            return list(source_problems(path, _production_text(fixture)))

    def test_provider_closure_cannot_move_admission_past_spawn(self):
        source = (ROOT / INTAKE).read_text(encoding="utf-8")
        self.assertEqual(self.errors(INTAKE, source), [])
        admission = re.search(
            r"(?ms)^ +let first_admission = .*?\badmit_codex_first\(.*?\.flatten\(\);", source,
        )
        self.assertIsNotNone(admission)
        inside = "let mut first_admission = first_admission;"
        self.assertEqual(source.count(inside), 1)
        mutated = source.replace(admission[0], "", 1).replace(inside, inside + "\n" + admission[0], 1)
        errors = self.errors(INTAKE, mutated)
        self.assertEqual(len(errors), 1)
        self.assertIn("admit_codex_first -> provider_spawn -> provider_dispatch::execute", errors[0])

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

    def test_candidate_mark_must_be_under_live_admission(self):
        source = (ROOT / CUTOVER).read_text(encoding="utf-8")
        self.assertEqual(self.errors(CUTOVER, source), [])
        self.assertEqual(source.count(".with_live_admission("), 1)
        mutated = source.replace(".with_live_admission(", ".without_admission(", 1)
        errors = self.errors(CUTOVER, mutated)
        self.assertEqual(len(errors), 1)
        self.assertIn("0x with_live_admission, expected 1x", errors[0])
